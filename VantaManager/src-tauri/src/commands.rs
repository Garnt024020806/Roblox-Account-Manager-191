use crate::encryption;
use crate::native::emit_log;
use crate::settings;
use crate::state::AppState;
use crate::storage::{self, account_id};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use tauri::{AppHandle, Manager, State};

/// `{ "ok": true }` or `{ "ok": false, "error": "..." }`, the reply shape most
/// fallible commands share.
fn ok_reply(r: Result<(), String>) -> Value {
    match r {
        Ok(()) => json!({ "ok": true }),
        Err(e) => json!({ "ok": false, "error": e }),
    }
}

#[tauri::command]
pub fn show_main_window(app: tauri::AppHandle) {
    app.state::<AppState>()
        .ui_ready
        .store(true, Ordering::SeqCst);
    crate::tray::set_low_memory(&app, false);
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
    }
}

/// Real exit, from the in-app Quit affordance. Sets the flag first so the
/// hide-to-tray close handler and prevent_exit both stand aside.
#[tauri::command]
pub fn quit_app(app: tauri::AppHandle) {
    app.state::<AppState>()
        .quitting
        .store(true, Ordering::SeqCst);
    app.exit(0);
}

/// Creates or removes the tray icon to match the toggle. The setting itself is
/// persisted by settings_save; this only reconciles the icon.
#[tauri::command]
pub fn set_hide_to_tray(app: tauri::AppHandle, enabled: bool) {
    crate::tray::apply_setting(&app, enabled);
}

// ---- settings ----

/// Key material the backend owns. Never handed to the frontend, and never
/// accepted back from it: a stale copy of kdfSalt saved over a freshly
/// rotated one would orphan every passphrase-encrypted cookie.
const PRIVATE_SETTINGS: [&str; 5] = [
    "customKeyEnc",
    "customKey",
    "keyVerifier",
    "_deviceKey",
    encryption::GEN_KEY_SETTING,
];
const BACKEND_OWNED_SETTINGS: [&str; 4] = ["kdfSalt", "_deviceKey", "keySet", "bandwidthApplied"];

#[tauri::command]
pub fn settings_load() -> Value {
    let mut s = (*settings::snapshot()).clone();
    for k in PRIVATE_SETTINGS {
        s.remove(k);
    }
    s.insert("keySet".into(), Value::Bool(encryption::passphrase_mode()));
    Value::Object(s)
}

#[tauri::command]
pub fn settings_save(state: State<AppState>, data: Map<String, Value>) -> bool {
    let mut data = data;
    for k in PRIVATE_SETTINGS.iter().chain(BACKEND_OWNED_SETTINGS.iter()) {
        data.remove(*k);
    }
    let multi_instance = data.get("multiInstance").and_then(Value::as_bool);
    let antiafk = data.get("antiAfk").and_then(Value::as_bool);
    // A new interval or key re-arms the same way.
    let antiafk_interval_changed = data.contains_key("antiAfkInterval") || data.contains_key("antiAfkKey");
    let ram_limit_changed = data.contains_key(crate::native::RAM_LIMIT_KEY);
    let install_changed = data.contains_key("robloxInstall");
    let fps_lock_changed = data.contains_key(crate::fps::LOCK_KEY);
    let priority_changed = data.contains_key("lowPriorityMultiInstance");
    let sign_in_changed = data.contains_key("protectSignIn") || multi_instance.is_some();
    let saved = settings::update(|s| {
        s.remove("webhook");
        s.remove("screenshotsEnabled");
        s.extend(data);
    });
    if let Err(e) = &saved {
        eprintln!("[settings] {e}");
    }

    if ram_limit_changed {
        crate::native::apply_ram_limits(&state.app_handle, &state);
    }
    if install_changed {
        crate::native::invalidate_install_cache();
    }
    if priority_changed {
        crate::native::apply_priority_policy(&state);
    }
    if sign_in_changed {
        let app = state.app_handle.clone();
        tauri::async_runtime::spawn(async move {
            let st = app.state::<AppState>();
            crate::native::sync_sign_in_protection(&app, &st).await;
        });
    }
    if fps_lock_changed {
        if let Err(e) = crate::fps::enforce() {
            eprintln!("[fps] {e}");
        }
    }
    if let Some(on) = multi_instance {
        // Releases/re-acquires the mutex inside the one helper process;
        // toggling this no longer starts or kills anything.
        let app = state.app_handle.clone();
        tauri::async_runtime::spawn(async move {
            let st = app.state::<AppState>();
            crate::native::set_multi_instance(&app, &st, on).await;
        });
    }
    // Re-arming at a new interval also goes through start_antiafk: it
    // replaces the helper's existing anti-AFK thread, so no stop is needed.
    let rearm = antiafk_interval_changed && state.antiafk_on.load(Ordering::SeqCst);
    match antiafk {
        Some(false) => crate::native::stop_antiafk(&state),
        Some(true) => spawn_start_antiafk(&state),
        None if rearm => spawn_start_antiafk(&state),
        None => {}
    }
    saved.is_ok()
}

fn spawn_start_antiafk(state: &AppState) {
    let app = state.app_handle.clone();
    tauri::async_runtime::spawn(async move {
        let st = app.state::<AppState>();
        crate::native::start_antiafk(&app, &st).await;
    });
}

// ---- encryption ----
#[tauri::command]
pub fn enc_status(state: State<AppState>) -> Value {
    if !encryption::passphrase_mode() {
        return json!({ "mode": "setup" });
    }
    let unlocked = state.session_pass.lock().unwrap().is_some();
    json!({ "mode": if unlocked { "unlocked" } else { "locked" } })
}

// Async and on the blocking pool: verifying a passphrase is a ~340ms scrypt
// derive, which as a plain command ran on the main thread and froze the
// window for its duration.
#[tauri::command]
pub async fn enc_unlock(app: AppHandle, pass: String) -> Result<Value, ()> {
    let ok =
        tokio::task::spawn_blocking(move || encryption::unlock(&app.state::<AppState>(), &pass))
            .await
            .unwrap_or(false);
    Ok(json!({ "ok": ok }))
}

#[tauri::command]
pub async fn enc_set_key(app: AppHandle, pass: Option<String>) -> Result<Value, ()> {
    let np = pass.unwrap_or_default().trim().to_string();
    let result = tokio::task::spawn_blocking(move || {
        encryption::set_passphrase(&app.state::<AppState>(), &np)
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()));
    Ok(ok_reply(result))
}

#[tauri::command]
pub async fn multiinstance_status(state: State<'_, AppState>) -> Result<Value, ()> {
    // Defaults on, matching the startup path in lib.rs; only an explicit
    // false counts as off.
    let enabled = settings::get_bool("multiInstance", true);
    // "active" means the one helper is up AND actually holding the mutex,
    // a stronger signal than "a child process exists".
    let active = crate::helper::is_holding_mutex(&state).await;
    Ok(json!({ "enabled": enabled, "active": active }))
}

#[tauri::command]
pub fn antiafk_status(state: State<AppState>) -> Value {
    let enabled = settings::get_bool("antiAfk", false);
    let active = state.antiafk_on.load(Ordering::SeqCst);
    json!({ "enabled": enabled, "active": active })
}

// ---- accounts ----
#[tauri::command]
pub fn accounts_load(state: State<AppState>) -> Vec<Value> {
    storage::load_accounts(&state)
}

#[tauri::command]
pub fn accounts_add(state: State<AppState>, account: Map<String, Value>) -> Result<Value, String> {
    let a = stamp_new(account);
    storage::update_accounts(&state, |list| list.push(a.clone()))?;
    Ok(a)
}

/// An import of a whole list in one write. `accounts_add` per line re-read and
/// rewrote accounts.json once per account, so a few hundred logins cost as many
/// full passes over the store for the same end state.
#[tauri::command]
pub fn accounts_add_many(
    state: State<AppState>,
    accounts: Vec<Map<String, Value>>,
) -> Result<Vec<Value>, String> {
    let created: Vec<Value> = accounts.into_iter().map(stamp_new).collect();
    let reply = created.clone();
    storage::update_accounts(&state, |list| list.extend(created))?;
    Ok(reply)
}

