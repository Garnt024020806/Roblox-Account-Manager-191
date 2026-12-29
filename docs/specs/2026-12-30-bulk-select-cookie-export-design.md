# Vanta Manager — grid multi-select, bulk game target, cookie export

Date: 2026-12-30 · Target: source tree `Roblox-Account-Manager-191/VantaManager` · Basis: fork patch, not upstream PR

## Intent

GarN runs 20+ accounts on one PC. Today every repeated change is one card at a time: setting the same
game on a batch means opening Edit on each account, and getting the saved cookies out for another PC or
another profile means right-click → Copy cookie, once per account, pasted somewhere by hand.

He wants three things on the accounts grid:

- select several accounts at once,
- stamp one game target onto everything selected **without launching**,
- pull the selected accounts' cookies out as a file he can move.

The second one is the half that does not exist at all. A group already writes its link into every
member's `gameTarget` as a side effect of Start All (`src/renderer.js:3139`), so the target mechanism is
there — what is missing is applying it while leaving the clients closed.

## Goals

- Checkboxes on the account cards, with shift-click ranges and select-all over the accounts currently
  in view.
- A bulk bar that appears only while something is selected, showing the count.
- Bulk set game target: one field, writes `gameTarget` to every selected account, no launch, no new
  backend code.
- Bulk cookie export: one plaintext file written into the data folder, with the full path shown on
  screen afterwards.
- Skipped accounts are counted and named, never exported as an empty line.

## Non-goals

- Assigning *different* targets to the selection (round-robin over a pasted list of place ids).
- Reading cookies out of an installed browser's cookie database.
- Re-authenticating or rotating an expired cookie.
- Bulk delete, bulk tag, bulk performance settings — the bar's shape should make these easy to add later,
  but none of them are in scope here.
- A native Save As dialog.

## Anti-goals

- An export that fires on one stray click. It writes plaintext credentials; it needs a deliberate step.
- A cookie file landing somewhere the user was not told, in a form they cannot find again.
- A selection that silently includes accounts hidden by the current filter or search, so "Apply" edits
  cards the user cannot see.

## Constraints

- **No new dependency and no capability change.** `docs/specs/2026-12-26-vanta-data-dir-design.md` already
  ruled out `tauri-plugin-dialog` for the folder picker, and every install would carry that plugin from
  then on. The export writes to a path the app already owns instead.
- The UI is plain files served from `../src` (`tauri.conf.json` → `frontendDist: "../src"`, no
  `beforeBuildCommand`), so there is no bundler and no npm step. New markup goes in `src/index.html`,
  new logic in `src/renderer.js`, new styles in `src/styles.css`.
- The only per-account launch field is `gameTarget` (`AccountInfo`, `src-tauri/src/storage.rs:70`). There
  is no structured place id, so a bulk target write must accept exactly what `#in-target` accepts: a bare
  id, a game URL, `placeId:jobId`, or a private server link (`native/launch.rs:293`).
- `render()` rebuilds `#grid` from `visibleAccounts()` and uses the card markup string as a change
  fingerprint (`src/renderer.js:1760`), so selection state must live outside the DOM and the card
  markup must carry it, or every Start/Stop tick wipes the checkboxes.
- In the default encryption mode the stored cookies are DPAPI-wrapped and bound to this Windows user
  (`encryption.rs:262`). The export file is readable by anything running as that user — that is the
  point of it, and the confirm step has to say so plainly rather than imply the file is protected.
- Ctrl+A is not bound today and the grid shares the page with text inputs. A global binding would eat
  select-all inside the cookie box and the log find bar.

## Approaches considered

1. **Clipboard only** — put the selected cookies on the clipboard as `username|cookie` lines. No Rust
   change, nothing written to disk, and it honours "nothing leaves this PC" best. Rejected: it cannot
   serve the move-to-another-PC case he asked for, and a clipboard is one copy away from being gone.
2. **Grid selection + export into the data folder (chosen)** — a selection set in the renderer, a bulk
   bar, and one new command `accounts_export_cookies(ids, format)` that reads the already-decrypted
   cookies from `AccountStore`, writes one file next to `accounts.json`, and returns the path. No new
   dependency, no capability edit, and the file lands in a folder the app already shows in About
   (`renderer.js:572`).
3. **Selection as a saved bundle** — extend packages so a selection becomes a named, reusable group and
   export is a package operation. More powerful, but it merges two different ideas (an ephemeral
   selection and a persistent launch preset), forces a `packages.json` format change, and makes the
   common case — "these five, right now" — require saving something. Rejected for this round.

## Design

### 1. Selection (`src/renderer.js`)

- `const _sel = new Set()` holding account ids. It survives `render()` because it is module state, not
  DOM state.
