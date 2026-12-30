// Standing state of the one helper process: the singleton mutex and the
// anti-AFK thread. Nothing here spawns or kills a process any more; these
// tell the daemon which state to be in, and wait until it has applied it.
use super::emit_log;
use crate::helper::{self, DEFAULT_TIMEOUT, SLOW_TIMEOUT};
use crate::state::AppState;
use std::sync::atomic::Ordering;
use tauri::{AppHandle, Manager};

// ---- singleton mutex ----
// The helper owns ROBLOX_singletonMutex on a dedicated thread for the whole
// session (see helper.rs / MutexHolder in RobloxNative.cs).
const HOLDER_WARN_COOLDOWN_MS: i64 = 120_000;

pub async fn start_mutex_holder(app: &AppHandle, state: &AppState) {
    if helper::ensure(app, state).await.is_none() {
        eprintln!("[mutex] native helper unavailable");
    }
}

pub async fn set_multi_instance(app: &AppHandle, state: &AppState, on: bool) {
    if on {
        // Asking for the lock by name - from the Settings switch - is the one
        // moment standing down is dropped, so the app tries again. It re-yields
        // on the next launch if the other tool still owns the name.
        state.lock_rival.lock().unwrap().take();
    }
    let cmd = if on { "mutex|on" } else { "mutex|off" };
    match helper::call(app, state, cmd, SLOW_TIMEOUT).await {
        Ok(reply) => helper::note_mutex_held(state, reply.trim() == "1").await,
        Err(e) => eprintln!("[mutex] {}: {}", cmd, e),
    }
}

/// The holder entry of a tool whose job is Roblox multi-instance, as
/// `(pid, image.exe)`, or None for a Roblox client this app can clear.
fn rival_holder(entry: &str) -> Option<(u32, String)> {
    if !is_multi_instance_tool(entry) {
        return None;
    }
    let (pid, image) = entry.split_once(':')?;
    Some((pid.trim().parse::<u32>().ok()?, image.trim().to_ascii_lowercase()))
}

/// Whether this app is standing down because that other tool won the name,
/// re-reading the claim each time so closing it hands multi-instance back here.
async fn yielding_to_rival(app: &AppHandle, state: &AppState) -> bool {
    let rival = state.lock_rival.lock().unwrap().clone();
    let Some((pid, image)) = rival else {
        return false;
    };
    if super::process::rival_still_running(&image, pid).await {
        return true;
    }
    *state.lock_rival.lock().unwrap() = None;
    emit_log(
        app,
        "ok",
        "launch",
        &format!("{} is gone, so this app holds Roblox's single-instance lock again.", image),
        None,
    );
    false
}

/// Called before every launch. The startup hold can fail or be incomplete (a
/// client was already open, or started during the helper's first scan), and
/// nothing would otherwise retry it. A no-op in the helper when both names are
/// already held, so this costs one pipe round trip on the normal path.
pub(super) async fn ensure_singleton_held(app: &AppHandle, state: &AppState) {
    if !crate::settings::get_bool("multiInstance", true) {
        return;
    }
    if yielding_to_rival(app, state).await {
        return;
    }
    set_multi_instance(app, state, true).await;
    if helper::is_holding_mutex(state).await {
        return;
    }
    // A batch of launches all fails the same way; the machine-wide handle scan
    // below is the expensive part, so both are skipped inside the cooldown.
    let now = super::now_ms();
    if now - state.holder_warn_ms.load(Ordering::Relaxed) < HOLDER_WARN_COOLDOWN_MS {
        return;
    }
    state.holder_warn_ms.store(now, Ordering::Relaxed);
    let Some(holders) = super::process::foreign_singleton_holders(app, state).await else {
        // No helper means no handle table to read, so the holder cannot be
        // named. Another Vanta Manager owning the helper is the usual reason;
        // telling the user to close Roblox windows then points at the wrong
        // thing.
        let msg = if helper::another_helper_running() {
            "Could not take Roblox's single-instance lock: another Vanta Manager instance holds the native helper. Close it and restart this one."
        } else {
            "Could not take Roblox's single-instance lock and the native helper is not running, so there is no way to tell what holds it. Restart Vanta Manager and try again."
        };
        emit_log(app, "warn", "launch", msg, None);
        return;
    };
    if let Some(rival) = holders.iter().find_map(|h| rival_holder(h)) {
        // The other tool already defeats the same check and owns a name with one
        // holder, so fighting it cannot work and costs a handle-closing pass on
        // every launch, which would disturb the clients that are open. Stand
        // down and say who has it; launching still goes through them.
        *state.lock_rival.lock().unwrap() = Some(rival.clone());
        emit_log(
            app,
            "warn",
            "launch",
            &format!(
                "{} (pid {}) holds Roblox's single-instance lock. This app will not fight it - \
                 multi-instance runs through that tool, so leave it open and start accounts here \
                 as usual. Turning Multi-instance off here does the same thing permanently.",
                rival.1, rival.0
            ),
            None,
        );
        return;
    }
    if holders.is_empty() {
        emit_log(
            app,
            "warn",
            "launch",
            "Could not take Roblox's single-instance lock. If new instances close right away, close any open Roblox windows and try again.",
            None,
        );
        return;
    }
    emit_log(
        app,
        "warn",
        "launch",
        &format!(
            "Could not take Roblox's single-instance lock; {} still hold it: {}. New instances will close themselves unless you close those first.",
            holders.len(),
            holders.join(", ")
        ),
        None,
    );
}

