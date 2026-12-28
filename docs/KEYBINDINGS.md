<!-- GENERATED FILE - do not edit by hand.
     Source: pancetta-tui/src/keymap.rs (KEYBINDINGS).
     Regenerate: PANCETTA_REGEN_DOCS=1 cargo test -p pancetta-tui keybindings_doc_is_current -->

# Pancetta TUI keybindings

Press `?` inside the TUI for the same list as an overlay.

## Navigation

| Key | Action |
|---|---|
| `Tab / Shift+Tab` | Switch panel |
| `Up / Down` | Scroll list |
| `Home / End (or < / >)` | Jump to newest (realtime) / oldest |
| `PgUp / PgDn` | Page scroll |
| `1/2/3/4/5` | Jump: Band/QSO/Callers/DX/Placement |

## Calling & QSOs

| Key | Action |
|---|---|
| `Shift+L` | QRZ: look up the focused callsign (cached for the session) |
| `Shift+W` | Watchlist: toggle focused/typed callsign (persists; removed when worked) |
| `Shift+E` | Never call: add focused/typed callsign or prefix* (persists; marks listed rows) |
| `Space` | Call selected station (a DX Hunter cluster/cqdx spot QSYs the rig to its dial first; waits for PTT-off) |
| `/` | Compose free-text TX (Enter sends, Esc cancels) |
| `Enter` | Callers: reply at shown step; TX Placement: park at selected slice; DX Hunter: details (Why) |
| `c / s` | Start / stop CQ |
| `Shift+J` | CQ modifier for the CQ key: type DX, POTA or 123; blank clears |
| `k` | Abort selected QSO now, no confirm (any panel) |
| `r` | Re-send last TX (QSO Status panel only) |
| `Shift+H` | Engage Hound on selected DX Hunter station |

## TX control

| Key | Action |
|---|---|
| `Left / Right` | TX offset −/+ 50 Hz (Callers: cycle reply step) |
| `[ / ]` | TX offset −/+ 50 Hz |
| `= / -` | Band up / down |
| `t` | Find clear TX offset (auto-pick + pin) |
| `f` | TX freq mode: HOLD (pin offset) / AUTO (pancetta picks) |
| `o` | Set TX audio offset Hz (blank=Auto) — implies Hold |
| `u` | Nudge TX offset now: active QSO or CQ (Auto mode only) |
| `Shift+F` | Set dial / split freq (RX MHz + optional TX MHz) |
| `Shift+T` | Tune (12 s tone; blocked while TX DISABLED) |
| `Shift+C` | Calibrate TX audio drive for this band (steps until ALC onset) |
| `F7 / F8` | TX audio drive down / up by 1 dB (Manual) |
| `F9` | Toggle Auto / Manual TX drive for this band |
| `h` | Halt current TX |
| `p` | Toggle PTT (keying blocked while TX DISABLED) |
| `g` | Cycle TX policy: Full → Respond-only → Disabled |

## Modes & views

| Key | Action |
|---|---|
| `v / V` | Cycle activity view: Operate/Hunt/Run/Monitor |
| `z` | Zoom focused panel (again/Esc to restore) |
| `n / Shift+N` | Band Activity filter: n cycles needed / not worked / CQ only / all; Shift+N filters by call, grid or entity text; Esc clears |
| `n (DX Hunter)` | DX Hunter: show or hide network-only rows (cqdx.io and DX cluster spots) |
| `a` | Toggle autonomous mode |
| `Shift+P` | Pause / resume autonomous |
| `Shift+M` | Cycle operating mode (FT8 → FT4; waits for coordinator confirm) |
| `e` | Cycle decode-effort preset: Eco → Standard → Deep → Max → Auto |
| `{ / }` | Waterfall gain −/+ 1 dB (waterfall focused) |
| `b / B` | Waterfall palette next / previous (waterfall focused) |
| `Shift+X` | Toggle Fox (DXpedition) mode |

## Audio & devices

| Key | Action |
|---|---|
| `G` | save gain preset for this band |
| `m` | Toggle audio monitoring |
| `d` | Device picker |
| `i` | Rig config picker (model/port/baud/PTT) |

## Diagnostics & help

| Key | Action |
|---|---|
| `?` | Toggle this help |
| `Shift+D` | Toggle Diagnostics overlay (retained event history) |
| `Shift+S` | Toggle station-health panel (is the station healthy?) |
| `!` | Acknowledge yellow readiness warnings (red blockers stay until resolved) |
| `Shift+R` | Toggle Recent-QSOs panel (retained terminal-QSO outcome history) |
| `Shift+Y` | Who hears you: PSKReporter reports of your signal (opt-in) |
| `w` | Why this station? Reason and score breakdown for the focused station |
| `x` | Clear decoded messages (press twice within 3s) |

## Session & safety

| Key | Action |
|---|---|
| `q` | Quit (with confirm) |
| `Shift+Q` | EMERGENCY STOP (halt TX, autonomous off) |
| `Esc` | Dismiss overlay / cancel modal / clear stop banner |
