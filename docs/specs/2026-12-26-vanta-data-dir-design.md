# Vanta Manager — selectable data folder + wipe guard

Date: 2026-12-26 · Target: source tree `Vanta-Manager-1.2.9/VantaManager` · Basis: fork patch, not upstream PR

## Intent

GarN runs Roblox farms and wants the manager to travel on a USB stick. Today the data folder is
hardcoded to `%APPDATA%\multiroblox` (`src-tauri/src/paths.rs:8`), so nothing follows the exe, and on
2026-12-26 his whole account list was destroyed by the one code path that removes that folder —
the red **Clear data** button on the encryption popup (`src/index.html:943` → `clear_app_data` →
`storage::wipe_app_data` → `remove_dir_all`, `src-tauri/src/storage.rs:550`). The wipe bypasses the
Recycle Bin and leaves no copy, so the loss was permanent.

He does not want to be forced into passphrase mode, but passphrase mode is the only mode whose
cookies survive a move to another PC (the default mode wraps an AES key with DPAPI, which is bound
to the Windows user — `src-tauri/src/crypto.rs:174-190`).

## Goals

- Running `VantaManager.exe` from a folder on a USB stick keeps all data next to the exe, with no setup.
- Any other folder on the machine can be picked at startup, and the choice survives restarts.
- The picker can be told to appear on every start, for a PC that boots several rigs from one stick.
- A data wipe can never again be the last copy of the accounts file.

## Non-goals

- Recovering the accounts already destroyed (nothing left on disk to recover from).
- A native folder-picker dialog (`tauri-plugin-dialog` would be a new dependency, plus capabilities and Cargo.lock churn).
- Moving where Roblox/bootstrapper installs are discovered — `native/install.rs` reads `%APPDATA%`/`%LOCALAPPDATA%`
  by design and stays untouched.
- Two manager instances sharing one data folder concurrently.

## Anti-goals

- Prompting on every launch for a user who picked a folder once.
- Silently reading an empty account list because the chosen folder (or the drive it lives on) is
  unavailable — the user must be able to see which folder is in use.

## Constraints

- The build needs `cargo` only: `build.bat` runs `csc.exe` (present via VS2022) then
  `cargo build --release`, and `tauri.conf.json` has `frontendDist: "../src"` with no
  `beforeBuildCommand`, so Node/npm are not required.
- `paths::app_data_dir()` calls `create_dir_all` on every read. Keep that behaviour; the folder is
  allowed to be missing until first write.
- Every store already takes a `fn() -> PathBuf` and resolves lazily (`AccountStore::new(accounts_path)`,
  `settings::STORE`, `ListFile::new(packages_path)`), so a dynamic `app_data_dir()` needs no call-site edits.
- On FAT32/exFAT sticks the `chrome-for-login` download (~200 MB, `login.rs:40`) lands on the stick,
  so the first sign-in is slow. Accepted.
- Existing installs must keep reading `%APPDATA%\multiroblox` exactly as now.

## Approaches considered

1. **Launch-script override** — a `.bat` on the stick setting `APPDATA=` before starting the exe.
   Zero code, works today. Rejected as the whole answer: it cannot be chosen at open, and it
   redirects `native/install.rs`'s bootstrapper discovery too, so Roblox installs must be picked by
   hand on every machine.
2. **Portable marker + in-app picker + wipe backup** (chosen) — a path-resolution order in `paths.rs`,
   two commands, a startup modal built from markup the app already has, and a backup before the wipe.
   ~120 lines across 6 files, no new dependency, and it fixes the actual cause of the data loss.
3. **Native folder dialog** — same behaviour with a better picker, but adds a plugin, a capability
   entry and a lockfile diff. Rejected: typing a path plus drive buttons covers the need.

## Design

### 1. Resolution order (`src-tauri/src/paths.rs`)

`app_data_dir()` becomes a cached (`OnceLock<PathBuf>`) resolution of, in order:

1. `<exe dir>\data` — if that directory exists. This is the portable rule; a folder next to the exe
   needs no pointer and works on any machine.
2. The directory named in `%LOCALAPPDATA%\com.multiroblox.client\location.txt`, if it exists and is a
   directory. Chosen over living inside the data folder: a wipe must not destroy the pointer, and the
   pointer is a machine-local fact.
3. `%APPDATA%\multiroblox` — the current default, unchanged.

If (2) names a folder that is gone (stick unplugged), fall back to (3) and let the UI report the
active folder so the empty list is explainable. Keep the resolution split as a pure function
(`resolve(exe_dir, pointer, fallback) -> PathBuf`) so the order is testable without touching env.

### 2. Commands (`src-tauri/src/commands.rs`, registered in `lib.rs`)

- `data_info()` → `{ current, portable, pointer, drives: [{ root, label, kind, freeGb }] }`.
  Drive enumeration via `GetLogicalDrives` + `GetDriveTypeW` + `GetVolumeInformationW`; the `windows`
  crate is already a dependency and `Win32_Storage_FileSystem` is already an enabled feature.
  `kind` distinguishes `removable` so USB sticks read as USB.
- `data_set_dir(path: Option<String>)` → `{ ok, error }`.
  - `None` clears the pointer (back to the default folder).
  - Validate at this boundary: absolute path, not a drive root, created if missing, and writable
    (create then delete a probe file). Return the reason as text for the modal to show.
  - When the current folder holds accounts and the target is empty, copy
    `accounts.json`, `settings.json`, `packages.json`, `genhistory.json` and `Local State` into the
    target first, so picking a folder never looks like losing the list again.
  - On success, `app.restart()`. Mid-session relocation is out of scope: the settings and account
    caches are already populated from the old path, and restarting is one line instead of a
    re-init path through five modules.

### 3. Startup picker (`src/index.html`, `src/renderer.js`, `src/tauri-bridge.js`)

A modal on the existing `.overlay`/`.modal` classes, shown from `init()` **before** the encryption
gate (that gate reads settings, which live in the folder being chosen), when:

- the portable rule is not in effect, and either
- no pointer exists and the default folder holds no accounts (a genuinely fresh install), or
- the `askDataDir` setting is on.

Contents: the active folder, one button per drive (USB marked), `This PC (default)`, a text input for
a pasted path, and an *Ask which folder every start* checkbox. Picking a drive or pasting a path calls
`data_set_dir`, which restarts. A one-line hint that a stick used across PCs needs an encryption key.

### 4. Wipe guard (`src-tauri/src/storage.rs`)

`wipe_app_data` copies the five data files to `%APPDATA%\multiroblox-backup-<YYYYmmdd-HHMMSS>` before
`remove_dir_all`, best-effort: a failed copy still wipes, so the "I forgot my key" escape hatch keeps
working. The popup's confirm text names the backup folder.

## Left to the builder

Exact modal copy, whether free space is shown per drive, and how the backup folder is named, as long
as it is outside the folder being wiped.

## Verification

- `cargo test --manifest-path src-tauri/Cargo.toml --lib` plus new tests: resolution order
  (marker beats pointer beats default; missing pointer falls back), `data_set_dir` validation
  (drive root rejected, unwritable path rejected, missing dir created), copy-on-move leaves both
  folders readable, and wipe leaves a restorable backup.
- Manual, by GarN: build → run from `U:\Vanta\VantaManager.exe` → accounts land in `U:\Vanta\data`;
  unplug and run the same exe on the PC → default folder is used and the modal says so.
