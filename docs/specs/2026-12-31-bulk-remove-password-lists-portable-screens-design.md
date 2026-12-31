# Vanta Manager — bulk id removal, passwords in the lists, portable-only release, screen capture

Date: 2026-12-31 · Target: source tree `Roblox-Account-Manager-191/VantaManager` · Basis: fork patch, not upstream PR
Ships as: v1.2.14 · the oversized-screen re-shot landed in v1.2.15 · the window size fallback is the step after it

## Intent

Four things, in the order they came up.

1. **"เพิ่ม bulk remove id"** — the selection strip had Add, Copy and Export but no delete, so removing
   twenty accounts meant twenty confirmations or a loop in the UI that rewrote the store per row.

2. **"เพิ่ม exportและimport แบบ useranme:password:cookie"** — v1.2.13 shipped the `username:password:cookie`
   shapes for pasting and exporting, but accounts themselves stored no password, so the exported list was
   only as good as the generated-account history. For accounts added from a cookie, or moved in from another
   PC, the password column came back empty.

3. **"เสร็จแล้วbuild เป็น portable สร้าง folder test ใน download (ลองใช้แบบ setup พอย้ายเครื่อง cookie id
   แตกหมด)"** plus **"ตอน release ปล่อยเป็นแบบ portable"** — the actual complaint: he installed the NSIS
   setup on a second machine, copied the data folder across, and every cookie and id was unreadable.
   **"ถ้าขาด program ในการbuild อณุญาติให้โหลดได้เลย"** covered installing the toolchain that was missing here
   (VS Build Tools, rustup-msvc, Node).

4. **"เพิ่ม features webwook screenshot แค่จอ roblox และ screenshot ทั้งจอ ส่งเข้า webhook"** — the Tracking page
   could only shoot one account's window on demand. He wants the desktop itself, and the running windows
   together, landing in a Discord channel.

## Goals

- A selection is removed with **one storage write**, and the reply names what was actually gone versus what
  was already missing.
- Passwords are **sealed on the account** with the same field cipher as cookies, so export can carry them and
  import can restore them.
- A secret this PC cannot open is **never blanked** by a save.
- Releases are the **single portable exe**; the installer target is gone from the config rather than merely
  unused.
- **Send screen**: the whole desktop as one image, each monitor as its own image, or the primary monitor only
  — plus **Send windows**, one message holding every running account's window with its outlined spots.
- The timed Tracking loop can post the screen on the same interval it already uses for accounts.

## Non-goals

- Not changing which cipher is the default. `safe2:` (DPAPI) stays, because flipping it would make every
  existing value on this machine unreadable without an explicit rekey; the migration path is the list, not a
  new default.
- Not making `paths::resolve` honor an empty `data` folder beside the exe. See Approaches.
- Not capturing a window that is minimized or hidden. A screen shot is what the monitors show, and the card
  says so instead of pretending otherwise.
- No retry queue for webhook sends, and no per-monitor filenames.
- Still no JS test runner in the repo, as in previous rounds.

## Approaches

**One write or one per row.** (a) Loop `removeAccount` / `addAccount` from the UI. (b) `accounts_add_many`
and `accounts_remove_many` taking the whole batch. Chosen: **(b)**. (a) rewrote `accounts.json` once per row,
and a failure in the middle left the cards and the file disagreeing about which accounts exist — the
Clear-all path had exactly that bug, where a mid-loop error stopped the loop with half the store emptied and
the UI still showing the rest. The batch commands return `{removed, missing}` so the bulk bar reports a
number it can back up.

**Where a password lives.** (a) Keep accounts password-free and read the password out of the generated-account
history at export time, which is what v1.2.13 did and what its doc recorded as a non-goal. (b) Seal the
password on the account record. Chosen: **(b)**, because (a) is empty for exactly the accounts the list is
for — ones pasted in or moved from another PC. Export keeps trying history as a fallback. Both secret fields
now run through one `SECRET_FIELDS` table (`storage.rs:61`) instead of a cookie-only code path, so sealing,
memoising and the unreadable-value guard apply to passwords for free.

**The passthrough hole.** Untagged values pass through the cipher untouched, which is what lets a whole record
be re-added with its tags intact. That is correct for a cookie and wrong for a password: a password that
happens to start with a sealed prefix would be stored in the clear and read back as empty. Only the cookie
field is trusted as "already sealed"; a password is sealed regardless. `a_password_that_looks_like_sealed_text_is_still_sealed`
checks the disk bytes (`gs:a:gs:not-really-sealed`), not just the round trip.

