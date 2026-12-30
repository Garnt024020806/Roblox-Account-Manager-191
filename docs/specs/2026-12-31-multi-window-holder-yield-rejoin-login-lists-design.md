# Vanta Manager — several windows at once, yielding the lock, bulk rejoin, login lists

Date: 2026-12-31 · Target: source tree `Roblox-Account-Manager-191/VantaManager` · Basis: fork patch, not upstream PR
Ships as: v1.2.13

## Intent

Five things, in the order they came up while he ran his own accounts.

1. **"ต้องเปิด roblox ได้หลายจอพร้อมกัน"** — the goal the app exists for, and it did not hold. A second
   client started and closed itself, and nothing said why.

2. **"แก้ cookie export ทั้ง 6 ข้อที่ค้างไว้"** — the deferred list from the previous round
   (`2026-12-30-bulk-select-cookie-export-design.md`). The first item turned out to be the worst: an export
   sitting in the data folder carried `BUILTIN\Users:(I)(RX)` and `NT AUTHORITY\Authenticated Users:(I)(M)`
   on live `.ROBLOSECURITY` values, measured with `icacls` on his own `F:\VantaData`.

3. **"multi select เพิ่มปุ่ม start rejoin game และเพิ่มกำหนด delay 20-60 วิ ก่อนจะ start จอถัดไป"** — restart a
   whole selection into its game, one window at a time, with a gap the user sets.

4. **"เปิด 2 account พร้อมกันไม่ได้"** — after goal 1 shipped, on his machine. The cause was not the app:
   `RealMultiInstance.exe` (started 00:09, `AppData\Local\Real\data\cache\helpers\…`) owned
   `ROBLOX_singletonMutex` before Vanta (00:34) ever asked, and `ROBLOX_singletonEvent` answered
   `OpenEvent` with `ERROR_ACCESS_DENIED`. His instruction: **"ให้ทำเช็คถ้า RMI เปิดอยู่ให้ชนะไปเลย อย่าไปแย่ง"**.

5. **"เพิ่ม add account แบบ username:password"**, then **"แล้วก็เพิ่มแบบ username:password:cookie"**, then
   **"เพิ่ม export เหมือน import"** — a list of logins goes in, the same shape comes back out.

## Goals

- Every client this app spawns is remembered by **pid**, so the pid watcher is armed for a client that came
  up before its card was polled, and so "which holders are in the way" is answered by ownership rather than
  by image name.
- The gap between spawns is **cancellable**: Kill or a cancelled account ends a batch instead of leaving the
  rest to appear seconds later.
- The fps cap pass takes one lock and runs on a blocking thread; as a plain command it froze the window
  while it walked every profile.
- The cookie export is written **owner-only before the first byte**, off the main thread, with a Netscape
  expiry an importer accepts, and with every skipped account named.
- **Start rejoin game** in the selection strip: same server or fresh server, 20–60 s apart, stoppable.
- When a rival multi-instance tool already holds the name, this app **stands down** instead of fighting, and
  takes the lock back by itself once that tool is gone.
- **Add account → Paste a list** accepts `username:password`, `username:password:cookie` and
  `username:cookie`; **Export → Login list** writes the same shapes back.

## Non-goals

- No anti-cheat or detection work. Reading a named kernel object and closing handles of Roblox clients is
  the app's existing, pre-existing behaviour; nothing here hides, injects into, or interferes with another
  program.
- Stop does not kill what is already running. Stopping a batch is not undoing the work in front of the user.
- Accounts still store no password. Passwords exist only in the generated-account history, encrypted, and
  some of those entries belong to a key this PC cannot open — the export does not pretend otherwise.
- Wiring `multiinstance_status` into the UI, and a toast for the holder warning. Both stay deferred.
- No JS test runner added to the repo; the frontend logic is covered by external harnesses instead.

## Approaches

**Who is "in the way" on the lock.** (a) Filter the `whoholds` list by image name, dropping
`robloxplayerbeta.exe`. (b) Drop the pids this app launched and its own pid. Chosen: **(b)** — a Roblox
window the user opened himself is `robloxplayerbeta.exe` too, and it is the most likely thing holding the
lock shut, so the name filter hid the actual culprit (`native/process.rs:543`).

