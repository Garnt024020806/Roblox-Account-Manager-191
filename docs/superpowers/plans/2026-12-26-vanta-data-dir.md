# Vanta Manager selectable data folder — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Let Vanta Manager keep its accounts/settings in a folder the user picks (next to the exe on a USB stick, or anywhere on the PC), and make the destructive "Clear data" wipe leave a restorable copy.

**Architecture:** `paths::app_data_dir()` stays the single source of truth and becomes a cached three-step resolution (portable marker → recorded folder → `%APPDATA%\multiroblox`), so no other Rust module changes its path calls. Two new Tauri commands expose the active folder and the drive list, and let the frontend record a new choice before `app.restart()`. The wipe guard is a copy step inside `storage::wipe_app_data`.

**Tech Stack:** Rust 2021 / Tauri 2 (`src-tauri/`), vanilla JS frontend (`src/`), `windows` crate for drive probing, `serde_json`, `once_cell`.

**Spec:** `docs/specs/2026-12-26-vanta-data-dir-design.md`

## Status (2026-12-26, after review)

Tasks 2-6 are written (commits `3cf9c1e`..`1c73e88`), and a review pass on 2026-12-26 fixed:

- an empty `<exe>\data` folder used to beat the recorded folder, so a picked folder never took effect
  (`paths.rs::resolve`, plus the picker's own idea of "already chosen") — task 3
- the startup gate asked on every launch, against the anti-goal below; it is back to asking once per
  machine unless `askDataDir` is ticked, and `data_info` reports `recorded` again — task 4, task 6
- the clear-data confirm text named `multiroblox-backup-<date>` while the copy is named after the
  folder actually in use — task 6 step 5
- `data_info` blocked the window while it probed `A:`–`Z:`; it is an async command now, takes only the
  letters `GetLogicalDrives` reports, and gives up after 3 seconds with no drive buttons (task 4)

A second pass (three read-only audits plus a re-read of the whole flow) fixed, on 2026-12-26:

- **a recorded folder that is no longer there was silent.** `data_info` splits it into `recorded` vs
  `stale`, the gate asks when the pointer is stale, the modal names the missing folder, and Settings →
  About shows the folder in use all the time (`renderer.js::showDataDir`, `index.html#dd-stale`,
  `#stat-data-dir`). The spec's anti-goal of "an unexplained empty account list" was still reachable
  through this door.
- **re-picking the folder you are already in was an error** ("is inside the folder already in use"),
  and the drive button prefills exactly that path. `data_set_dir` answers `ok` and does nothing.
- **a path that merely spelled the same folder differently slipped every guard**, and a folder
  *containing* the active data folder was accepted (it then copied the five files into the parent,
  leaving two account lists). New `path_key`/`same_folder`/`is_inside` compare canonicalised,
  case-folded paths and both nesting directions are rejected.
- **the move could overwrite real files in the target** (`accounts_are_copied_only_when_the_target_
  has_none` only looks at `accounts.json`, so a target with a `Local State` from another browser
  profile had it replaced). `copy_data_files` now refuses any target file that is not an empty JSON
  shape, and takes back the files it had already copied when it refuses.
- **the restart skipped cleanup.** `data_set_dir` is a sync command, i.e. the main thread, and
  `AppHandle::restart` says outright it cannot deliver `RunEvent::Exit` from there — so the CPU caps
  stayed on running Roblox clients and the helper never got its EOF. It uses `request_restart` now.
- **two saves from two instances could land on one temp name** (`jsonfile::write_atomic` counted from 0
  in each process). The process id is in the name.
- **`write_pointer` accepted a path containing a newline**, and `read_pointer` hands the whole file
  back as the path, so the next boot would use a folder nobody chose. It is refused now.
- **the wipe could destroy the accounts it had just failed to copy.** It stops without deleting
  anything when `accounts.json` is present but not in the copy, and answers with where the copy went
  so the button can name it instead of promising one. Two wipes in one second get separate copies.
  (Spec §4 updated; the old "a failed copy still wipes" line was wrong.)
- **generated-account history lost its unreadable entries.** `HistoryStore::read` blanked anything it
  could not decrypt, and the next save wrote the blank over the only copy. The stored text stays put
  now, and the rows say "Saved with another key" instead of showing the ciphertext or an empty
  password (which also stops a pointless sign-in attempt with garbage).
- **every cookie looked corrupt with no explanation** when a folder opened under a different Windows
  login, because the default key is per-user. One plain line in the log says what happened and what to
  do about it (`flagInvalidCookies`).
- Ctrl+N could open the add-account modal over the folder gate.

A third pass ran the real frontend in a browser (`scratch-vanta-js/uiharness`, the shipped `index.html`
and `renderer.js` with only `tauri-bridge.js` swapped for a stand-in that answers `window.api`), which
found what reading had not:

- **choosing a folder wrote `settings.json` twice.** `saveDataDirChoice` saved the "ask every start"
  tick and then called `chooseDataDir`, which saved it again — two writes back to back, right before a
  restart. The tick is now saved once per route: by `chooseDataDir` when a path was typed, by
  `saveDataDirChoice` when it just closes.
- **the copy button in the account history copied sealed text as if it were a password.** A row whose
  password this machine cannot open now copies the name only and says so. The same guard covers
  "sign in and add": it is refused only when *both* ways in are unreadable, so a row that has a usable
  cookie still works (the check had been password-only).
- Verified by clicking, not by reading: the gate opens for a fresh install, an unplugged stick (naming
  the missing folder in red) and a ticked "ask every start"; it stays closed for a recorded folder and
  for a stick with `data` beside the exe; the drive chip fills the path box; backdrop/Escape/Ctrl+N
  cannot dismiss it; a backend refusal appears in the modal and leaves it open; Clear data names the
  copy folder it made and puts its button back on a refusal; a locked history row shows the chip and no
  peek button; an all-cookies-corrupt folder logs the one plain line.

## Fixed after that pass (commit `af3faab`)

- `skipEnc()` had no button. `#enc-skip` ("No key") is back in `m-enc`, shown only in `setup` mode: on a
  fresh install the modal was otherwise un-closable (`data-backdrop-close="false"`), so the choices were
  set a key or wipe the data. In `locked` mode it stays hidden, because clearing a key that already
  sealed accounts would read as a wrong key forever. `skipEnc` now also disables `enc-action`, the same
  guard `submitEnc` uses, so both buttons cannot run `continueInit` twice.
- The countdown now has its markup: `#strip-trim-timer` / `#strip-trim-left` sit in the accounts strip
  header between Anti-AFK and Auto layout, and click opens Settings (`goTo('settings')`) where the
  toggle lives. `paintTrimTimer` needed no change.
- `genHistCopy` copies the name alone when there is no readable password, so an entry saved without one
  no longer pastes as `name:`.

Left as-is after the same pass, deliberately:

- The other synchronous commands that touch the disk (`settings_save`, `roblox_list_installs`, the
  fflag and fps readers, `fps::FILE_LOCK`) can freeze the window for seconds on a slow or network
  `AppData`. Same shape as the `data_info` bug, wider blast radius, and every one of them has call
  sites in the launch path that need testing in-game. Not touched here.
- The ~150 MB Chrome download now gives up after 60 idle seconds instead of hanging forever, but it is
  still not cancellable from the UI while it is running.
- `askDataDir` is not in the settings defaults map. Absent reads as off, which is the wanted default.
- The tick is saved into the folder in use, so pointing at a folder that already has its own
  `settings.json` keeps that folder's tick rather than the one just clicked. Consistent with
  "settings belong to the data set", just not obvious.
- The Chrome download, the helper shutdown deadline, and the launch-cancel leak from the audits are
  still open.

The Rust toolchain (cargo 1.101 + MSVC Build Tools) was installed on 2026-12-26 so this could actually
be compiled and run. `node --check` passes on all three files in `src/`, and the startup gate plus the
cookie paste path have logic tests in `scratch-vanta-js/` (outside the repo), next to the browser harness
described above. Frontend changes only reach the exe through a rebuild, because `frontendDist: "../src"`
is embedded at compile time; the assets are stored compressed, so a text search of the binary proves
nothing about which version went in — the build is matched by its timestamps.

Still never exercised: a real painted window (pointer clicks land only after the panel is visible), an
actual stalled download, a disk that refuses the wipe copy, and a folder switch on a machine with
Roblox clients running.

The checkboxes below are **not** ticked, because nothing here has been compiled or run: this machine
has no `cargo` and no MSVC linker, so `cargo test`, `cargo clippy`, `cargo build` and every manual
smoke case (task 1 step 3, task 4 step 5, task 5, task 6 step 6, task 7) are still open. The Rust tests
for the fixes above are written but have never executed.

## Global Constraints

- No new crates. `windows` 0.58 is already a dependency with `Win32_Storage_FileSystem` and `Win32_Foundation` enabled; if a symbol needs another feature, add the feature to the existing list rather than a crate.
- `app_data_dir()` keeps its signature `() -> PathBuf` and keeps calling `create_dir_all` on the result.
- The default folder name stays `multiroblox` (renaming orphans existing installs — see the comment at `src-tauri/src/paths.rs:1`).
- Test command: `cargo test --manifest-path src-tauri/Cargo.toml --lib`. Tests never touch `%APPDATA%`; they use `std::env::temp_dir()` scratch folders, as `jsonfile.rs` and `settings.rs` tests already do.
- Comments: English, only the why the code can't show. The codebase carries no other language.
- `src/` is plain files served by `frontendDist`; there is no bundler and no JS test runner, so frontend tasks end in a manual smoke list, not an automated test.
- Existing installs with no marker and no recorded folder must resolve to exactly the same path as 1.2.9.

## Review Focus

- Recorded folder unreadable because the stick is unplugged → fall back to the default folder and show the active folder in the picker, never an unexplained empty account list. (Task 3)
- Recorded folder that already holds a data set from another PC → the copy step must leave it alone, not overwrite `accounts.json`. (Task 5)
- Target folder that exists but cannot be written (write-protected stick, full disk) → rejected before the pointer is written, so a failed pick cannot strand the next boot. (Task 5)
- A chosen path that is a drive root, or inside the folder currently in use → rejected; otherwise the app dumps `RobloxNative.exe` and a ~200 MB Chrome download at the root of a drive, or nests its own data folder inside itself. (Task 5)
- Upgrading a 1.2.9 user who never picks a folder → identical path, identical data, no new prompt. (Task 3, Task 6)

---

### Task 1: Toolchain and green baseline

**Files:**
- Create: `.git/` (repo at `C:\Users\Administrator\Downloads\Vanta-Manager-1.2.9`)
- Read: `VantaManager/build.bat`, `rustup-install.log`

**Interfaces:**
- Produces: a working `cargo`, and a passing test suite to diff against.

- [ ] **Step 1: Confirm rustup landed** — `"$HOME/.cargo/bin/cargo.exe" --version`. Rust 1.101 is installed; expected: prints a version.
- [ ] **Step 2: Confirm the MSVC linker is present** — `Get-ChildItem "C:\Program Files*\Microsoft Visual Studio\2022\*\VC\Tools\MSVC\*\bin\Hostx64\x64\link.exe"`. Expected: a path. If empty, **stop**: VS 2022 is installed with the .NET workload only, and the `Microsoft.VisualStudio.Workload.VCTools` workload (plus Windows SDK) has to be added through the VS Installer — that download is ~2 GB and needs the user's go-ahead.
- [ ] **Step 3: Baseline test run** — `PATH="$HOME/.cargo/bin:$PATH" cargo test --manifest-path VantaManager/src-tauri/Cargo.toml --lib`. Expected: compiles and passes (first run fetches ~600 crates, 10-20 min).
- [ ] **Step 4: Checkpoint the untouched tree**

```bash
git init -q && git add -A && git commit -qm "Vanta Manager 1.2.9 source, untouched"
```

### Task 2: Wipe leaves a backup

This is the change that addresses the actual data loss; it depends on nothing else and is worth shipping first.

**Files:**
- Modify: `VantaManager/src-tauri/src/storage.rs` (`wipe_app_data`, line ~546)
- Test: same file, existing `mod tests`

**Interfaces:**
- Produces: `fn backup_dir_for(dir: &Path, now: &str) -> PathBuf` and `fn back_up_before_wipe(dir: &Path) -> Option<PathBuf>`; `wipe_app_data` returns the backup path in its `Ok` value only as a log line — signature stays `-> std::io::Result<()>`.

- [ ] **Step 1: Write the failing test** — `backup_dir_for` puts the copy beside the folder being wiped, never inside it, and is time-stamped:

```rust
#[test]
fn wipe_backup_lands_beside_not_inside_the_folder() {
    let dir = dir("wipe-backup");           // temp_dir()/mr-<name>-<n>/multiroblox
    let b = backup_dir_for(&dir, "20261226-173428");
    assert_eq!(b, dir.parent().unwrap().join("multiroblox-backup-20261226-173428"));
}
```

- [ ] **Step 2: Run it, expect FAIL** (`backup_dir_for` undefined).
- [ ] **Step 3: Implement** `backup_dir_for(dir, now)` (join the parent with `format!("{}-backup-{}", file_name, now)`), and `back_up_before_wipe(dir) -> Option<PathBuf>` that copies `accounts.json`, `settings.json`, `packages.json`, `genhistory.json` and `Local State` into that folder and returns it, or `None` when nothing copied. Call it as the first statement of `wipe_app_data`'s closure body and `eprintln!` the destination.
- [ ] **Step 4: Add the second test** — a folder holding `accounts.json` yields a backup that still contains it after `wipe_app_data` returns; an empty folder yields no backup directory at all.
- [ ] **Step 5: `cargo test --manifest-path VantaManager/src-tauri/Cargo.toml --lib` → PASS**
- [ ] **Step 6: Commit** — `git add VantaManager/src-tauri/src/storage.rs && git commit -m "Back up the data folder before clearing it"`

### Task 3: Data folder resolution

**Files:**
- Modify: `VantaManager/src-tauri/src/paths.rs`
- Test: same file, new `#[cfg(test)] mod tests`

**Interfaces:**
- Consumes: nothing.
- Produces: `fn resolve(exe_dir: &Path, recorded: Option<&Path>, fallback: &Path) -> PathBuf`, `fn pointer_path() -> PathBuf`, `fn read_pointer() -> Option<PathBuf>`, `fn portable_dir(exe_dir: &Path) -> PathBuf`; `app_data_dir()` returns the resolved path and still creates it. `settings_path()`, `accounts_path()` etc. are untouched and follow automatically because they call `app_data_dir()` per access.

- [ ] **Step 1: Write the failing tests** — the whole ordering in one block, using temp dirs and no env:

```rust
#[test]
fn a_data_folder_next_to_the_exe_wins_over_everything() { /* marker dir exists + recorded + fallback -> marker */ }

#[test]
fn a_recorded_folder_is_used_when_there_is_no_marker() { /* -> recorded */ }

#[test]
fn an_unavailable_recorded_folder_falls_back_to_default() { /* recorded points at a missing dir -> fallback */ }

#[test]
fn with_neither_marker_nor_pointer_it_is_the_default_folder() { /* -> fallback, unchanged 1.2.9 behaviour */ }
```

- [ ] **Step 2: Run, expect FAIL** (`resolve` undefined).
- [ ] **Step 3: Implement `paths.rs`** — `portable_dir(exe_dir) = exe_dir.join("data")`; `resolve` = marker if `is_dir()`, else recorded if `is_dir()`, else fallback; `pointer_path()` = `%LOCALAPPDATA%\com.multiroblox.client\location.txt`, using the same `LOCALAPPDATA`-then-`USERPROFILE` fallback as `fps.rs:47`; `read_pointer()` = trimmed file contents, `None` if absent/blank. Cache in `static DATA_DIR: Lazy<PathBuf>` (`once_cell::sync::Lazy`, already used in `jsonfile.rs`) computed from `std::env::current_exe().parent()` + `read_pointer()` + `appdata\multiroblox`; `app_data_dir()` returns a clone and calls `create_dir_all` on it.
- [ ] **Step 4: Run, expect PASS** (4 tests).
- [ ] **Step 5: Commit** — `git commit -am "Resolve the data folder from a portable marker or a recorded path"`

### Task 4: `data_info` command

**Files:**
- Modify: `VantaManager/src-tauri/src/commands.rs`, `VantaManager/src-tauri/src/lib.rs` (add `commands::data_info,` to the `generate_handler!` list near line 160)
- Test: `commands.rs`, existing `mod tests`

**Interfaces:**
- Consumes: `paths::app_data_dir`, `paths::pointer_path`, `paths::read_pointer`, `paths::portable_dir`.
- Produces: command `data_info() -> Value` = `{ current: String, portable: bool, recorded: Option<String>, empty: bool, drives: [{ root: String, label: String, kind: "usb"|"disk"|"network", freeGb: f64 }] }`; helpers `fn data_is_portable(current: &Path, exe_dir: &Path) -> bool` and `fn data_is_empty(dir: &Path) -> bool`; `fn list_drives() -> Vec<Value>` (empty on non-Windows).

- [ ] **Step 1: Write the failing tests** — `empty` must mean "nothing saved here", and only the `[]` file counts as empty:

```rust
#[test]
fn a_missing_or_bracket_only_accounts_file_reads_as_empty() { /* no file -> true; "[]" -> true; "[{...}]" -> false */ }

#[test]
fn the_portable_flag_is_only_true_for_a_folder_named_data_next_to_the_exe() { /* (exe_dir/"data", exe_dir) -> true; (exe_dir/"data2", exe_dir) -> false; (other/"data", exe_dir) -> false */ }
```

- [ ] **Step 2: Run, expect FAIL.**
- [ ] **Step 3: Implement the two helpers and `data_info`**, then `list_drives()`: `GetLogicalDrives` for the letters, `GetDriveTypeW` for `DRIVE_REMOVABLE`→`usb` / `DRIVE_FIXED`→`disk` / `DRIVE_REMOTE`→`network`, `GetVolumeInformationW` for the label, `GetDiskFreeSpaceExW` for `freeGb` (round to 1 decimal). Skip a letter whose `\\?\X:\` path isn't reachable; skip `kind`s other than the three above.
- [ ] **Step 4: Run, expect PASS.** Then `cargo clippy --manifest-path VantaManager/src-tauri/Cargo.toml --lib` and fix warnings in the new code only.
- [ ] **Step 5: Register the command in `lib.rs` and build the app** — `cargo build --manifest-path VantaManager/src-tauri/Cargo.toml` → exit 0.
- [ ] **Step 6: Commit**

### Task 5: `data_set_dir` command

**Files:**
- Modify: `VantaManager/src-tauri/src/commands.rs`, `VantaManager/src-tauri/src/paths.rs` (add `write_pointer`/`clear_pointer`), `VantaManager/src-tauri/src/lib.rs`
- Test: `commands.rs` `mod tests`

**Interfaces:**
- Consumes: Task 3's `pointer_path`/`read_pointer`, Task 4's `data_is_empty`.
- Produces: `fn validate_target(target: &Path, current: &Path) -> Result<(), String>`, `fn needs_data_copy(current: &Path, target: &Path) -> bool`, `fn copy_data_files(current: &Path, target: &Path) -> Result<Vec<String>, String>`, `paths::write_pointer(dir: &Path) -> Result<(), String>`, `paths::clear_pointer()`; command `data_set_dir(app: AppHandle, path: Option<String>) -> Result<Value, String>` which validates, copies when needed, records the choice, and calls `app.restart()`.

- [ ] **Step 1: Write the failing tests for validation** — each case asserts the exact reason word so the modal can print it:

```rust
#[test]
fn a_drive_root_is_rejected() { /* "D:" or "D:\\" -> Err containing "root" */ }
#[test]
fn a_relative_path_is_rejected() { /* "vanta-data" -> Err containing "absolute" */ }
#[test]
fn a_folder_inside_the_active_data_folder_is_rejected() { /* current.join("sub") -> Err containing "inside" */ }
#[test]
fn a_folder_that_cannot_be_written_is_rejected_before_anything_is_recorded() { /* read-only temp dir -> Err containing "write"; pointer file still absent */ }
#[test]
fn a_missing_folder_is_created() { /* fresh subdir path -> Ok, and it exists */ }
```

- [ ] **Step 2: Run, expect FAIL.**
- [ ] **Step 3: Implement `validate_target`** — reject relative paths (`is_absolute`), reject drive roots (`parent().is_none()`), reject `target == current` and any `current` ancestor of `target`, then `create_dir_all` and prove writability with a probe file that is created and deleted.
- [ ] **Step 4: Write the failing tests for the copy rule:**

```rust
#[test]
fn accounts_are_copied_only_when_the_target_has_none() { /* current has accounts.json with one entry, target empty -> copied; target already has accounts.json -> target file unchanged */ }
```

- [ ] **Step 5: Implement `needs_data_copy`** (current has a non-`[]` `accounts.json` **and** `target` has no `accounts.json`) **and `copy_data_files`** for `DATA_FILES` — the five names from Task 2, factored into `pub(crate) const DATA_FILES: [&str; 5]` and reused by `back_up_before_wipe`.
- [ ] **Step 6: Run, expect PASS.**
- [ ] **Step 7: Implement `write_pointer`/`clear_pointer` and the command** — `write_pointer` uses `jsonfile::write_atomic` (already creates the parent) so the pointer can't land half-written; `None` clears it. Command order: resolve `current` → `validate_target` → `needs_data_copy` → `copy_data_files` → `write_pointer` → `app.restart()`; on any error return `Err(reason)` without touching the pointer.
- [ ] **Step 8: `cargo test --manifest-path VantaManager/src-tauri/Cargo.toml --lib` → PASS, then commit**

### Task 6: Startup folder picker

**Files:**
- Modify: `VantaManager/src/index.html` (new `#m-datadir` overlay after `#m-enc`, line ~947), `VantaManager/src/renderer.js` (`init`, line ~235), `VantaManager/src/tauri-bridge.js` (api object, near line 89)
- Test: none available — manual smoke list in Step 5.

**Interfaces:**
- Consumes: commands `data_info`, `data_set_dir`, `settings_save`.
- Produces: `api.dataInfo()`, `api.setDataDir(path)`; `function showDataDirModal(info)`; `function shouldAskDataDir(info, settings) -> bool`.

- [ ] **Step 1: Write the failing decision as a test-free spec step** — `shouldAskDataDir` is the only gate, so state it exactly: ask when `!info.portable && (settings.askDataDir || (!info.recorded && info.empty))`. Put it at the top of `init()` **before** the `api.encStatus()` call, and `return` on show; the rest of `init()` runs when the modal closes without a choice.
- [ ] **Step 2: Add the modal markup** in `index.html`, reusing `.overlay`/`.modal`/`.btn` classes and `data-backdrop-close="false"` like `#m-enc`: line "Accounts are saved in: `<info.current>`", one button per `info.drives` entry labelled `root` + `label` + `(USB)` for `kind === "usb"` + `freeGb`, a text input for a pasted path, **This PC (default)** → `api.setDataDir(null)`, and a checkbox `Ask which folder every start` bound to `settings.askDataDir` via `api.saveSettings`.
- [ ] **Step 3: Wire it** — each button calls `api.setDataDir(path)`; on `{ok:false}` print `error` into the modal's error line (same `_encErr` pattern as `renderer.js:175`) instead of restarting; add the one-line hint that a stick carried to other PCs needs an encryption key, because the default key is tied to one Windows user.
- [ ] **Step 4: Bridge** — add `dataInfo: () => invoke('data_info')` and `setDataDir: (path) => invoke('data_set_dir', { path })` to `window.api`.
- [ ] **Step 5: Say where the wipe copy goes** — in `renderer.js`'s `clearAppData()` (line ~217) append to the confirm text that a copy is saved next to the data folder as `multiroblox-backup-<time>`, so the button can no longer look like the only way out of a key prompt.
- [ ] **Step 6: Manual smoke, in this order** — (a) fresh default folder, no pointer → picker appears once, and picking `This PC (default)` dismisses it without a restart; (b) pick a real folder → app restarts, log shows the new path, adding an account writes `accounts.json` there; (c) unplug/remove that folder → next boot falls back to the default and the picker names the active folder; (d) `Ask which folder every start` → appears on every launch; (e) with `VantaManager.exe` in a folder that has a `data\` subfolder → no picker, data lands in `data\`; (f) an install that already has accounts and no pointer → no picker at all.
- [ ] **Step 7: Commit**

### Task 7: Build and hand off

**Files:**
- Create: `VantaManager/dist/VantaManager.exe`, copy at `C:\Users\Administrator\Downloads\VantaManager-usb.exe`

- [ ] **Step 1: `cd VantaManager && ./build.bat`** → expected final line `Done. Executable: dist\VantaManager.exe`.
- [ ] **Step 2: Copy it to Downloads** — `cp VantaManager/dist/VantaManager.exe /c/Users/Administrator/Downloads/VantaManager-usb.exe` and tell the user it is unsigned, so SmartScreen will prompt.
- [ ] **Step 3: Hand the user the pass/fail list** — the six smoke cases from Task 6 Step 6, plus: with the new exe, Settings → Clear data must leave `%APPDATA%\multiroblox-backup-<timestamp>` behind. Report which cases were run by me and which are his to confirm in-game; do not claim any of them as verified until he says so.