/// Whether a `pid:image.exe` holder entry is a program whose whole job is
/// Roblox multi-instance, which is what decides whether this app fights for the
/// name or stands down: `MutexHolder.Acquire` can only take it back by closing
/// the handle of a `robloxplayerbeta.exe`, and such a tool is not one.
fn is_multi_instance_tool(entry: &str) -> bool {
    let image = entry.rsplit(':').next().unwrap_or("").to_ascii_lowercase();
    image.contains("multiinstance") || image.contains("multi_instance") || image.contains("multi-inst")
}

// ---- shared sign-in file ----
fn sign_in_protection_enabled() -> bool {
    crate::settings::get_bool("protectSignIn", true) && crate::settings::get_bool("multiInstance", true)
}

async fn set_sign_in_lock(app: &AppHandle, state: &AppState, hold: bool) {
    let cmd = if hold { "signin|on" } else { "signin|off" };
    match helper::call(app, state, cmd, DEFAULT_TIMEOUT).await {
        Ok(reply) if hold && reply.trim() != "1" => emit_log(
            app,
            "warn",
            "launch",
            "Could not protect the Roblox sign-in file. Clients may swap accounts (error 773); close any open Roblox windows and try again.",
            None,
        ),
        Ok(_) => {}
        Err(e) => eprintln!("[signin] {cmd}: {e}"),
    }
}

/// Called just before a client starts, so a launch that fails earlier leaves
/// the file alone.
pub(super) async fn protect_sign_in_for_launch(app: &AppHandle, state: &AppState) {
    if sign_in_protection_enabled() {
        set_sign_in_lock(app, state, true).await;
    }
}

/// Gives the file back once nothing this app launched is running, so Roblox
/// opened normally can sign in as usual.
pub(super) async fn release_sign_in_if_idle(app: &AppHandle, state: &AppState) {
    if state.watched_accounts.lock().unwrap().is_empty() {
        set_sign_in_lock(app, state, false).await;
    }
}

/// Matches the lock to the setting, after it changes while instances may be up.
pub async fn sync_sign_in_protection(app: &AppHandle, state: &AppState) {
    let running = !state.watched_accounts.lock().unwrap().is_empty();
    set_sign_in_lock(app, state, running && sign_in_protection_enabled()).await;
}

// Re-acquires the mutex and re-closes any singleton handles. Roblox exiting
// can leave the name in a state where a fresh acquire is the only way to be
// certain we still own it, which is why kill-all runs this. With a rival tool
// holding the name there is nothing to re-acquire, and the attempt closes
// handles of live clients for nothing.
pub(super) async fn restart_mutex_holder(app: &AppHandle, state: &AppState) {
    if yielding_to_rival(app, state).await {
        return;
    }
    match helper::call(app, state, "mutex|rehold", SLOW_TIMEOUT).await {
        Ok(reply) => helper::note_mutex_held(state, reply.trim() == "1").await,
        Err(e) => eprintln!("[mutex] rehold: {}", e),
    }
}

// Stops the helper and waits for it to actually exit; called right before
// wiping app data, since the running helper holds its own exe file (which
// lives in that folder) open, and Windows won't delete a folder out from
// under an open handle.
pub async fn stop_all_native_helpers(state: &AppState) {
    if let Some(handle) = state.watch_handle.lock().unwrap().take() {
        handle.abort();
    }
    state.antiafk_on.store(false, Ordering::SeqCst);
    helper::shutdown(state).await;
}