**The owner-only descriptor.** (a) `D:P(A;;GA;;;CO)` — SDDL's "creator owner". (b) Read the process token's
user SID and spell it into the descriptor. Chosen: **(b)**, because (a) was tried and is wrong: the
`CREATOR OWNER` SID is substituted only when an ACE is *inherited into a child object*, so a file created
directly with it lists an owner no token contains — the create succeeds and the next open fails with
`ERROR_ACCESS_DENIED`, which would have broken the export outright. The unit test that writes through the
descriptor is what caught it (`commands.rs:461`, `commands.rs:507`).

**An async command that needs the store.** (a) `State<'_, AppState>` — rejected by the compiler: an async
command taking a reference must return `Result` (`AsyncCommandMustReturnResult`). (b) Take `AppHandle` and
resolve `app.state::<AppState>()` inside the blocking closure. Chosen: **(b)** — the reply stays a plain
`{ok, error, …}` object, matching `roblox_layout`, and the work leaves the main thread
(`commands.rs:281`).

**Where the rejoin gap lives.** (a) A new Rust command owning the whole sequence. (b) A renderer loop that
kills and launches through the existing commands, sleeping in between. Chosen: **(b)** — every other bulk
action (`Start All`, `Set performance`, multi-cookie import) is already a renderer loop over the same
commands, and the backend's own `launchStaggerSec` gate stays as a floor underneath it, so a batch cannot
start two clients in the same second whichever way it is called.

**Yielding the lock.** (a) Keep retrying the hold and keep the 120 s warning cooldown. (b) Remember the
rival as `(pid, image)` and stop asking. Chosen: **(b)** — the retry cannot win (`MutexHolder.Acquire` only
takes the name back by closing a `robloxplayerbeta.exe` handle) and the attempt closes singleton handles of
whatever clients are live, so the fight costs exactly what it cannot gain. The re-check is `tasklist` by
image name, which costs one process where `whoholds` costs a machine-wide handle-table walk, so it can run
before every launch (`native/process.rs:119`, `native/daemon.rs:47`).

**Splitting a pasted login line.** (a) Split on `:`. (b) Take the username up to the first colon, read the
cookie from the tail, and call the middle the password. Chosen: **(b)** — a `.ROBLOSECURITY` value contains
colons of its own (`_|WARNING:-DO-NOT-SHARE-THIS…`), so (a) shreds the cookie and truncates a password that
happens to contain a colon (`renderer.js:3000`).

**Producing the export list.** (a) Build the text in the renderer and hand it to a writer command.
(b) A third `format` inside the existing export command. Chosen: **(b)** — one file path keeps one timestamp
rule, one owner-only descriptor, one skip list and one `spawn_blocking`, and the modal already sends a format.

## Design

`native/launch.rs` — `track_spawned()` (`:173`) records the pid of every client that starts and drops it
again when the spawn was cancelled, so a cancelled spawn is not left tracked as if it were running. The
inter-spawn wait goes through `wait_or_cancelled()` (`:154`), which returns early when the account's cancel
flag is raised; the same helper now backs the auto-relaunch retry ladder.

`native/watch.rs` — `watch_command()` (`:58`) is the single place the pid-watcher interval is spelled, so a
restarted helper is re-armed at the same interval the normal path uses instead of the old 300 ms.

`native/process.rs` — `foreign_singleton_holders()` (`:516`) answers `pid:image.exe` for anything holding the
mutex that is neither this app nor one of `state.account_pids`. `csv_pids()` (`:103`) and
`rival_still_running()` (`:119`) are the cheap liveness question for the yield.

`native/daemon.rs` — `set_multi_instance()` (`:21`) clears the yield, because asking for the lock from
Settings is being told to try again. `rival_holder()` (`:37`) turns a holder entry into `(pid, image)` only
for an image whose job is multi-instance; `yielding_to_rival()` (`:47`) re-checks that pid and clears the
claim with an "is gone, so this app holds the lock again" log line. `ensure_singleton_held()` (`:70`) returns
before the hold while yielded, and on detection stores the claim and says once which tool has it.
`restart_mutex_holder()` (`:200`) — the kill-all re-acquire — is skipped for the same reason.

