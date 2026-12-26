// The folder is still called "multiroblox" (the app is now Vanta Manager): renaming
// it would orphan every existing user's saved accounts and settings.
// Hardcoded to match the old Electron build's userData path; Tauri's
// default app_data_dir() would pick a different folder and orphan existing
// users' saved data on upgrade.
use once_cell::sync::Lazy;
use std::path::{Path, PathBuf};

/// A `data` folder beside the exe makes the whole install portable, which is the
/// only way a stick can carry its own accounts without a per-machine pointer.
pub fn portable_dir(exe_dir: &Path) -> PathBuf {
    exe_dir.join("data")
}

/// "Nothing saved here." A file that exists but can't be read is not empty, so
/// a folder that does hold accounts is never treated as a spare one.
pub fn data_is_empty(dir: &Path) -> bool {
    let file = dir.join("accounts.json");
    match std::fs::read_to_string(&file) {
        Ok(text) => text.trim_start_matches('\u{feff}').trim() == "[]",
        Err(_) => !file.exists(),
    }
}

/// Pure so the ordering is testable without touching the environment.
///
/// An empty `data` folder beside the exe is skipped on purpose. It counts as a
/// choice only once accounts live there; otherwise a leftover empty folder would
/// shadow the folder picked in the startup picker, and the app would keep writing
/// to a place the user just refused.
fn resolve(exe_dir: Option<&Path>, recorded: Option<&Path>, fallback: &Path) -> PathBuf {
    if let Some(e) = exe_dir {
        let portable = portable_dir(e);
        if portable.is_dir() && !data_is_empty(&portable) {
            return portable;
        }
    }
    match recorded {
        Some(r) if r.is_dir() => r.to_path_buf(),
        // A recorded folder that isn't there is an unplugged stick, not a
        // misconfiguration; the UI reports which folder is in use.
        _ => fallback.to_path_buf(),
    }
}

fn default_dir() -> PathBuf {
    let base = std::env::var("APPDATA").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(base).join("multiroblox")
}

/// Machine-local note of the folder the user picked. Kept outside the data
/// folder so wiping that one cannot destroy the pointer to it.
pub fn pointer_path() -> PathBuf {
    let local = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .map(|h| PathBuf::from(h).join("AppData").join("Local"))
        })
        .unwrap_or_else(std::env::temp_dir);
    local.join("com.multiroblox.client").join("location.txt")
}

pub fn read_pointer() -> Option<PathBuf> {
    let text = std::fs::read_to_string(pointer_path()).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

pub fn write_pointer(dir: &Path) -> Result<(), String> {
    // Exactly one line, no control characters: read_pointer hands the whole trimmed
    // file back as the path, so a newline embedded here would make the next boot use
    // a folder nobody chose.
    let text = dir.display().to_string();
    if text.lines().count() != 1 || text.chars().any(char::is_control) {
        return Err("that folder path cannot be remembered".into());
    }
    crate::jsonfile::write_atomic(&pointer_path(), &format!("{text}\n"))
        .map_err(|e| format!("{}: {}", pointer_path().display(), e))
}

pub fn clear_pointer() {
    let _ = std::fs::remove_file(pointer_path());
}

/// Where the exe lives, which is what makes a `data` folder beside it portable.
pub fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
}

/// Decided once per run: portable marker, then the recorded folder, then the
/// historic default. Every store reads its path through these functions, so
/// nothing else needs to know the folder moved.
static DATA_DIR: Lazy<PathBuf> = Lazy::new(|| {
    resolve(exe_dir().as_deref(), read_pointer().as_deref(), &default_dir())
});