/// The fields every stored account carries, whatever the caller supplied.
fn stamp_new(mut a: Map<String, Value>) -> Value {
    a.insert("id".into(), Value::String(uuid::Uuid::new_v4().to_string()));
    a.insert(
        "createdAt".into(),
        Value::String(chrono::Utc::now().to_rfc3339()),
    );
    a.insert("lastUsed".into(), Value::Null);
    Value::Object(a)
}

/// Abandons a launch in flight for `id` and drops the bookkeeping that keeps a
/// removed account looked at: an instance left running afterwards is orphaned,
/// still open but nothing Kill Roblox can see or close.
fn forget_account_tracking(state: &AppState, id: &str) {
    // Cancelled rather than waited for, so a mass-launch held behind
    // launch_lock does not go on spawning an account that is already gone.
    crate::native::cancel_launch(state, id);
    state.account_pids.lock().unwrap().remove(id);
    state.watched_accounts.lock().unwrap().remove(id);
    state.miss_counts.lock().unwrap().remove(id);
    state.auto_relaunch_history.lock().unwrap().remove(id);
}

#[tauri::command]
pub fn accounts_remove(state: State<AppState>, id: String) -> Result<bool, String> {
    storage::update_accounts(&state, |list| {
        list.retain(|a| account_id(a) != Some(id.as_str()))
    })?;
    forget_account_tracking(&state, &id);
    Ok(true)
}

/// Removes a whole selection in one write, and answers with what was actually
/// gone: an id deleted by another window between the selection and this call is
/// reported rather than counted as removed.
#[tauri::command]
pub fn accounts_remove_many(state: State<AppState>, ids: Vec<String>) -> Result<Value, String> {
    let wanted: std::collections::HashSet<&str> = ids.iter().map(String::as_str).collect();
    let removed = storage::update_accounts(&state, |list| {
        let gone: Vec<String> = list
            .iter()
            .filter(|a| account_id(a).is_some_and(|id| wanted.contains(id)))
            .filter_map(account_id)
            .map(str::to_owned)
            .collect();
        list.retain(|a| !account_id(a).is_some_and(|id| wanted.contains(id)));
        gone
    })?;
    for id in &removed {
        forget_account_tracking(&state, id);
    }
    let missing: Vec<&String> = ids
        .iter()
        .filter(|id| !removed.iter().any(|r| r == *id))
        .collect();
    Ok(json!({ "removed": removed, "missing": missing }))
}

#[tauri::command]
pub fn accounts_update(
    state: State<AppState>,
    id: String,
    data: Map<String, Value>,
) -> Result<Option<Value>, String> {
    storage::update_accounts(&state, |list| {
        let a = list
            .iter_mut()
            .find(|a| account_id(a) == Some(id.as_str()))?;
        if let Value::Object(existing) = a {
            existing.extend(data);
        }
        Some(a.clone())
    })
}

#[tauri::command]
pub fn accounts_reorder(state: State<AppState>, ids: Vec<String>) -> Result<bool, String> {
    storage::update_accounts(&state, |list| {
        // Listed ids first, in the given order; everything else keeps its
        // relative order after them.
        let rank = |a: &Value| {
            account_id(a)
                .and_then(|aid| ids.iter().position(|id| id == aid))
                .unwrap_or(usize::MAX)
        };
        list.sort_by_key(rank);
    })?;
    Ok(true)
}

/// The selected accounts' stored cookies, written to one plain-text file in the
/// data folder. Read from the store rather than from the renderer so the count
/// matches what is sealed on disk, and so an account whose cookie failed to
/// decrypt is reported instead of exported as a blank line.
///
/// The caller confirms the destination first. Whatever mode the store uses, the
/// file holds live credentials, so it gets the narrowest permissions this app
/// can give it (see `create_owner_only`) - anything running as this Windows user
/// can still read it, and an administrator can still take it back.
///
/// Takes the app handle rather than `State`: an async command cannot hold a
/// reference across its await without returning `Result`, and this reply is a
/// plain object with `ok`/`error` in it.
#[tauri::command]
pub async fn accounts_export_cookies(app: AppHandle, ids: Vec<String>, format: String) -> Value {
    // Re-reads the whole store and writes to a folder the user may have moved
    // onto a USB stick or a sync root. As a plain command it ran on the main
    // thread, so a slow drive froze the window until the file landed.
    match tokio::task::spawn_blocking(move || export_cookies(&app.state::<AppState>(), &ids, &format))
        .await
    {
        Ok(reply) => reply,
        Err(e) => json!({ "ok": false, "exported": 0, "skipped": [],
            "error": format!("The export never ran: {e}") }),
    }
}

fn export_cookies(state: &AppState, ids: &[String], format: &str) -> Value {
    let list = storage::load_accounts(state);
    // (card name, real username, cookie, password). The card name is only for
    // the skip list; a login line has to carry the real username, because the
    // card may be showing a nickname the user typed.
    let want_logins = format == "logins";
    let passwords = if want_logins { history_passwords(state) } else { std::collections::HashMap::new() };
    let mut rows: Vec<(String, String, String, String)> = Vec::new();
    let mut skipped: Vec<Value> = Vec::new();
    for id in ids {
        let Some(a) = list.iter().find(|a| account_id(a) == Some(id.as_str())) else {
            skipped.push(missing_cookie_row(id));
            continue;
        };
        let info = storage::AccountInfo::from_value(a);
        let name = info.display(id).to_owned();
        let user = info.username.unwrap_or_default().trim().to_owned();
        let mut cookie = info.cookie.trim().to_owned();
        if a.get("_cookieInvalid").and_then(Value::as_bool) == Some(true) {
            if !want_logins {
                skipped.push(json!({ "username": name, "reason": "cookie unreadable under the current key" }));
                continue;
            }
            // A saved password still makes a usable login line, so drop the
            // unreadable cookie rather than the whole account.
            cookie.clear();
        }
        // The account's own password wins; the generator history is the older
        // place this PC kept one, for accounts added before it had the field.
        let password = {
            let stored = info.password.trim().to_owned();
            if stored.is_empty() {
                passwords.get(&user.to_lowercase()).cloned().unwrap_or_default()
            } else {
                stored
            }
        };
        if cookie.is_empty() && password.is_empty() {
            skipped.push(json!({
                "username": name,
                "reason": if want_logins { "no cookie and no saved password" } else { "no cookie saved" }
            }));
            continue;
        }
        rows.push((name, user, cookie, password));
    }
    if rows.is_empty() {
        return json!({ "ok": false, "exported": 0, "skipped": skipped,
            "error": if want_logins {
                "None of the selected accounts had a cookie or a saved password, so no file was written."
            } else {
                "None of the selected accounts had a readable cookie, so no file was written."
            } });
    }

    let body = if want_logins {
        rows.iter()
            .map(|(_, u, c, p)| login_line(u, c, p))
            .collect::<Vec<_>>()
            .join("\n")
            + "\n"
    } else {
        let cookies: Vec<&str> = rows.iter().map(|(_, _, c, _)| c.as_str()).collect();
        cookie_body(&cookies, format, chrono::Utc::now().timestamp())
    };

    // Timestamped so a second export never overwrites the first, and so the
    // user can delete the old ones on their own schedule. Named for what is in
    // it: a file of logins called "cookies" gets opened looking for cookies.
    let stem = if want_logins { "logins" } else { "cookies" };
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let dir = crate::paths::app_data_dir();
    let mut path = dir.join(format!("{stem}-{stamp}.txt"));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{stem}-{stamp}-{n}.txt"));
        n += 1;
    }
    // Created empty with its final permissions first: writing and then
    // tightening leaves a window in which the file has the folder's inherited
    // access, which is exactly the case a data folder on a shared drive is.
    if let Err(e) = create_owner_only(&path) {
        // Not a reason to lose the export. The file still gets written, and the
        // log says why it is more open than it should be.
        emit_log(
            &state.app_handle,
            "warn",
            "cookie",
            &format!(
                "{} exported to {} without owner-only permissions: {e}",
                if want_logins { "Logins" } else { "Cookies" },
                path.display()
            ),
            None,
        );
    }
    if let Err(e) = std::fs::write(&path, body) {
        return json!({ "ok": false, "exported": 0, "skipped": skipped,
            "error": format!("Could not write the file: {e}") });
    }
    json!({
        "ok": true,
        "path": path.to_string_lossy(),
        "exported": rows.len(),
        "names": rows.iter().map(|(n, _, _, _)| n.clone()).collect::<Vec<_>>(),
        "skipped": skipped,
    })
}

