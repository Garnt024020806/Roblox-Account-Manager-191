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

`app_data_dir()` is decided once per run (`once_cell::sync::Lazy`, `src-tauri/src/paths.rs`) as the
resolution of, in order:

1. `<exe dir>\data` — if that directory exists **and holds accounts**. This is the portable rule; a
   folder next to the exe needs no pointer and works on any machine. An unused one is skipped, otherwise
   a leftover empty `data` folder would keep winning over the folder picked in the picker, and the app
   would write somewhere the UI just said it was not using.
2. The directory named in `%LOCALAPPDATA%\com.multiroblox.client\location.txt`, if it exists and is a
   directory. Chosen over living inside the data folder: a wipe must not destroy the pointer, and the
   pointer is a machine-local fact.
3. `%APPDATA%\multiroblox` — the current default, unchanged.

If (2) names a folder that is gone (stick unplugged), fall back to (3) and let the UI report the
active folder so the empty list is explainable. Keep the resolution split as a pure function
(`resolve(exe_dir, recorded, fallback) -> PathBuf`, `exe_dir` optional) so the order is testable
without touching env, and keep `data_is_empty(dir)` in `paths.rs` because both `resolve` and the
commands need it.

### 2. Commands (`src-tauri/src/commands.rs`, registered in `lib.rs`)

- `data_info()` (async) → `{ current, portable, recorded, empty, drives: [{ root, kind, dataPath, freeGb }] }`.
  Drive enumeration takes the letters `GetLogicalDrives` reports — an in-memory bitmask, so an absent
  letter costs nothing — then `GetDriveTypeW` for `kind` (`usb`/`disk`/`network`, anything else skipped)
  and `GetDiskFreeSpaceExW` for `freeGb`. It runs on a blocking thread with a 3-second deadline and
  returns no drives when it runs out, because a card reader with no card can hold one probe for seconds
  and this is asked before the startup picker is drawn. The volume label is left out:
  `GetVolumeInformationW` needs five out-params for text nobody picks a folder by. `dataPath` names the
  folder on that drive that already holds accounts (`data` or `VantaData`), so the picker can point
  straight at it.
- `data_set_dir(path: Option<String>)` → `{ ok, error }`.
  - `None` clears the pointer (back to the default folder).
  - Validate at this boundary: absolute path, not a drive root (`parent().is_none()` — counting
    components misses `C:\`, which is Prefix + RootDir), not the active folder or inside it, created if
    missing, and writable (create then delete a probe file). Return the reason as text for the modal.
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
- the recorded folder is there but not reachable (`info.stale` — an unplugged stick means the app is
  about to write somewhere he never picked, and a silent fallback to an old account list is the exact
  failure this feature is supposed to prevent), or
- no recorded folder exists and the active folder holds no accounts (a genuinely fresh install), or
- the `askDataDir` setting is on.

Contents: the active folder, one button per drive (USB marked, filling the path box rather than
committing, since a drive root is rejected), `Use this PC`, a text input for a pasted path, and an
*Ask which folder every start* checkbox bound to `askDataDir`. Picking a path calls `data_set_dir`,
which restarts. A one-line hint that a stick used across PCs needs an encryption key. Escape and a
backdrop click cannot dismiss it (`renderer.js` keeps `m-datadir` open); it is a gate, not a dialog.
Re-picking the folder already in use answers `ok` without a restart, and a recorded folder that has
gone missing is named in red inside the modal.

Because the modal appears once per machine, Settings → About also shows the folder in use
(`stat-data-dir`), with the missing folder named next to it when the pointer is stale.

### 4. Wipe guard (`src-tauri/src/storage.rs`)

`wipe_app_data` copies the five data files to a sibling folder named
`<data folder>-backup-<YYYYmmdd-HHMMSS>` (so `VantaData-backup-20261226-173428`) before
`remove_dir_all`. The other four files are best-effort, but **a wipe that could not copy
`accounts.json` stops without deleting anything** and says so.

This is a change from the first draft, which let a failed copy wipe anyway so the "I forgot my key"
escape hatch always worked. The escape hatch is what deleted the whole account list once already, and
a copy that fails usually means the disk is full or the stick is write-protected — both fixable in a
minute. Starting over is still possible: delete the folder in Explorer. The confirm text now describes
what actually happens, and the button names the copy folder when it succeeds.

Two wipes in the same second get `-2` on the second folder: the timestamp is only second-accurate, and
the second copy is usually the emptier one.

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