**Portable: fix the resolver or document the move.** (a) Make an empty `data` folder beside the exe win, so a
fresh portable copy starts clean. (b) Leave the order alone. Chosen: **(b)**. An empty marker folder losing to
the pointer in `%LOCALAPPDATA%\com.multiroblox.client\location.txt` is deliberate and tested — honoring it
would silently override a folder the user picked on purpose. What ships instead is the escape hatch:
Export → Login list out, Add account → Paste a list → **Add without signing in** in (one write, lines stored
exactly as pasted), or passphrase mode, which travels because the key is not machine-bound.

**Who takes the screen shot.** (a) Rust with the `windows` crate and a hand-rolled encoder. (b) The C# helper.
Chosen: **(b)** — GDI+ is already in the helper, `PrintWindow` and the DWM frame math already live there, and
this adds no dependency and no build surface. The in-box `csc.exe` references only `System.Drawing.dll`, so
monitor geometry is `EnumDisplayMonitors` + `GetMonitorInfo` + `GetSystemMetrics(76..79)` P/Invokes rather
than WinForms `Screen`, which would need another assembly and is not per-monitor aware anyway. Physical pixels
are correct here because the helper already declares per-monitor-v2 awareness at startup.

**JPEG or PNG for the desktop.** Measured on this machine: a 640x360 region came back as 33 KB JPEG against
158 KB PNG. A 4K desktop as PNG is comfortably past what Discord accepts, and Discord rejects an oversized
attachment rather than shrinking it, so a too-big send is a silent dead message from the user's side. Whole
screens open at q85 and step down a ladder (85/70/55/40/25, clamped 5–95 by the helper) until the image fits
the message budget — see Known gaps.

**Window shots: PNG first, JPEG only under pressure.** The same ladder now serves both paths (one
`QUALITY_LADDER` constant), but a window starts as PNG because `PrintWindow` output is outlined ESP text over
flat UI, which is exactly where PNG beats JPEG; converting it unconditionally would smear the thing the
pictures are for. So the window is grabbed as PNG, and only if that is over `budget_per_image` does the JPEG
ladder run. Measured on a real notepad window: 12,402 bytes of PNG against 45,015 at q85 — JPEG is 3.6x
*bigger* there, because a blank client area is the best case PNG has — while the 1920x1080 grab in Known gaps
has JPEG 6.6x smaller. PNG-first gets the right answer in both cases and costs one extra grab only when the
window was genuinely too big.

**"sent" counts windows, not attachments.** One account with three outlined spots produces three images and
is still one window in the toast, which is the unit the user was thinking in when he pressed the button.

## Design

`src-tauri/resources/RobloxNative.cs` — `DesktopCapture` (`:2749`) behind three new commands (`:319-321`):
`monitors` returns `x,y,w,h,primary` rows sorted by x then y, `screenbounds` the virtual desktop, `screencap`
a base64 image of a rectangle. The rectangle is clamped against the virtual screen before capture, so a
monitor unplugged between reading the geometry and taking the shot costs a black edge instead of failing the
send; a zero-area rectangle and anything past 16384 px answer with a short error. Encoding moved into one
`ImageEncoder` (base64 + PNG/JPEG + the 5–95 quality clamp) shared by `DesktopCapture`, `WindowCapture` and
`HandlePreview`, and `capture` grew the same `|jpg|<quality>` tail `screencap` has — on the fractional form
only, since `capture` carries the pid at field 2 the tail sits at 7.

`src-tauri/src/tracking.rs` — `Rect`/`Monitor`/`ScreenScope`/`Shot`, `screen_rects` picking the areas per
scope, `desktop_geometry` shared by the info and send paths, `send_screen` and `send_windows`. When the helper
answers nothing about the desktop, the union of the monitors is used. `parse_monitors` drops a malformed row
rather than failing the whole reply. `capture_window_shot` is the window half of the same idea: `capture_account_png`
still answers in PNG (the preview needs it), and `planned_images` counts attachments rather than accounts so
five outlined spots share the message like five images do. `capture_command` always sends fractions — proved
against a live window that `capture|pid|0|0|1|1` returns byte-for-byte what `capture|pid` does, so the preview
path could not regress.

`src-tauri/src/commands.rs` — `accounts_add_many` (`:214`), `accounts_remove_many` (`:261`),
`tracking_screen_info`, `tracking_send_screen` (`:1196`), `tracking_send_windows`. A failed screen send emits
a `warn` log line so it is not invisible. Registered in `lib.rs:167-171` and `:226-231`.

`src/renderer.js` — `askBulkRemove`/`bulkRemoveNow` (`:3494`, `:3509`), `_fillMissingId` (`:2368`),
`listAddsAsSaved`/`loadListFile` (`:3047`, `:3064`), `peekPassword` (`:3236`), and the screen block
(`:5631-5730`). Display sizes are asked from the helper **once per run**: the answer is about the machine, and
re-asking it on every visit to the Tracking page would wake the native helper to paint one line of text.