pub fn app_data_dir() -> PathBuf {
    let dir = DATA_DIR.clone();
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn settings_path() -> PathBuf {
    app_data_dir().join("settings.json")
}
pub fn accounts_path() -> PathBuf {
    app_data_dir().join("accounts.json")
}
pub fn packages_path() -> PathBuf {
    app_data_dir().join("packages.json")
}
pub fn genhistory_path() -> PathBuf {
    app_data_dir().join("genhistory.json")
}
pub fn local_state_path() -> PathBuf {
    app_data_dir().join("Local State")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join("mr-paths-tests").join(format!(
            "{}-{}",
            std::process::id(),
            name
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_data_folder_next_to_the_exe_wins_over_everything() {
        let root = scratch("marker");
        let exe_dir = root.join("Vanta");
        let marker = portable_dir(&exe_dir);
        std::fs::create_dir_all(&marker).unwrap();
        std::fs::write(
            marker.join("accounts.json"),
            r#"[{"id":"a1","cookie":"enc:x"}]"#,
        )
        .unwrap();
        let recorded = root.join("elsewhere");
        let fallback = root.join("default");
        std::fs::create_dir_all(&recorded).unwrap();
        assert_eq!(resolve(Some(&exe_dir), Some(&recorded), &fallback), marker);
    }

    #[test]
    fn an_unused_data_folder_beside_the_exe_does_not_override_a_chosen_folder() {
        let root = scratch("empty-marker");
        let exe_dir = root.join("Vanta");
        let marker = portable_dir(&exe_dir);
        std::fs::create_dir_all(&marker).unwrap();
        let recorded = root.join("chosen");
        std::fs::create_dir_all(&recorded).unwrap();
        assert_eq!(
            resolve(Some(&exe_dir), Some(&recorded), &root.join("default")),
            recorded
        );
    }

    #[test]
    fn a_folder_is_only_unused_until_an_accounts_file_holds_someone() {
        let root = scratch("empty-check");
        std::fs::create_dir_all(&root).unwrap();
        assert!(data_is_empty(&root), "no file at all");
        std::fs::write(root.join("accounts.json"), "[]").unwrap();
        assert!(data_is_empty(&root), "an empty list is still nothing saved");
        std::fs::write(root.join("accounts.json"), "\u{feff}[]\n").unwrap();
        assert!(data_is_empty(&root), "a BOM and a newline are still nothing");
        std::fs::write(root.join("accounts.json"), r#"[{"id":"a1"}]"#).unwrap();
        assert!(!data_is_empty(&root), "one saved account is not empty");
    }

    #[test]
    fn a_folder_whose_accounts_file_cannot_be_read_is_not_empty() {
        // Read-only folders and locked files answer Err while the file is right
        // there; treating that as empty would let the picker walk away from real
        // accounts (and let a wipe skip the backup).
        let root = scratch("unreadable");
        std::fs::create_dir_all(root.join("accounts.json")).unwrap();
        assert!(!data_is_empty(&root), "a directory named accounts.json is not nothing");
    }

    #[test]
    fn a_recorded_folder_is_used_when_there_is_no_marker() {
        let root = scratch("recorded");
        let exe_dir = root.join("Vanta");
        std::fs::create_dir_all(&exe_dir).unwrap();
        let recorded = root.join("chosen");
        let fallback = root.join("default");
        std::fs::create_dir_all(&recorded).unwrap();
        assert_eq!(
            resolve(Some(&exe_dir), Some(&recorded), &fallback),
            recorded
        );
    }

    #[test]
    fn an_unavailable_recorded_folder_falls_back_to_default() {
        let root = scratch("gone");
        let exe_dir = root.join("Vanta");
        std::fs::create_dir_all(&exe_dir).unwrap();
        assert_eq!(
            resolve(
                Some(&exe_dir),
                Some(&root.join("unplugged-stick")),
                &root.join("default")
            ),
            root.join("default")
        );
    }

    #[test]
    fn with_neither_marker_nor_pointer_it_is_the_default_folder() {
        let root = scratch("plain");
        let exe_dir = root.join("Vanta");
        std::fs::create_dir_all(&exe_dir).unwrap();
        assert_eq!(
            resolve(Some(&exe_dir), None, &root.join("default")),
            root.join("default")
        );
    }
}
