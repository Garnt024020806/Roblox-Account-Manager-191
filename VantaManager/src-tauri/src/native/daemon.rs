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
    let cmd = if on { "mutex|on" } else { "mutex|off" };
    match helper::call(app, state, cmd, SLOW_TIMEOUT).await {
        Ok(reply) => helper::note_mutex_held(state, reply.trim() == "1").await,
        Err(e) => eprintln!("[mutex] {}: {}", cmd, e),
    }
}

// Called before every launch. The startup hold can fail or be incomplete (a
// client was already open, or started during the helper's first scan), and
// nothing would otherwise retry it. A no-op in the helper when both names are
// already held, so this costs one pipe round trip on the normal path.
pub(super) async fn ensure_singleton_held(app: &AppHandle, state: &AppState) {
    if !crate::settings::get_bool("multiInstance", true) {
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
            "Could not take Roblox's single-instance lock; {} still hold it: {}. {}",
            holders.len(),
            holders.join(", "),
            if holders.iter().any(|h| is_multi_instance_tool(h)) {
                // Held by a peer rather than by a client this app can clear the
                // name from, so re-holding will not fix it either.
                "One of those is a program that defeats the same check, and the lock has a single owner - this app can take the name back from a Roblox client, not from that. Close the other tool, or turn Multi-instance off here and let it do the job."
            } else {
                "New instances will close themselves unless you close those first."
            }
        ),
        None,
    );
}

/// Whether a `pid:image.exe` holder entry looks like a program whose job is
/// Roblox multi-instance, so the warning can say why retrying cannot help:
/// `MutexHolder.Acquire` can only take the name back by closing the handle of a
/// `robloxplayerbeta.exe`, and such a tool is not one. The image name changes
/// the wording only - every holder is listed whatever it is called.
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
// certain we still own it, which is why kill-all runs this.
pub(super) async fn restart_mutex_holder(app: &AppHandle, state: &AppState) {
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
    fn a_rival_multi_instance_tool_changes_the_advice_not_the_list() {
        assert!(is_multi_instance_tool("35692:realmultiinstance.exe"));
        assert!(is_multi_instance_tool("9:Some_Multi-Instance.exe"));
        assert!(!is_multi_instance_tool("4242:robloxplayerbeta.exe"));
        assert!(!is_multi_instance_tool("no-colon-entry"));
    }
}