/// An id the store no longer has: the account was deleted after it was
/// selected. The skip list is shown to the user, and a bare UUID there is
/// something they cannot match to any card, so it is shortened and labelled.
fn missing_cookie_row(id: &str) -> Value {
    json!({
        "username": format!("{}…", id.chars().take(8).collect::<String>()),
        "reason": "account deleted from Vanta Manager",
    })
}

/// How far ahead a Netscape row says the cookie dies. Nothing about the store
/// knows Roblox's real expiry; this is a ceiling for tools that keep a copy.
const COOKIE_ROW_DAYS: i64 = 365;

/// The exported file's contents. `now_unix` is passed in so the expiry row can
/// be checked without waiting a year.
fn cookie_body(cookies: &[&str], format: &str, now_unix: i64) -> String {
    if format != "netscape" {
        return cookies.join("\n") + "\n";
    }
    let expiry = now_unix + COOKIE_ROW_DAYS * 86_400;
    let mut s = String::from(
        "# Netscape HTTP Cookie File\n\
         # .ROBLOSECURITY for every account listed, exported by Vanta Manager.\n\
         # Roblox rotates these long before the expiry below; it is a ceiling, not a promise.\n\
         # Domain\tIncludeSubdomains\tPath\tSecure\tExpiry\tName\tValue\n",
    );
    for cookie in cookies {
        s.push_str(&format!(".roblox.com\tTRUE\t/\tTRUE\t{expiry}\t.ROBLOSECURITY\t{cookie}\n"));
    }
    s
}

/// One line of the login-list export, in the shape Add account > Paste a list
/// reads back: `username:password:cookie`, `username:password`, or
/// `username:cookie` - whichever of the two secrets this PC actually has.
fn login_line(username: &str, cookie: &str, password: &str) -> String {
    let mut line = username.to_owned();
    if !password.is_empty() {
        line.push(':');
        line.push_str(password);
    }
    if !cookie.is_empty() {
        line.push(':');
        line.push_str(cookie);
    }
    line
}

/// Passwords this PC still holds for generated accounts, by lowercase username.
/// An entry the current key cannot open is left out rather than written out as
/// its sealed text, which would look like a password in the file and not be one.
fn history_passwords(state: &AppState) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    for entry in storage::GENHISTORY.read(state) {
        let user = entry.get("username").and_then(Value::as_str).unwrap_or("").trim();
        let pw = entry.get("password").and_then(Value::as_str).unwrap_or("");
        if user.is_empty() || pw.is_empty() || crate::encryption::is_encrypted(pw) {
            continue;
        }
        out.entry(user.to_lowercase()).or_insert_with(|| pw.to_owned());
    }
    out
}

/// The current Windows user's SID, as the decimal string SDDL wants.
#[cfg(windows)]
fn current_user_sid() -> Result<String, String> {
    use std::ffi::c_void;
    use windows::core::PWSTR;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
    use windows::Win32::Security::{
        GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER,
    };
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)
            .map_err(|e| format!("could not read this process's token: {e}"))?;
        // Ask for the size, then fill it. The first call is meant to fail with
        // ERROR_INSUFFICIENT_BUFFER while still reporting how much is needed.
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut needed);
        if needed == 0 {
            let _ = CloseHandle(token);
            return Err("the token reported no user SID".to_string());
        }
        let mut buf = vec![0u8; needed as usize];
        let filled = GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr() as *mut c_void),
            needed,
            &mut needed,
        );
        let _ = CloseHandle(token);
        filled.map_err(|e| format!("could not read the token's user: {e}"))?;
        let tu = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut str_sid = PWSTR::null();
        ConvertSidToStringSidW(tu.User.Sid, &mut str_sid)
            .map_err(|e| format!("could not turn the SID into text: {e}"))?;
        let sid = str_sid.to_string().map_err(|e| e.to_string());
        // advapi32 allocated the string; LocalFree is the only way back.
        let _ = LocalFree(HLOCAL(str_sid.as_ptr() as *mut c_void));
        sid
    }
}

/// Creates `path` as an empty file only this Windows user can touch, with
/// nothing inherited from the folder it lands in.
#[cfg(windows)]
fn create_owner_only(path: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{
        CloseHandle, LocalFree, FALSE, GENERIC_WRITE, HANDLE, HLOCAL,
    };
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_MODE, CREATE_ALWAYS,
    };

    // D:P = protected DACL, so the folder's entries are not inherited;
    // A;;GA;;;<sid> = one allow entry, generic all, to this user.
    //
    // The SID is spelled out instead of using SDDL's "CO" (creator owner):
    // that well-known SID is only substituted when an ACE is inherited into a
    // child object, so a file created directly with `D:P(A;;GA;;;CO)` lists an
    // owner nobody's token contains - the create succeeds and the very next
    // open fails with ERROR_ACCESS_DENIED, taking the export with it.
    let sddl = format!("D:P(A;;GA;;;{})", current_user_sid()?);
    unsafe {
        let sddl_wide = sddl
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect::<Vec<u16>>();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl_wide.as_ptr()),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
        .map_err(|e| e.to_string())?;
        let attrs = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: FALSE,
        };
        // Outlives the CreateFileW call: PCWSTR borrows the buffer, nothing copies it.
        let wide = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect::<Vec<u16>>();
        let handle = CreateFileW(
            PCWSTR(wide.as_ptr()),
            GENERIC_WRITE.0,
            FILE_SHARE_MODE(0),
            Some(&attrs),
            CREATE_ALWAYS,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            HANDLE::default(),
        )
        .map_err(|e| e.to_string());
        // The descriptor was allocated by advapi32 and is ours to free, whether
        // or not the file could be created with it.
        let _ = LocalFree(HLOCAL(sd.0));
        let handle = handle?;
        let _ = CloseHandle(handle);
    }
    Ok(())
}

/// Nothing to do off Windows; the app is Windows-only and the store never
/// reaches here elsewhere.
#[cfg(not(windows))]
fn create_owner_only(_path: &Path) -> Result<(), String> {
    Ok(())
}

// ---- packages ----
#[tauri::command]
pub fn packages_load() -> Vec<Value> {
    storage::PACKAGES.read()
}
#[tauri::command]
pub fn packages_save(packages: Vec<Value>) -> bool {
    storage::PACKAGES.write(&packages).is_ok()
}

// ---- generated-account history ----
// Async and on the blocking pool: each one encrypts or decrypts two fields per
// entry, up to 500 entries, which as a plain command ran on the main thread and
// froze the window for over 100ms on every Generate.
#[tauri::command]
pub async fn genhistory_read(app: AppHandle) -> Result<Vec<Value>, ()> {
    tokio::task::spawn_blocking(move || storage::GENHISTORY.read(&*app.state::<AppState>()))
        .await
        .map_err(|_| ())
}
#[tauri::command]
pub async fn genhistory_write(app: AppHandle, list: Vec<Value>) -> Result<bool, ()> {
    tokio::task::spawn_blocking(move || {
        storage::GENHISTORY
            .write(&*app.state::<AppState>(), list)
            .is_ok()
    })
    .await
    .map_err(|_| ())
}
#[tauri::command]
pub fn genhistory_clear() -> bool {
    storage::GENHISTORY.clear().is_ok()
}

#[tauri::command]
pub fn gen_key_load(state: State<AppState>) -> String {
    encryption::load_gen_key(&state)
}
#[tauri::command]
pub fn gen_key_save(state: State<AppState>, key: String) -> Result<(), String> {
    encryption::save_gen_key(&state, key.trim())
}

// ---- fflags / fps ----
#[tauri::command]
pub fn fflag_read() -> Value {
    Value::Object(crate::native::profile::read_flags())
}

#[tauri::command]
pub fn fflag_write(flags: Value) -> bool {
    match flags {
        Value::Object(map) => crate::native::profile::write_flags(&map),
        _ => false,
    }
}

/// The allowlisted flags the custom list can set, and the saved list.
#[tauri::command]
pub fn custom_fflags_load() -> Value {
    crate::native::profile::migrate_scopes();
    let list = crate::settings::snapshot()
        .get(crate::native::profile::CUSTOM_KEY)
        .cloned()
        .unwrap_or_else(|| Value::Array(Vec::new()));
    json!({
        "allowed": crate::native::profile::allowed_for_ui(),
        "list": Value::Array(crate::native::profile::parse_entries(Some(&list)).into_iter().map(|e| json!({ "name": e.name, "value": e.value })).collect()),
    })
}