`state.rs:37` — `lock_rival: Mutex<Option<(u32, String)>>`, cleared by a data wipe so a fresh helper tries
the name again.

`src/renderer.js` — the rejoin block (`:2010`–`:2174`): `clampRejoinDelay` keeps the gap inside 20–60 s
(a cleared box or a typed `5` must not mean start-everything-now), `rjCountdown` (`:2054`) resolves through
`_rj.wake` on Stop rather than on the next tick — a window hidden to the tray gets its timers throttled —
and `stopRejoin` also calls `cancelLaunch` for the account in flight, because `roblox_launch` waits on the
launch lock, staggers, fetches CSRF and retries its ticket, so without that a window still appears after
Stop. Kill goes first deliberately: `kill_account_roblox` drops the account from the watcher, so "relaunch on
disconnect" cannot start a second client behind the batch.

`commands.rs` — `export_cookies()` (`:294`) collects `(card name, real username, cookie, password)`;
`login_line()` (`:430`) writes whichever of the two secrets exist; `history_passwords()` (`:446`) skips any
entry the current key cannot open, because sealed text looks like a password in the file and is not one.
The file is named `logins-<time>.txt` for that reason, and `create_owner_only()` (`:507`) applies the
descriptor before the write, falling back to a logged warning rather than losing the export.

`src/renderer.js` — the login list (`:2982`–`:3090`): sequential on purpose, because
`open_login_with_credentials` cancels any attempt still running, so two in flight close each other's sign-in
window; sign-in first with the pasted cookie as fallback, the same order as importing a generated account;
three failures in a row stop the run, because that is a captcha wall or the wrong list rather than bad
passwords; untried lines stay in the box so pressing again resumes.

`src/index.html` — the fourth login tab (`:1094`) and the rejoin modal (`:994`). The dialog is 500 px wide
and the tab row wraps: at Inter 13 the four labels need 423 px against 448 px of content, and the pill still
tracks because `syncSeg` reads `offsetTop` as well as `offsetLeft`.

## Verification

- `cargo test --lib`: **160 passed, 0 failed, 2 ignored**, zero warnings (v1.2.12 was 149). New coverage
  includes the spawn race, the cancelled spawn, the rescan interval, the pid-based holder list, the rival
  image match, the `(pid, image)` requirement before standing down, tasklist CSV parsing, the owner-only
  write on Windows, and the export line shapes.
- **Goal 1 verified on real Roblox for the first time**: he ran the build on his own machine with
  RealMultiInstance.exe up and reported two windows open at the same time.
- The ACL claim was measured, not assumed. Before: `icacls` on `F:\VantaData\cookies-20261230-005647.txt`
  showed `BUILTIN\Users:(I)(RX)` and `NT AUTHORITY\Authenticated Users:(I)(M)`. After: one ACE,
  `COM33\Administrator:(F)`, `IsInherited: False`.
- The rejoin loop and the login-list parser have no JS test runner in the repo, so they are exercised by
  harnesses that slice the real functions out of `renderer.js` and run them against a fake DOM and a fake
  clock: 25 checks (gap respected, Stop ends the wait on the same tick, Stop cancels the queued launch,
  cancelled ≠ failed, cookieless skip, presence fallback) and 14 checks (the pasted list, three-field lines,
  cookie colons, colon passwords, case-insensitive repeats, junk lines).
- The tab layout was measured in a real browser rather than estimated: all four labels on one row,
  `scrollWidth == clientWidth`, and `showListPanel()` verified to show the panel, the Add All button and the
  pill at the right offset.
- **Still not exercised**: the export path through the UI produced no file in two attempts on his machine
  even though all six stored accounts have a cookie, and the block is not in the Rust side, which the tests
  cover. It is open, not fixed.

## Known gaps

The stand-down line is an `emit_log` event with no persisted log, so it disappears with the Log tab — the
same gap the v1.2.12 doc recorded, still unaddressed, and now more visible because the message is the answer
to "why did my second window close". `multiinstance_status` remains a registered command nobody calls; the
yield state would be the first thing worth showing there.