- `toggleSel(id, shift)` — plain click toggles one; shift-click selects the range between the last
  toggled id and this one **in the current `visibleAccounts()` order**, not in raw array order.
- `selectVisible()` / `clearSel()` — the former adds every id in view, the latter empties the set.
- `cardMarkup()` gains a checkbox in the action row, and `render()` calls `paintSel()` after it has built
  the cards. Selection is kept **out** of the fingerprint string on purpose: folding it in would make every
  selected card look changed on the next render and get replaced, which steals focus from a half-typed
  username box. `paintSel()` patches the class and the checkbox on the nodes that are already there.
  The card gets no other behaviour change; the existing Start/Edit/Delete buttons, the drag handle and
  the context menu keep working as they do now.
- Esc clears the selection when the event target is not an `input`, `textarea` or `select`.
- The bar counts selected ∩ visible. When selected ids are hidden by the filter, the bar says how many,
  and bulk actions touch only what is counted.

### 2. Bulk bar (`src/index.html`, `src/styles.css`)

A strip directly above `#grid`, `display:none` while the count is zero:

```
[✓ 12 selected]  [2 more hidden by your search or filter]  game id or link [__________]  [Set game]  [Export cookies]  [Select all]  [✕]
```

Built from the classes already in the stylesheet (`btn`, `btn-ghost`, `btn-out`) so the four themes
keep working without new colour tokens. Bulk **Start** is deliberately not here: launching a batch is a
group's job, and `launchPackage` already does it with per-account server planning.

### 2b. Where the checkbox lives

In `.card-row`, ahead of the Start button, not in a card corner. A running card spends its top-left
corner on the Running pill (`.card.is-live .card-av::after`), and the drag handle owns the top-right,
so every overlay position collides with something already there. `initDrag` excludes
`button, input` from starting a drag; it also had to exclude `label.card-sel`, because most of the box
is the label's padding and a click near its edge would otherwise have begun a drag instead.

### 3. Bulk set target

`bulkSetTarget()` reads one free-text value, runs it through the same `normalizeCookie`-style trim the
Edit modal uses, then writes it per account with `api.updateAccount(id, { gameTarget })` through
`_runWithConcurrency` (the pattern `addManyCookies` already uses), clears `_gameNameCache[id]` for each,
`render()`s, and toasts how many were set. No `roblox_launch` call, so nothing opens.

### 4. Cookie export

- New `#[tauri::command] accounts_export_cookies(app, ids, format) -> Result<Value, String>` in
  `commands.rs`, registered in `lib.rs`, bridged as `api.exportCookies(ids, format)` in `tauri-bridge.js`.
- It reads from `AccountStore`, not from the renderer, so the cookie text comes from the sealed store and
  the count cannot be inflated by stale frontend state. Accounts whose stored cookie is empty or carries
  `_cookieInvalid` are skipped and reported, not written.
- File name `cookies-YYYYMMDD-HHMMSS.txt` inside `paths::app_data_dir()`, never overwritten — repeated
  exports are separate files the user can delete on their own schedule.
- Two formats, chosen in the confirm step:
  - `cookies` (default): the cookie alone, one per line, nothing else in the file — so it pastes straight
    back into this app's own Add account box (`pastedCookies()` splits on newlines and `normalizeCookie()`
    strips the `.ROBLOSECURITY=` prefix). A `username|cookie` line was the first thought and is wrong:
    the prefix would travel into the cookie and every re-added account would fail validation.
  - `netscape`: a `# Netscape HTTP Cookie File` header plus one session row per account for `.roblox.com`
    / `.ROBLOSECURITY`, for tools that import that shape.
- The usernames are not lost: the reply carries the exported names and the result panel lists them, so a
  cookie-per-line file still has a record of which accounts went into it.
- Returns `{ ok, path, exported, skipped: [{ username, reason }] }`. The UI shows the path in a
  dismissable panel with a "Copy cookie" escape hatch and a line saying the file is plain text and
  deleting it is the user's job.
- The confirm step runs before the write: count, format, and the exact path, with one sentence on what
  the file gives anyone who reads it.

### 5. Edges

- Export with nothing selected: unreachable, the bar is hidden.
- All selected accounts skipped: no file is written, and the panel says so.
- Data folder on a USB stick that got unplugged mid-session: the write fails and the error surfaces in
  the panel rather than as a silent no-op.
- Export while accounts are running: allowed — the cookie on disk is what was saved, not what the live
  client holds.

## What is left to the builder

- Where the checkbox sits in the card's grid area and its exact class names, so it matches the compact
  and full card views already in `styles.css`.
- Whether the two formats live in the existing dropdown component (`cdd-option`) or as radio rows in the
  confirm panel.
- Toast versus panel wording, following the tone of the existing messages.