// Resets every in-memory field that could otherwise point at data which no
// longer exists after a full app-data wipe (a memoized helper-exe path, a
// cached decryption key derived from a now-deleted salt, tracked PIDs for
// accounts that no longer exist, etc). Deliberately leaves login_cancel
// alone; an in-progress login window closing on its own is harmless.
pub fn reset_state_for_wipe(state: &AppState) {
    // A launch still queued when the user wipes would otherwise run on
    // through its network work before do_launch's storage check rejects it.
    super::launch::cancel_all_launches(state);
    *state.session_pass.lock().unwrap() = None;
    crate::encryption::invalidate_key_cache(state);
    *state.native_helper_path.lock().unwrap() = None;
    // Lift the shutdown latch stop_all_native_helpers set, so the helper is
    // allowed to start again once the folder has been re-created. The sweep
    // flag stays set; we just stopped the only helper there was, so there's
    // nothing stray to clear.
    state.helper_shutdown.store(false, Ordering::SeqCst);
    state.account_pids.lock().unwrap().clear();
    state.manual_priority.lock().unwrap().clear();
    state.watched_accounts.lock().unwrap().clear();
    state.miss_counts.lock().unwrap().clear();
    state.auto_relaunch_history.lock().unwrap().clear();
    state.csrf_cache.lock().unwrap().clear();
    state.ticket_cache.lock().unwrap().clear();
    *state.last_launch_ts.lock().unwrap() = 0;
    // Forget standing down for a rival tool: a fresh helper has to try the name
    // again, and if that tool still owns it the next launch re-detects it.
    *state.lock_rival.lock().unwrap() = None;
}

// ---- anti-AFK ----
// Runs on a background thread inside the one helper process. Toggling it is a
// request, not a spawn/kill, so switching it on and off repeatedly can't leave
// a stray process behind.

/// Longest allowed gap between taps. Roblox kicks at about 20 minutes, and a
/// tap can fail (the window can't be focused, the PC is locked), so this keeps
/// several minutes of retries in hand. Older settings of 18-19 are lowered.
const ANTIAFK_MAX_SECS: i64 = 17 * 60;

/// Seconds between keep-alive taps. Anything under a minute (including unset)
/// falls back to the maximum.
fn antiafk_interval_secs() -> i64 {
    match crate::settings::get_i64("antiAfkInterval") {
        Some(s) if s >= 60 => s.min(ANTIAFK_MAX_SECS),
        _ => ANTIAFK_MAX_SECS,
    }
}

/// The Windows virtual-key code anti-AFK presses: the chosen one, else 0, which
/// the helper reads as its default (Shift). Out-of-range values are ignored.
fn antiafk_key() -> i64 {
    match crate::settings::get_i64("antiAfkKey") {
        Some(vk) if (1..=255).contains(&vk) => vk,
        _ => 0,
    }
}

/// The helper request that arms anti-AFK at the configured interval and key;
/// shared with helper.rs, which re-sends it after restarting a crashed daemon.
pub fn antiafk_command() -> (String, i64) {
    let secs = antiafk_interval_secs();
    (format!("antiafk|{}|{}", secs, antiafk_key()), secs)
}

pub async fn start_antiafk(app: &AppHandle, state: &AppState) {
    if !cfg!(windows) {
        return;
    }
    let (cmd, secs) = antiafk_command();
    match helper::call(app, state, &cmd, DEFAULT_TIMEOUT).await {
        Ok(_) => {
            state.antiafk_on.store(true, Ordering::SeqCst);
            emit_log(
                app,
                "ok",
                "afk",
                &format!("Anti-AFK started (interval: {} min)", secs / 60),
                Some(serde_json::json!({ "intervalSec": secs })),
            );
        }
        Err(e) => {
            eprintln!("[antiafk] {}", e);
            emit_log(
                app,
                "warn",
                "afk",
                &format!("Could not start Anti-AFK: {}", e),
                None,
            );
        }
    }
}

pub fn stop_antiafk(state: &AppState) {
    if !state.antiafk_on.swap(false, Ordering::SeqCst) {
        return; // wasn't running; don't log a stop that never happened
    }
    emit_log(&state.app_handle, "warn", "afk", "Anti-AFK stopped", None);
    // Fire-and-forget: the helper stops its own thread. Nothing to reap.
    let app = state.app_handle.clone();
    tauri::async_runtime::spawn(async move {
        let st = app.state::<AppState>();
        let _ = helper::call(&app, &st, "antiafk|0", DEFAULT_TIMEOUT).await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_multi_instance_tool_is_recognised_by_its_image_name() {
        assert!(is_multi_instance_tool("35692:realmultiinstance.exe"));
        assert!(is_multi_instance_tool("9:Some_Multi-Instance.exe"));
        assert!(!is_multi_instance_tool("4242:robloxplayerbeta.exe"));
        assert!(!is_multi_instance_tool("no-colon-entry"));
    }

    #[test]
    fn standing_down_needs_both_a_pid_and_an_image() {
        // The holder line this machine actually produced, with the image spelled
        // however whoholds got it: the pid is what the re-check looks for.
        assert_eq!(
            rival_holder("107408:RealMultiInstance.exe"),
            Some((107408, "realmultiinstance.exe".to_string()))
        );
        // A Roblox client is something this app can clear, so no standing down;
        // and an entry it cannot re-check must not silence the app permanently.
        assert_eq!(rival_holder("4242:robloxplayerbeta.exe"), None);
        assert_eq!(rival_holder("realmultiinstance.exe"), None);
        assert_eq!(rival_holder("notapid:multiinstance.exe"), None);
    }
}