/// Saves the custom list; returns what was kept (invalid entries dropped).
#[tauri::command]
pub fn custom_fflags_save(list: Value) -> Value {
    match crate::native::profile::save_custom(&list) {
        Ok(kept) => json!({ "ok": true, "list": kept }),
        Err(e) => json!({ "ok": false, "error": e }),
    }
}

/// Whether the upload limit this app set is still in force.
#[tauri::command]
pub fn bandwidth_status() -> Value {
    crate::native::bandwidth_status()
}

/// Sets (on) or removes the upload limit. Windows asks for admin rights.
#[tauri::command]
pub async fn bandwidth_apply(on: bool, kbps: f64) -> Value {
    crate::native::apply_bandwidth(on, kbps).await
}

#[tauri::command]
pub fn fps_read() -> i64 {
    crate::fps::read()
}

/// Sets the FPS cap (0 = unlimited) and makes it the one the FPS guard
/// defends while the lock setting is on.
#[tauri::command]
pub fn fps_write(cap: f64) -> Value {
    match crate::fps::write(cap) {
        Ok(value) => json!({ "ok": true, "value": value }),
        Err(e) => json!({ "ok": false, "error": e }),
    }
}

// ---- roblox installs (vanilla + bootstrappers) ----
#[tauri::command]
pub fn roblox_list_installs() -> Value {
    crate::native::list_installs()
}

/// Looks again right now, past the short cache: for after something was
/// installed while the app was open.
#[tauri::command]
pub fn roblox_rescan_installs() -> Value {
    crate::native::invalidate_install_cache();
    crate::native::list_installs()
}

// ---- RAM limiter ----
#[tauri::command]
pub fn roblox_set_account_ram_limit(state: State<AppState>, id: String, mb: f64) -> Value {
    crate::native::set_account_ram_limit(&state, &id, mb)
}

// Polled every few seconds and opens each running process, so not on the main thread.
#[tauri::command]
pub async fn roblox_memory_usage(app: AppHandle) -> Result<Value, ()> {
    tokio::task::spawn_blocking(move || crate::native::memory_usage(&app.state::<AppState>()))
        .await
        .map_err(|_| ())
}

// Reads Windows performance counters, which can take a moment.
#[tauri::command]
pub async fn system_stats() -> Result<Value, ()> {
    tokio::task::spawn_blocking(crate::native::system_stats)
        .await
        .map_err(|_| ())
}

// Auto layout: lines the running windows up small in rows, or puts them back.
#[tauri::command]
pub async fn roblox_layout(app: AppHandle, on: bool, options: Option<crate::native::LayoutOptions>) -> Value {
    crate::native::layout_windows(&app, &app.state::<AppState>(), on, options.unwrap_or_default()).await
}

// A tiny picture of each running client's game, by account id.
#[tauri::command]
pub async fn roblox_previews(app: AppHandle) -> Value {
    crate::native::window_previews(&app, &app.state::<AppState>()).await
}

// ---- roblox process / launch ----
#[tauri::command]
pub async fn roblox_validate_cookie(
    state: State<'_, AppState>,
    cookie: String,
) -> Result<crate::roblox_api::UserInfo, ()> {
    Ok(crate::roblox_api::fetch_user_info(&state, &cookie).await)
}

#[tauri::command]
pub async fn roblox_set_volume(
    app: AppHandle,
    state: State<'_, AppState>,
    percent: f64,
) -> Result<Value, ()> {
    Ok(crate::native::set_roblox_volume(&app, &state, percent).await)
}

#[tauri::command]
pub async fn roblox_kill_all(app: AppHandle, state: State<'_, AppState>) -> Result<Value, ()> {
    let ids: Vec<String> = state
        .watched_accounts
        .lock()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    let running_names: Vec<String> = ids
        .iter()
        .map(|id| {
            storage::account_info(&state, id)
                .and_then(|a| a.username)
                .unwrap_or_else(|| id.clone())
        })
        .collect();
    emit_log(
        &app,
        "warn",
        "kill",
        &format!(
            "Killing Roblox instances launched by Vanta Manager ({} running: {})",
            ids.len(),
            if running_names.is_empty() {
                "none".into()
            } else {
                running_names.join(", ")
            }
        ),
        Some(json!({ "count": ids.len(), "accounts": running_names })),
    );
    Ok(crate::native::kill_all_roblox(&app, &state).await)
}

/// Hides a running account's window (no window, no taskbar button, nothing
/// drawn) or brings it back. Ok(false) when it isn't running or has no window.
#[tauri::command]
pub async fn roblox_window_visibility(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    show: bool,
) -> Result<bool, String> {
    use tauri::Emitter;
    let Some(pid) = state.account_pids.lock().unwrap().get(&id).copied() else {
        return Ok(false);
    };
    crate::native::profile::note_manual_window(pid);
    let cmd = format!("winmode|{pid}|{}", if show { "show" } else { "hide" });
    let done = crate::helper::call(&app, &state, &cmd, crate::helper::DEFAULT_TIMEOUT)
        .await
        .map(|r| r.trim() == "1")
        .unwrap_or(false);
    if done {
        let _ = app.emit("roblox:hidden", json!({ "id": id, "hidden": !show }));
    }
    Ok(done)
}

/// Settings' Hide Roblox windows switched on or off: hides (or puts back on
/// the taskbar, minimized) every running client whose account window choice
/// is "Default". Returns the account ids that changed.
#[tauri::command]
pub async fn roblox_hide_all(
    app: AppHandle,
    state: State<'_, AppState>,
    hide: bool,
) -> Result<Vec<String>, String> {
    use tauri::Emitter;
    let running: Vec<(String, u32)> = state
        .account_pids
        .lock()
        .unwrap()
        .iter()
        .map(|(id, pid)| (id.clone(), *pid))
        .collect();
    let accounts = storage::load_accounts(&state);
    let mut changed = Vec::new();
    for (id, pid) in running {
        let follows = accounts
            .iter()
            .find(|a| account_id(a) == Some(id.as_str()))
            .map_or(true, crate::native::profile::follows_window_default);
        if !follows {
            continue;
        }
        crate::native::profile::note_manual_window(pid);
        let cmd = format!("winmode|{pid}|{}", if hide { "hide" } else { "unhide" });
        let done = crate::helper::call(&app, &state, &cmd, crate::helper::DEFAULT_TIMEOUT)
            .await
            .map(|r| r.trim() == "1")
            .unwrap_or(false);
        if done {
            let _ = app.emit("roblox:hidden", json!({ "id": id, "hidden": hide }));
            changed.push(id);
        }
    }
    Ok(changed)
}

