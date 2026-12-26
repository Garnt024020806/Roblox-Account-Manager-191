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

/// Pure so the ordering is testable without touching the environment.
fn resolve(exe_dir: Option<&Path>, recorded: Option<&Path>, fallback: &Path) -> PathBuf {
    if let Some(e) = exe_dir {
        let portable = portable_dir(e);
        if portable.is_dir() {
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
    crate::jsonfile::write_atomic(&pointer_path(), &format!("{}\n", dir.display()))
        .map_err(|e| format!("{}: {}", pointer_path().display(), e))
}

pub fn clear_pointer() {
    let _ = std::fs::remove_file(pointer_path());
}

/// Decided once per run: portable marker, then the recorded folder, then the
/// historic default. Every store reads its path through these functions, so
/// nothing else needs to know the folder moved.
static DATA_DIR: Lazy<PathBuf> = Lazy::new(|| {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    resolve(exe_dir.as_deref(), read_pointer().as_deref(), &default_dir())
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
        let recorded = root.join("elsewhere");
        let fallback = root.join("default");
        std::fs::create_dir_all(&recorded).unwrap();
        assert_eq!(resolve(Some(&exe_dir), Some(&recorded), &fallback), marker);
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
