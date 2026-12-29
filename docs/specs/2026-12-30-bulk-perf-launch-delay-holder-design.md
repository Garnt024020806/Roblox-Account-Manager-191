# Vanta Manager — bulk performance, launch delay, and naming the singleton holder

Date: 2026-12-30 · Target: source tree `Roblox-Account-Manager-191/VantaManager` · Basis: fork patch, not upstream PR
Ships as: v1.2.12

## Intent

Three things came out of one evening of him running 5+ accounts at once.

1. **Bulk settings.** After the grid multi-select landed (see
   `2026-12-30-bulk-select-cookie-export-design.md`) the selection strip could only stamp a game target.
   Everything else a card owns — FPS cap, graphics quality, window at start, advanced graphics, RAM limit —
   was still one Edit dialog at a time, which is exactly the work he asked to stop doing:
   "เพิ่ม features ตอนที่เลือก multi account เพิ่มตั้งค่าเข้าไปด้วย".

2. **A delay between launches.** "ตอรเปิด roblox พร้อมกันแบบ 15 วิก่อนเปิดตัวถัดไป" — when a batch starts, the
   clients should not all begin loading in the same second.

3. **The launch warning was useless.** His report was "เปิดหลายจอแล้ว roblox แล้ว crash". It was not a crash:
   the clients closed themselves, and Vanta's only message was *"close any open Roblox windows and try
   again"* while the thing actually holding Roblox's single-instance lock was a different program
   (`RealMultiInstance.exe`, the multi-instance helper of his script executor) that no Roblox window belongs
   to. The message named the wrong suspect, so the warning has to name the real one.

## Goals

- Selection strip gains **Set performance**: one modal, every control opens on *Leave as is*, and only the
  fields the user actually touched are sent. Unselected accounts are never written.
- `ramLimitMb` goes through its own command rather than the account patch, so an instance that is already
  running takes the new cap immediately instead of on its next launch.
- New setting `launchStaggerSec` (Settings → Multi-instance, Off/3/5/10/15/30, default **15**) replaces the
  hardcoded 800 ms gap between spawns.
- The helper learns `whoholds`: a machine-wide handle-table scan returning `pid:image.exe` for every process
    holding an open handle to `ROBLOX_singletonMutex` or `ROBLOX_singletonEvent`. It closes nothing.
- When a launch cannot take the lock, the warning names the processes that hold it — excluding Roblox
  clients this app started and this app itself, which are what the lock is being taken *for*.

## Non-goals

- No anti-cheat or detection work. Naming a process that holds a named kernel object is diagnostics; nothing
  here hides, injects into, or interferes with another program. `whoholds` only *reports*; the pre-existing
  `closehandles` behaviour is unchanged.
- Bulk alias, tag and description. Those identify one account; copying them across a selection is not a
  thing anyone wants.
- Different targets per account in one bulk pass, importing cookies from a browser, refreshing expired
  cookies, bulk delete. Still deferred from the previous round.
- Making the gap configurable per group. One global number is what was asked for.

## Approaches

**Bulk settings.** (a) Frontend only, reusing `accounts_update`, which merges whatever keys it is given
(`src-tauri/src/commands.rs:236`). (b) A new `accounts_update_many` Rust command. Chosen: **(a)** — the merge
already exists, is already the path the single-account editor uses, and keeps the promise of no new
dependency and no new command surface. (b) would add a round trip the frontend can do with the concurrency
limiter it already has.

**Launch delay.** (a) Space them in the frontend, sleeping between `launchRoblox` calls. (b) Keep the
existing serialization point in the backend and make its wait configurable. Chosen: **(b)** — single-account
launches, group launches and `autoRelaunch` retries all funnel through the same `launch_lock` +
`last_launch_ts` pair, so one number spaces all three. (a) would only fix the batch button and would leave
relaunch storms untouched.

**Finding the holder.** (a) Enumerate processes by name and guess. (b) Scan the kernel handle table
(`NtQuerySystemInformation(SystemExtendedHandleInformation)` + `DuplicateHandle` + `NtQueryObject`) and read
the actual object names. Chosen: **(b)** — it is the only way to answer "who holds this name", and the scan
already existed for `closehandles`; this reuses its walk loop and adds a visitor that reports instead of
closing, so both commands share one code path and one type cache.

## Design

`RobloxNative.cs` — `HandleCloser.Walk(targets, includeMutex, onMatch)` now carries the loop that used to be
inside `Scan`, with the match decision handed to a delegate: `Scan` closes handles, `FindHolders` collects
`pid:image.exe` and skips any pid that could not be opened. `RobloxProcesses.FindAll` enumerates every
process (not only Roblox ones) because the holder is by definition not Roblox. Unnamed entries are dropped,
so a holder is only ever reported under a name that was actually read.

`native/process.rs` — `foreign_singleton_holders()` calls `whoholds` and filters out
`roblox.exe`, `robloxplayerbeta.exe`, `robloxnative.exe`, `vantamanager.exe`.

`native/daemon.rs` — `ensure_singleton_held` asks `whoholds` only when the hold failed, and at most once per
120 s (`state.holder_warn_ms`), because the scan walks every handle on the machine and a 16-account burst
would otherwise pay for it 16 times.

`native/launch.rs` — `launch_stagger_ms()` reads `launchStaggerSec`, clamped to 0–300 s, falling back to 15.
The wait happens inside `launch_lock`, after the singleton hold and before the CSRF fetch, and says so in the
log when it is 2 s or longer — a 15 s silence otherwise looks exactly like a hung launch.

`src/renderer.js` — `askBulkPerf` / `bulkPerfPatch` / `applyBulkPerf`. `"keep"` is the leave-as-is sentinel
rather than `""`, because for these fields an empty value *is* a real setting (use the Mixer, use the global
limit). Applied 4 at a time through the existing `_runWithConcurrency`, and the local account objects are
updated from the response so a later `render()` does not repaint stale values.

## Verification

- `cargo test --lib`: 149 passed, 0 failed, 2 ignored (v1.2.10 was 148; the extra one is
  `holder_list_keeps_only_what_is_in_the_way`).
- `cargo build --release`: clean, 0 warnings, `mr_tauri v1.2.12`.
- `whoholds` against the live machine while the contention was still happening returned
  `35692:realmultiinstance.exe` and `E|READY|0`; after that process was stopped it returned `E|READY|1` with
  an empty holder list. Same binary, same command, both directions of the bug reproduced.
- Bulk write confirmed on real data afterwards: 4 of the 6 saved accounts carry
  `launchWindow=minimized, launchFps=60, launchGfx=1` and the other 2 carry nothing at all.
- **Not** exercised: clicking the new modal. Nothing on this box can drive the WebView, so the interaction
  itself is verified only by compilation and by the values that reached disk.

## Known gap found while diagnosing

`emit_log` sends only a `log:entry` event to the WebView and Vanta persists no log file, so the holder
warning is gone as soon as the Log tab is closed, and the 120 s cooldown means a 16-launch burst produces a
single line. Surfacing it as a toast at the moment a launch fails is the obvious follow-up and is not in
this release.