#[tauri::command]
pub async fn roblox_kill_one(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<Value, ()> {
    let info = storage::account_info(&state, &id).unwrap_or_default();
    let username = info.display(&id).to_string();
    let pid = state.account_pids.lock().unwrap().get(&id).copied();
    emit_log(
        &app,
        "warn",
        "kill",
        &format!("Killed Roblox instance for {}", username),
        Some(json!({ "accountId": id, "username": username, "userId": info.user_id, "pid": pid })),
    );
    Ok(crate::native::kill_account_roblox(&app, &state, &id).await)
}

#[tauri::command]
pub async fn roblox_running_count(app: AppHandle, state: State<'_, AppState>) -> Result<u32, ()> {
    Ok(crate::native::count_roblox_processes(&app, &state).await)
}

// Polled by the frontend to self-heal card state if a push event is missed.
#[tauri::command]
pub async fn roblox_watched_ids(state: State<'_, AppState>) -> Result<Vec<String>, ()> {
    Ok(state
        .watched_accounts
        .lock()
        .unwrap()
        .keys()
        .cloned()
        .collect())
}

#[tauri::command]
pub async fn roblox_trim_memory(app: AppHandle, state: State<'_, AppState>) -> Result<Value, ()> {
    Ok(crate::native::trim_roblox_memory(&app, &state).await)
}

#[tauri::command]
pub async fn roblox_trim_account_memory(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<Value, ()> {
    Ok(crate::native::trim_account_memory(&app, &state, &id).await)
}

#[tauri::command]
pub fn roblox_set_account_priority(state: State<AppState>, id: String, priority: String) -> Value {
    crate::native::set_account_priority(&state, &id, &priority)
}

#[tauri::command]
pub async fn roblox_get_game_name(
    state: State<'_, AppState>,
    place_id_or_target: String,
    cookie: String,
) -> Result<Option<String>, ()> {
    Ok(crate::roblox_api::get_game_name(&state, &place_id_or_target, &cookie).await)
}

#[tauri::command]
pub async fn roblox_get_json(state: State<'_, AppState>, url: String) -> Result<Value, String> {
    crate::roblox_api::get_json_public(&state, &url).await
}

#[tauri::command]
pub async fn roblox_public_servers_as(
    state: State<'_, AppState>,
    cookie: String,
    url: String,
) -> Result<Value, String> {
    crate::roblox_api::public_servers_as(&state, &cookie, &url).await
}

#[tauri::command]
pub async fn roblox_headshots(state: State<'_, AppState>, tokens: Vec<String>) -> Result<Value, String> {
    crate::roblox_api::headshots_for_tokens(&state, &tokens).await
}

// Resolves a username to a "placeId:jobId" target string, which the launch
// path already understands as "join this exact running server".
#[tauri::command]
pub async fn roblox_follow_user(
    state: State<'_, AppState>,
    cookie: String,
    username: String,
) -> Result<Value, String> {
    crate::roblox_api::follow_user_target(&state, &cookie, &username).await
}

#[tauri::command]
pub async fn altgen_generate(
    state: State<'_, AppState>,
    api_key: String,
    quantity: i64,
) -> Result<Value, String> {
    crate::roblox_api::altgen_generate(&state, &api_key, quantity).await
}

#[tauri::command]
pub async fn roblox_launch(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    cookie: String,
    target: Option<String>,
    persist_target: Option<bool>,
) -> Result<Value, ()> {
    Ok(crate::native::launch_queued(
        &app,
        &state,
        &id,
        &cookie,
        target.as_deref().unwrap_or(""),
        persist_target.unwrap_or(true),
    )
    .await)
}

// ---- private servers ----
#[tauri::command]
pub async fn servers_list(
    state: State<'_, AppState>,
    id: String,
    place_id: String,
) -> Result<Value, String> {
    crate::servers::list(&state, &id, &place_id).await
}

#[tauri::command]
pub async fn servers_price(
    state: State<'_, AppState>,
    place_id: String,
) -> Result<Value, String> {
    crate::servers::price(&state, &place_id).await
}

#[tauri::command]
pub async fn servers_buy(
    state: State<'_, AppState>,
    id: String,
    universe_id: i64,
    name: String,
    expected_price: i64,
    idempotency_key: String,
) -> Result<Value, String> {
    crate::servers::buy(&state, &id, universe_id, &name, expected_price, &idempotency_key).await
}

#[tauri::command]
pub async fn servers_update(
    state: State<'_, AppState>,
    id: String,
    server_id: i64,
    patch: Map<String, Value>,
) -> Result<Value, String> {
    crate::servers::update(&state, &id, server_id, &patch).await
}

#[tauri::command]
pub async fn servers_renewal(
    state: State<'_, AppState>,
    id: String,
    server_id: i64,
    active: bool,
    price: i64,
) -> Result<Value, String> {
    crate::servers::set_renewal(&state, &id, server_id, active, price).await
}

#[tauri::command]
pub async fn servers_plan(
    state: State<'_, AppState>,
    target: String,
    mode: String,
    ids: Vec<String>,
) -> Result<Value, String> {
    crate::servers::plan(&state, &target, &mode, &ids).await
}

#[tauri::command]
pub fn roblox_launch_cancel(state: State<AppState>, id: String) -> Value {
    json!({ "ok": crate::native::cancel_launch(&state, &id) })
}

// ---- browser login ----
#[tauri::command]
pub async fn roblox_open_login(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<crate::login::LoginResult, ()> {
    Ok(crate::login::open_login(&app, &state).await)
}

#[tauri::command]
pub async fn roblox_login_with_credentials(
    app: AppHandle,
    state: State<'_, AppState>,
    username: String,
    password: String,
) -> Result<crate::login::LoginResult, ()> {
    Ok(crate::login::open_login_with_credentials(&app, &state, &username, &password).await)
}

#[tauri::command]
pub fn login_cancel(state: State<AppState>) {
    crate::login::cancel_login(&state);
}

#[tauri::command]
pub async fn roblox_open_account_browser(
    app: AppHandle,
    state: State<'_, AppState>,
    cookie: String,
) -> Result<Value, ()> {
    Ok(ok_reply(
        crate::login::open_account_in_browser(&app, &state, &cookie).await,
    ))
}

// ---- tracking (screenshots -> Discord webhook) ----
#[tauri::command]
pub async fn tracking_capture_preview(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<Value, ()> {
    match crate::tracking::capture_preview_b64(&app, &state, &id).await {
        Ok(b64) => Ok(json!({ "ok": true, "dataUrl": format!("data:image/png;base64,{}", b64) })),
        Err(e) => Ok(json!({ "ok": false, "error": e })),
    }
}

// Lets the UI reject a bad URL as it's typed instead of silently failing on
// the next capture. The backend check in capture_and_send is the real gate.
#[tauri::command]
pub fn tracking_validate_webhook(url: String) -> Value {
    ok_reply(crate::tracking::validate_webhook_url(&url))
}

fn parse_region(region: &Value) -> Option<(f64, f64, f64, f64)> {
    Some((
        region.get("x")?.as_f64()?,
        region.get("y")?.as_f64()?,
        region.get("w")?.as_f64()?,
        region.get("h")?.as_f64()?,
    ))
}

#[tauri::command]
pub async fn tracking_capture_and_send(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    username: String,
    webhook_url: String,
    regions: Option<Vec<Value>>,
) -> Result<Value, ()> {
    let crops: Vec<(f64, f64, f64, f64)> = regions
        .unwrap_or_default()
        .iter()
        .filter_map(parse_region)
        .collect();
    Ok(ok_reply(
        crate::tracking::capture_and_send(&app, &state, &id, &username, &webhook_url, crops).await,
    ))
}

/// What the screen modes will actually capture, so the UI can name the monitors
/// ("1920x1080 + 2560x1440") instead of promising a picture it hasn't checked.
#[tauri::command]
pub async fn tracking_screen_info(app: AppHandle, state: State<'_, AppState>) -> Result<Value, ()> {
    Ok(match crate::tracking::screen_info(&app, &state).await {
        Ok(v) => v,
        Err(e) => json!({ "ok": false, "error": e }),
    })
}

/// Whole-desktop shot(s) to the webhook. `scope` is "all" | "each" | "primary".
#[tauri::command]
pub async fn tracking_send_screen(
    app: AppHandle,
    state: State<'_, AppState>,
    webhook_url: String,
    scope: String,
) -> Result<Value, ()> {
    Ok(
        match crate::tracking::send_screen(
            &app,
            &state,
            &webhook_url,
            crate::tracking::scope_from_str(&scope),
        )
        .await
        {
            Ok(sent) => json!({ "ok": true, "sent": sent }),
            // Timed sends have no window in front of them, so a failure that
            // only lands in a toast is a failure nobody sees.
            Err(e) => {
                crate::native::emit_log(&app, "warn", "webhook", &format!("Whole-screen send failed: {e}"), None);
                json!({ "ok": false, "error": e })
            }
        },
    )
}

/// Several Roblox windows in one webhook message, each with its own outlined
/// spots. [{ "id", "label", "regions": [{x,y,w,h}] }]
#[tauri::command]
pub async fn tracking_send_windows(
    app: AppHandle,
    state: State<'_, AppState>,
    webhook_url: String,
    shots: Option<Vec<Value>>,
) -> Result<Value, ()> {
    let list: Vec<(String, String, Vec<(f64, f64, f64, f64)>)> = shots
        .unwrap_or_default()
        .iter()
        .filter_map(|s| {
            let id = s.get("id")?.as_str()?.to_owned();
            let label = s
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned();
            let label = if label.is_empty() { id.clone() } else { label };
            let regions = s
                .get("regions")
                .and_then(Value::as_array)
                .map(|rows| rows.iter().filter_map(parse_region).collect())
                .unwrap_or_default();
            Some((id, label, regions))
        })
        .collect();
    if list.is_empty() {
        return Ok(json!({ "ok": false, "error": "No running Roblox window to capture." }));
    }
    Ok(match crate::tracking::send_windows(&app, &state, &webhook_url, &list).await {
        // "sent" counts windows that made it into the message, not attachments:
        // one account with three outlined spots is still one window.
        Ok(skipped) => json!({ "ok": true, "sent": list.len() - skipped.len(), "skipped": skipped }),
        Err(e) => json!({ "ok": false, "error": e }),
    })
}

// Full reset from the lock screen; stops the helper first and waits for it
// to actually exit (it holds its own exe file open, which would otherwise
// make deleting the folder fail on Windows), wipes the entire app-data
// folder, then clears the in-memory state that would otherwise still point
// at it. The frontend only reloads the webview afterwards, not the Rust
// process, so the helper has to be brought back up here.
#[tauri::command]
pub async fn clear_app_data(app: AppHandle, state: State<'_, AppState>) -> Result<Value, ()> {
    crate::native::stop_all_native_helpers(&state).await;
    let dir = crate::paths::app_data_dir();
    let result = tokio::task::spawn_blocking(move || storage::wipe_app_data(&dir))
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r.map_err(|e| e.to_string()));
    crate::native::reset_state_for_wipe(&state);
    // Re-extracts the embedded helper into the now-empty folder and starts
    // exactly one again, holding the mutex as before.
    crate::native::start_mutex_holder(&app, &state).await;
    match result {
        // The copy folder is named back to him because the confirm text cannot
        // promise one in advance: a full disk stops the wipe instead.
        Ok(backup) => Ok(json!({
            "ok": true,
            "backup": backup.map(|p| p.to_string_lossy().to_string()),
        })),
        Err(e) => Ok(json!({ "ok": false, "error": e })),
    }
}

// ---- misc ----
// Web links only. This hands the string to Windows to open, and a file: path or
// a registered protocol handler could otherwise run something.
fn is_web_url(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
}

#[tauri::command]
pub fn open_external(url: String) -> Result<(), String> {
    if !is_web_url(&url) {
        return Err("Only http and https links can be opened.".into());
    }
    tauri_plugin_opener::open_url(&url, None::<&str>).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn app_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

// ---- data folder ----

/// Only the marker folder beside the exe counts as portable; a recorded folder
/// is machine-local and does not travel with the stick.
pub fn data_is_portable(current: &Path, exe_dir: Option<&Path>) -> bool {
    exe_dir.is_some_and(|e| current == crate::paths::portable_dir(e))
}

/// `GetDriveTypeW` answers a plain u32 here (windows 0.58 keeps the DRIVE_*
/// constants in another module), so the codes are spelled out.
#[cfg(windows)]
fn drive_kind(root: &str) -> &'static str {
    match drive_type(root) {
        2 => "usb",
        3 => "disk",
        4 => "network",
        _ => "other",
    }
}

#[cfg(windows)]
fn drive_type(root: &str) -> u32 {
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    let wide: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe { GetDriveTypeW(windows::core::PCWSTR(wide.as_ptr())) }
}

#[cfg(not(windows))]
fn drive_kind(_root: &str) -> &'static str {
    "other"
}

/// Gigabytes free for this user; `GetDiskFreeSpaceExW` rather than a std call
/// because there is no stable one (`std::fs::available_space` was never
/// stabilised) and adding a crate for a number in a label is not worth it.
#[cfg(windows)]
fn free_gb(root: &str) -> f64 {
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();
    let mut free = 0u64;
    if unsafe {
        GetDiskFreeSpaceExW(
            windows::core::PCWSTR(wide.as_ptr()),
            Some(&mut free),
            None,
            None,
        )
    }
    .is_ok()
    {
        free as f64 / 1_073_741_824.0
    } else {
        0.0
    }
}

#[cfg(not(windows))]
fn free_gb(_root: &str) -> f64 {
    0.0
}

/// Drive letters Windows reports right now. `GetLogicalDrives` reads a bitmask
/// the kernel keeps in memory, so it answers instantly even when a slot is empty.
/// Asking a path about a letter nobody mounted is what can block for seconds.
#[cfg(windows)]
fn present_letters() -> Vec<char> {
    use windows::Win32::Storage::FileSystem::GetLogicalDrives;
    let mask = unsafe { GetLogicalDrives() };
    ('A'..='Z')
        .filter(|c| mask & (1 << (*c as u32 - 'A' as u32)) != 0)
        .collect()
}

#[cfg(not(windows))]
fn present_letters() -> Vec<char> {
    Vec::new()
}

/// Every reachable drive letter, with the free space shown so a stick is
/// recognisable. The volume label is left out: it needs another FFI call with
/// five out-params for text nobody picks a folder by.
fn list_drives() -> Vec<Value> {
    present_letters()
        .into_iter()
        .filter_map(|c| {
            let root = format!("{c}:\\");
            let kind = drive_kind(&root);
            if kind == "other" {
                return None;
            }
            Some(json!({
                "root": root,
                "kind": kind,
                "dataPath": data_candidate(&root).map(|p| p.to_string_lossy().to_string()),
                "freeGb": (free_gb(&root) * 10.0).round() / 10.0,
            }))
        })
        .collect()
}

/// A drive that carries Vanta data keeps it in one of these two folders, so the
/// picker can point straight at it instead of making him type the path.
fn data_candidate(root: &str) -> Option<PathBuf> {
    ["data", "VantaData"]
        .iter()
        .map(|name| Path::new(root).join(name))
        .find(|dir| dir.is_dir() && !crate::paths::data_is_empty(dir))
}

/// A recorded folder counts as the user's choice only while it is there. One
/// pointing at an unplugged stick is reported apart, so the picker can name the
/// folder that is missing instead of booting into the fallback with a blank list.
fn split_recorded(recorded: Option<&Path>) -> (Option<PathBuf>, Option<PathBuf>) {
    match recorded {
        Some(r) if r.is_dir() => (Some(r.to_path_buf()), None),
        Some(r) => (None, Some(r.to_path_buf())),
        None => (None, None),
    }
}

/// Async, and the drive walk runs on a blocking thread with a deadline: an empty
/// card reader or a dead network share can hold one probe for seconds, and this
/// answers before the startup picker is drawn. No drive buttons is a survivable
/// answer — the path box and "Use this PC" still work.
#[tauri::command]
pub async fn data_info() -> Value {
    let current = crate::paths::app_data_dir();
    let exe_dir = crate::paths::exe_dir();
    let drives = match tokio::time::timeout(
        std::time::Duration::from_secs(3),
        tokio::task::spawn_blocking(list_drives),
    )
    .await
    {
        Ok(Ok(d)) => d,
        _ => Vec::new(),
    };
    let (recorded, stale) = split_recorded(crate::paths::read_pointer().as_deref());
    json!({
        "current": current.to_string_lossy(),
        "portable": data_is_portable(&current, exe_dir.as_deref()),
        "recorded": recorded.map(|p| p.to_string_lossy().to_string()),
        "stale": stale.map(|p| p.to_string_lossy().to_string()),
        "empty": crate::paths::data_is_empty(&current),
        "drives": drives,
    })
}

/// Comparable spelling of a folder path. The deepest part that exists goes
/// through `canonicalize`, which settles `..`, short names and (on Windows) letter
/// case, and the not-there-yet tail is re-joined from the end. Both sides of every
/// comparison go through here, so a canonical and a typed spelling of one folder
/// cannot answer as two — which is what the nesting checks below depend on.
fn path_key(p: &Path) -> String {
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cursor = p;
    while cursor.file_name().is_some() && std::fs::metadata(cursor).is_err() {
        tail.push(cursor.file_name().unwrap().to_os_string());
        cursor = cursor.parent().unwrap_or(cursor);
    }
    let mut full = std::fs::canonicalize(cursor).unwrap_or_else(|_| cursor.to_path_buf());
    for name in tail.iter().rev() {
        full.push(name);
    }
    let text = full
        .to_string_lossy()
        .trim_end_matches(std::path::is_separator)
        .to_string();
    if cfg!(windows) {
        text.to_lowercase()
    } else {
        text
    }
}

fn same_folder(a: &Path, b: &Path) -> bool {
    path_key(a) == path_key(b)
}

/// True when `a` sits somewhere under `b`. Only the string prefix is checked, so
/// `D:\data` and `D:\database` stay two folders.
fn is_inside(a: &Path, b: &Path) -> bool {
    let (ka, kb) = (path_key(a), path_key(b));
    ka.strip_prefix(&kb)
        .is_some_and(|rest| rest.starts_with(std::path::MAIN_SEPARATOR))
}

/// Stops the obvious mistakes before anything is recorded: a drive root would
/// collect RobloxNative.exe and a ~200 MB Chrome download at the top of a
/// volume, and either nesting direction leaves two folders that both look like
/// the account list.
fn validate_target(target: &Path, current: &Path) -> Result<(), String> {
    if !target.is_absolute() {
        return Err(format!("\"{}\" is not an absolute path", target.display()));
    }
    // No parent means a root: "C:\", "\", "\\nas\share". Counting components
    // won't find it, since "C:\" is Prefix + RootDir and looks as deep as a real folder.
    if target.parent().is_none() {
        return Err("pick a folder inside the drive, not the drive root".into());
    }
    if is_inside(target, current) {
        return Err(format!(
            "{} is inside the folder already in use",
            target.display()
        ));
    }
    if is_inside(current, target) {
        return Err(format!(
            "{} already holds the folder in use - picking it would leave two copies of the accounts",
            target.display()
        ));
    }
    std::fs::create_dir_all(target)
        .map_err(|e| format!("could not create {}: {e}", target.display()))?;
    let probe = target.join(".vanta-write-test");
    std::fs::write(&probe, b"ok")
        .map_err(|e| format!("{} is not writable: {e}", target.display()))?;
    let _ = std::fs::remove_file(&probe);
    Ok(())
}

/// Only when the new folder holds no accounts of its own, so pointing at a
/// stick that already has a data set reads it instead of replacing it.
fn needs_data_copy(current: &Path, target: &Path) -> bool {
    !crate::paths::data_is_empty(current) && crate::paths::data_is_empty(target)
}

/// True for a file that holds nobody's information: an empty JSON list or object,
/// or nothing at all. Anything else - a real account list, a `Local State` with a
/// browser key in it - is somebody's data, and so is a file that cannot be read.
fn holds_nothing(path: &Path) -> bool {
    match std::fs::read_to_string(path) {
        Ok(text) => matches!(
            text.trim_start_matches('\u{feff}').trim(),
            "" | "[]" | "{}"
        ),
        // Unreadable, or not text at all: assume it matters.
        Err(_) => false,
    }
}

/// Copies the data files into the target folder, then takes them back out if a
/// copy fails, so a full disk cannot leave half a data set that the next attempt
/// would read as "this folder already has accounts". A target file that holds
/// something is never overwritten: the caller only asks for an empty folder, so
/// any real file there belongs to a different setup.
fn copy_data_files(current: &Path, target: &Path) -> Result<(), String> {
    let mut created: Vec<&str> = Vec::new();
    for name in storage::DATA_FILES {
        let from = current.join(name);
        if !from.is_file() {
            continue;
        }
        let to = target.join(name);
        let err = if to.exists() && !holds_nothing(&to) {
            format!("{name} is already saved in that folder")
        } else {
            match std::fs::copy(&from, &to) {
                Ok(_) => {
                    created.push(name);
                    continue;
                }
                Err(e) => format!("could not copy {name}: {e}"),
            }
        };
        for done in &created {
            let _ = std::fs::remove_file(target.join(done));
        }
        return Err(err);
    }
    Ok(())
}

/// Records the chosen folder for the next boot and restarts, because the
/// settings and account caches were filled from the old path. `None` means
/// "use this PC", which clears the record.
#[tauri::command]
pub fn data_set_dir(app: AppHandle, path: Option<String>) -> Result<Value, String> {
    let current = crate::paths::app_data_dir();
    let Some(p) = path else {
        if crate::paths::read_pointer().is_none() {
            return Ok(json!({ "ok": true, "current": current.to_string_lossy() }));
        }
        crate::paths::clear_pointer();
        if data_is_portable(&current, crate::paths::exe_dir().as_deref()) {
            // Accounts live beside the exe, so that folder wins with or without the
            // record. Restarting would land in the same place, and a restart that
            // does nothing teaches the button to lie about what it did.
            return Ok(json!({ "ok": true, "current": current.to_string_lossy() }));
        }
        return restart(&app, &current);
    };
    let target = PathBuf::from(p.trim_matches('"'));
    if same_folder(&target, &current) {
        // Re-picking the folder already in use is a keep, not an error: the drive
        // button offers exactly this path when the exe sits on that drive.
        return Ok(json!({ "ok": true, "current": current.to_string_lossy() }));
    }
    validate_target(&target, &current)?;
    if needs_data_copy(&current, &target) {
        copy_data_files(&current, &target)?;
    }
    crate::paths::write_pointer(&target)?;
    restart(&app, &target)
}

/// `request_restart`, not `restart`: this command runs on the main thread, where
/// `restart` admits it cannot deliver `RunEvent::Exit` - the event that hands the
/// CPU caps back to running Roblox clients and stops the helper process.
fn restart(app: &AppHandle, landing: &Path) -> Result<Value, String> {
    app.request_restart();
    Ok(json!({ "ok": true, "current": landing.to_string_lossy() }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::AccountInfo;

    #[test]
    fn only_web_links_can_be_opened() {
        assert!(is_web_url("https://www.roblox.com/games/1"));
        assert!(is_web_url("https://discord.gg/abc"));
        assert!(is_web_url("http://example.com"));
        for bad in [
            "file:///C:/Windows/System32/calc.exe",
            "C:\\Windows\\System32\\calc.exe",
            "ms-settings:",
            "roblox-player:1+launchmode:app",
            "javascript:alert(1)",
            "",
        ] {
            assert!(!is_web_url(bad), "allowed {bad:?}");
        }
    }

    #[test]
    fn region_parsing_needs_all_four_numbers() {
        assert_eq!(
            parse_region(&json!({"x":1,"y":2,"w":3,"h":4})),
            Some((1.0, 2.0, 3.0, 4.0))
        );
        assert_eq!(parse_region(&json!({"x":1,"y":2,"w":3})), None);
    }

    #[test]
    fn account_info_reads_known_fields() {
        let a = json!({"id":"1","username":"bob","userId":"9","cookie":"c","password":"pw","gameTarget":"123"});
        let info = AccountInfo::from_value(&a);
        assert_eq!(info.display("1"), "bob");
        assert_eq!(info.user_id.as_deref(), Some("9"));
        assert_eq!(info.password, "pw");
        assert_eq!(info.game_target, "123");
        assert_eq!(AccountInfo::default().display("fallback"), "fallback");
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir()
            .join("mr-data-tests")
            .join(format!("{}-{}", std::process::id(), name));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn the_portable_flag_is_only_true_for_a_folder_named_data_next_to_the_exe() {
        let exe = tmp("portable");
        assert!(data_is_portable(&exe.join("data"), Some(&exe)));
        assert!(!data_is_portable(&exe.join("data2"), Some(&exe)));
        assert!(!data_is_portable(&tmp("portable-other").join("data"), Some(&exe)));
        assert!(!data_is_portable(&exe.join("data"), None));
    }

    #[test]
    fn a_recorded_folder_that_is_not_there_is_reported_apart() {
        let d = tmp("split");
        let gone = d.join("unplugged-stick");
        assert_eq!(split_recorded(None), (None, None));
        let (live, stale) = split_recorded(Some(&gone));
        assert_eq!(live, None, "a folder that is gone is not the user's choice");
        assert_eq!(stale.as_deref(), Some(gone.as_path()));
        std::fs::create_dir_all(&d).unwrap();
        let (live, stale) = split_recorded(Some(&d));
        assert_eq!(live.as_deref(), Some(d.as_path()));
        assert_eq!(stale, None);
    }

    #[test]
    fn a_drive_is_pointed_at_the_folder_that_holds_accounts() {        let root = tmp("stick");
        let as_str = root.to_string_lossy().to_string();
        assert_eq!(data_candidate(&as_str), None);
        std::fs::create_dir_all(root.join("VantaData")).unwrap();
        assert_eq!(data_candidate(&as_str), None, "an empty folder is not data");
        std::fs::write(root.join("VantaData").join("accounts.json"), "[{\"id\":\"a\"}]").unwrap();
        assert_eq!(data_candidate(&as_str), Some(root.join("VantaData")));
    }

    #[test]
    fn a_drive_root_is_rejected() {
        let cur = tmp("root-cur");
        for bad in ["C:\\", "D:\\"] {
            let e = validate_target(Path::new(bad), &cur).unwrap_err();
            assert!(e.contains("root"), "{bad:?} gave {e}");
        }
    }

    #[test]
    fn a_relative_path_is_rejected() {
        let cur = tmp("rel-cur");
        let e = validate_target(Path::new("vanta-data"), &cur).unwrap_err();
        assert!(e.contains("absolute"), "{e}");
    }

    #[test]
    fn a_folder_inside_the_active_data_folder_is_rejected() {
        let cur = tmp("inside");
        let e = validate_target(&cur.join("sub"), &cur).unwrap_err();
        assert!(e.contains("inside"), "{e}");
    }

    #[test]
    fn a_target_that_cannot_be_created_is_rejected() {
        let cur = tmp("badparent-cur");
        let root = tmp("badparent");
        std::fs::write(root.join("file.txt"), "x").unwrap();
        let e = validate_target(&root.join("file.txt/data"), &cur).unwrap_err();
        assert!(e.contains("could not create"), "{e}");
    }

    #[test]
    fn a_missing_folder_is_created_and_proves_writable() {
        let cur = tmp("good-cur");
        let target = tmp("good").join("VantaData");
        validate_target(&target, &cur).unwrap();
        assert!(target.is_dir());
        assert!(
            !target.join(".vanta-write-test").exists(),
            "the write probe must not be left behind"
        );
    }

    #[test]
    fn accounts_are_copied_only_when_the_target_has_none() {
        let cur = tmp("copy-cur");
        std::fs::write(cur.join("accounts.json"), r#"[{"id":"1"}]"#).unwrap();
        std::fs::write(cur.join("settings.json"), "{}").unwrap();
        let fresh = tmp("copy-fresh");
        assert!(needs_data_copy(&cur, &fresh));
        copy_data_files(&cur, &fresh).unwrap();
        assert!(fresh.join("accounts.json").is_file());
        assert!(fresh.join("settings.json").is_file());

        let stick = tmp("copy-stick");
        std::fs::write(stick.join("accounts.json"), r#"[{"id":"9"}]"#).unwrap();
        assert!(
            !needs_data_copy(&cur, &stick),
            "a folder that already holds accounts keeps them"
        );
    }

    #[test]
    fn a_folder_that_already_holds_the_active_one_is_rejected() {
        // Picking D:\Vanta while the data lives in D:\Vanta\data used to copy the
        // five files into the parent, leaving two folders that both look complete.
        let root = tmp("contains");
        let cur = root.join("data");
        std::fs::create_dir_all(&cur).unwrap();
        let e = validate_target(&root, &cur).unwrap_err();
        assert!(e.contains("already holds"), "{e}");
    }

    #[test]
    fn one_folder_spelled_two_ways_is_still_one_folder() {
        let d = tmp("same");
        let detour = d.join("..").join(d.file_name().unwrap());
        assert!(same_folder(&d, &detour), "{detour:?} vs {d:?}");
        // Names that only share a prefix are different folders, not nested ones.
        let sibling = tmp("data2");
        let near = tmp("data");
        assert!(!is_inside(&sibling, &near), "{sibling:?} is not inside {near:?}");
        assert!(is_inside(&near.join("sub"), &near));
    }

    #[test]
    fn a_file_that_holds_nobody_is_only_an_empty_json_shape() {
        let d = tmp("holds");
        std::fs::write(d.join("empty.json"), "").unwrap();
        assert!(holds_nothing(&d.join("empty.json")));
        std::fs::write(d.join("list.json"), "[]\n").unwrap();
        assert!(holds_nothing(&d.join("list.json")));
        std::fs::write(d.join("obj.json"), " {} ").unwrap();
        assert!(holds_nothing(&d.join("obj.json")));
        std::fs::write(d.join("real.json"), r#"[{"id":"1"}]"#).unwrap();
        assert!(!holds_nothing(&d.join("real.json")));
        std::fs::write(d.join("junk.bin"), [0xff, 0xfe, 0x00, 0x3f, 0x01]).unwrap();
        assert!(
            !holds_nothing(&d.join("junk.bin")),
            "a file that is not readable text is assumed to matter"
        );
    }

    #[test]
    fn a_copy_refuses_to_replace_a_file_that_holds_something() {
        let cur = tmp("refuse-cur");
        std::fs::write(cur.join("accounts.json"), r#"[{"id":"1"}]"#).unwrap();
        std::fs::write(cur.join("settings.json"), "{}").unwrap();
        let target = tmp("refuse-target");
        std::fs::write(target.join("settings.json"), r#"{"theme":"dark"}"#).unwrap();
        let e = copy_data_files(&cur, &target).unwrap_err();
        assert!(e.contains("settings.json"), "{e}");
        assert_eq!(
            std::fs::read_to_string(target.join("settings.json")).unwrap(),
            r#"{"theme":"dark"}"#,
            "the folder being moved to keeps what it had"
        );
        assert!(
            !target.join("accounts.json").exists(),
            "a refused copy takes back the files it had already written"
        );
    }

    #[test]
    fn an_empty_placeholder_file_is_fine_to_write_over() {
        // The app creates these folders and leaves "[]" in them, so re-picking one
        // must not be blocked by its own empty file.
        let cur = tmp("ph-cur");
        std::fs::write(cur.join("accounts.json"), r#"[{"id":"1"}]"#).unwrap();
        let target = tmp("ph-target");
        std::fs::write(target.join("accounts.json"), "[]").unwrap();
        copy_data_files(&cur, &target).unwrap();
        assert!(target.join("accounts.json").is_file());
    }

    #[test]
    fn the_plain_export_is_only_the_cookies() {
        let body = cookie_body(&["SEC_a", "SEC_b"], "cookies", 0);
        assert_eq!(body, "SEC_a\nSEC_b\n");
    }

    #[test]
    fn a_netscape_row_carries_an_expiry_a_tool_can_use() {
        let body = cookie_body(&["SEC_a"], "netscape", 1_700_000_000);
        let cols: Vec<&str> = body.lines().last().unwrap().split('\t').collect();
        assert_eq!(cols, [".roblox.com", "TRUE", "/", "TRUE", "1731536000", ".ROBLOSECURITY", "SEC_a"]);
        // 0 is a session row to some readers and an already-expired cookie to
        // others, which quietly drops the account on import.
        assert_ne!(cols[4], "0");
    }

    #[test]
    fn a_login_line_carries_whatever_this_pc_has() {
        assert_eq!(login_line("lion007991", "COOKIE", "pw"), "lion007991:pw:COOKIE");
        assert_eq!(login_line("lion007991", "", "pw"), "lion007991:pw");
        assert_eq!(login_line("lion007991", "COOKIE", ""), "lion007991:COOKIE");
        // The cookie's own colons stay in the value: the import reads the cookie
        // from the tail of the line, so the round trip survives them.
        assert_eq!(
            login_line("u", "_|WARNING:-DO-NOT-SHARE-THIS", "p"),
            "u:p:_|WARNING:-DO-NOT-SHARE-THIS"
        );
    }

    #[test]
    fn a_deleted_account_is_not_reported_as_a_bare_uuid() {        let row = missing_cookie_row("3f2a91b4-3d6e-4c1a-9a70-0d5b8e2f1c44");
        assert_eq!(row["username"], "3f2a91b4…");
        assert_eq!(row["reason"], "account deleted from Vanta Manager");
    }

    // The descriptor is the one part of the export that cannot be checked by
    // reading the file back, so at least prove the SID resolves, the descriptor
    // applies to a real file, and we can still write and read that file. A
    // descriptor that locks its own creator out passes no test but the one
    // below, which is why the write and the read are both here.
    #[cfg(windows)]
    #[test]
    fn an_owner_only_file_can_still_be_written() {
        let sid = current_user_sid().expect("this process's user SID");
        assert!(sid.starts_with("S-1-"), "not a SID: {sid}");
        let p = tmp("owner-only").join("cookies-test.txt");
        create_owner_only(&p).expect("owner-only descriptor on a temp file");
        std::fs::write(&p, "SEC_test").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "SEC_test");
    }
}