`src/index.html` — the bulk Remove button (`:124`), the **Add without signing in** option (`:1178`), the
Edit-modal password field (`:1255`), and the Screen card (`:428-458`).

## Verification

- `cargo test`: **167 passed, 0 failed, 2 ignored** at the `v1.2.14` tag, **172** after the two size-fallback
  rounds. New tests cover the password sealing round trip, the sealed-looking password, monitor row parsing
  with bad rows dropped, the three scopes picking the right areas, the monitor union standing in for the
  desktop, scope names matching the UI values, the heading naming the scope and display count, the shared
  message budget, the ladder's shape, and — for the window path — the exact `capture` command string in all
  four shapes and `planned_images` counting attachments instead of accounts.
- The helper was driven over its real pipe protocol instead of assumed: `monitors` replied
  `0,0,1920,1080,1`, `screencap` of a 640x360 area returned base64 beginning `/9j/4AAQSkZJRg` at 33,299
  characters, and a rectangle outside the desktop replied `ERR` with the short message.
- For the window fallback, over the same pipe against a live notepad window: `capture|pid` and
  `capture|pid|0|0|1|1` both answered PNG with the identical 16,536-character payload (the equivalence the
  command builder leans on), `|jpg|85` answered 60,020 characters, `|jpg|25` 38,544, and
  `capture|pid|0.1|0.1|0.5|0.5|jpg|60` 6,816 — so the tail parses at both index 7 and with a crop in front of
  it. `screencap` in the same session: PNG 73,916 against 34,788 at q85 and 13,780 at q25.
- `node --check` clean on every frontend file.
- The released binary was checked to embed the verified helper: the exact 53,248 bytes of
  `resources/RobloxNative.exe` appear at offset 7,460,385 inside `VantaManager.exe`, and the copy in
  `Downloads\test` is md5-identical to the build output.
- No leftover helper or app processes after the tests, which matters because a stray helper answers
  `E|DUPLICATE|another helper is already running` to the app.
- He tested the build on his own machine and asked for the release; which flows he clicked is not recorded
  here, so the UI paths carry his report rather than a measurement from this session.

## Known gaps

- The screen size line is cached per run, so plugging in a monitor while the app is open leaves it stale
  until the app restarts. The send itself always reads live geometry, so the image is right even when the
  caption is not.
- An oversized desktop shot is **re-shot at lower quality** instead of failing. Landed after the `v1.2.14` tag
  on the same round: `capture_screen` walks a quality ladder 85 → 70 → 55 → 40 → 25 and keeps the first image
  under `budget_per_image(n)`, which splits an 8 MiB message budget across however many screens the send
  carries. 8 MiB rather than Discord's 10 MB so the multipart framing and the text line have room, since
  Discord refuses an oversized webhook instead of shrinking it. Each rung is a fresh grab, so the frame can
  move slightly between attempts — the trade is a picture that arrives over a pixel-perfect one that does not.
  Measured on a real 1920x1080 grab through the same GDI+ path: PNG 2,076,808 bytes against JPEG 312,814 at
  q85 falling to 114,471 at q25, so the ladder buys about 2.7x. That is the remaining limit: a desktop that
  comes in past ~22 MB at q85 still will not fit at q25, and the answer then is downscaling, which the helper
  cannot do. Until it can, the send fails with the sizes named instead of posting a doomed file.
- Window shots now carry the same fallback, added after the `v1.2.14` tag in a separate step: PNG first, then
  the shared ladder only if that PNG is over `budget_per_image(planned_images(..))`, so a normal send still
  ships the crisp PNG and costs nothing extra. A window that will not fit at q25 names both sizes in a `warn`
  log line; in **Send windows** that account is left out and the rest of the message goes, while the
  single-account path fails the send and says so. Downscaling is still the missing trick for a window that
  needs more than the ~2.7x the encoder gives, and each rung is a fresh `PrintWindow` grab, so an animated
  frame can differ between attempts exactly as on the desktop path.
- `safe2:` is still the default, so a portable exe alone does not carry accounts between machines. The list
  and passphrase mode are the supported ways to move; nothing warns at import time that imported cookies were
  sealed elsewhere and will only work once re-used.
- The failure `emit_log` line lives only in the Log tab, the same unpersisted-log gap noted in v1.2.12 and
  v1.2.13.
- Timed screen sends follow the Tracking interval with their own on/off switch, so turning off timed account
  capture while leaving the screen switch on keeps the loop alive — correct, but not obvious from the card.
