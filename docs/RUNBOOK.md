# Pancetta Operations Runbook

Operational procedures for running pancetta in its various modes.
Audience: the station operator (probably you, with a license and a
working rig). Assumes the build is current on `main`, installed from the
release build as
[Starting a long-running station from the release build](#starting-a-long-running-station-from-the-release-build)
describes, and config lives at `~/.pancetta/pancetta.toml`.

If you're new here, read [`README.md`](../README.md) first for setup;
this document is for *running*, not installing.

---

## Modes of operation

Pancetta has four operating modes, distinguished by config:

| Mode | `[rig.interface].enabled` | `[autonomous].enabled` | Behavior |
|---|---|---|---|
| **Decode-only** *(safe)* | `false` | (irrelevant) | RX + TUI; no PTT, no transmit audio: TX is muted while rig control is off (`RigControlOff`, PAN-617), so even a VOX-keyed interface stays silent. Dev opt-ins `PANCETTA_MOCK_RIG=1` / `--test-tx` still transmit on the mock rig. Safe to run anywhere. |
| **Manual TX** | `true` | `false` | Decode + Space-bar to call selected stations. Operator drives every TX. |
| **Auto-CQ** | `true` | `false` | Manual + `c` starts a repeating CQ. Still operator-initiated. |
| **Autonomous** *(Phase 5)* | `true` | `true` | Decode + autonomous decision engine drives CQ, response, full QSO progression. |

`[autonomous].enabled` sets the **startup** state. At runtime, the TUI
toggles autonomous mode live with `a` and pauses/resumes it with
`Shift+P` (no restart needed); `Shift+Q` is the emergency stop (halts
TX and forces autonomous off). Headless runs have no runtime toggle —
for a supervised headless station, config is the only switch.

Emergency and SWR halts are held in memory. Restarting the pancetta process,
including an automatic restart by systemd or launchd, clears them. A headless process starts
autonomous operation again when `[autonomous].enabled = true`. Before restarting,
correct the fault and set that option to false if autonomous operation must remain off.
In the TUI, fix the antenna, press `g` to re-enable TX, and press `a` to resume
autonomous operation.

---

## Starting a long-running station from the release build

Run every station you leave on the air from the `release` profile. A plain
`cargo build` uses the default `dev` profile, which compiles `pancetta-ft8`
without overflow checks or debug assertions (PAN-648). On the 13 fixture
recordings, its decoder used no more than 5 % more CPU than the release build
and decoded the same signals. The workspace `dev` profile otherwise sets
optimization level 1 and keeps both checks on. A development build says so.
Its startup log has a `WARN` line that starts
`Development build: decode yield is reduced`, the TUI readiness strip
shows `DEV BUILD: DECODE YIELD REDUCED`, and `pancetta info` prints
`Build profile: development`.

The `test` profile keeps both decoder checks on, including with
`cargo build --profile test`.

Build and install from the repository root:

```bash
cargo install --path pancetta --locked
pancetta info
```

`cargo install` builds with the release profile and copies the binary to
`~/.cargo/bin/pancetta`, which is the path in the systemd unit's
`ExecStart`. `pancetta info` must print `Build profile: release`.
`command -v pancetta` shows which binary your shell starts. Start the
station in the TUI with `pancetta`, or under a supervisor as the next
section describes. Windows release zips already contain release builds;
upgrade them as the zip's `windows/README.md` says.

### Updating a running station to a new release build

1. Build the new revision while the station keeps running. The station
   runs `~/.cargo/bin/pancetta`, which this step does not touch. The
   build uses every core, so give it low priority to leave the decoder
   its CPU:
   ```bash
   git pull --ff-only
   nice -n 19 cargo build --release -p pancetta --locked
   ```
2. Between QSOs, with nothing keyed, stop the station. Press `q` in the
   TUI, or run `systemctl --user stop pancetta.service` (Linux service)
   or `launchctl unload "$HOME/Library/LaunchAgents/net.hagale.pancetta.plist"`
   (macOS agent).
3. Install the binary from step 1. Cargo reuses that build, so this step
   only copies the file:
   ```bash
   cargo install --path pancetta --locked
   ```
4. Start the station again (`pancetta`, `systemctl --user start pancetta.service`,
   or `launchctl load -w` on the plist). Run `pancetta info`. `Commit:`
   must name the new revision and `Build profile:` must read `release`.

---

## Unattended operation & process supervision

For an always-on station you must run pancetta **headless under an OS
supervisor that restarts it automatically.** This is non-optional for
unattended operation: a panic anywhere in the pipeline — or a native abort
from the vendored `ft8_lib` C decoder, which no in-process Rust handler can
catch — would otherwise take the station off-air until a human relaunches it.

Pancetta defends against in-process Rust panics in two ways (each decode window
is wrapped in `catch_unwind`, so one bad window is logged and skipped rather
than fatal; the release build uses `panic = "unwind"` so this works), but the
OS supervisor is the backstop that recovers from everything else.

Ship-provided units and service scripts:

- **Linux / MiniPC:** `packaging/systemd/pancetta.service` — `Restart=always`,
  `RestartSec=2`, crash-loop rate limit. Install as a `--user` service and
  `loginctl enable-linger`. Watch with `journalctl --user -u pancetta -f`.
  For structured logs, add `--log-format json` to `ExecStart`: each journal
  line and each `~/.pancetta/logs/pancetta.log.*` line is then one JSON object
  (`timestamp`, `level`, `target`, `threadId`, `fields`). Pick out warnings
  with `journalctl --user -u pancetta -o cat | jq -rR 'fromjson? | select(.level=="WARN") | .fields.message'`.
  `-R` with `fromjson?` skips the few plain lines that can still reach stderr:
  a panic is logged as a JSON event with target `panic` and Rust's plain panic
  message (with any backtrace) follows it, a fatal startup error ends with a
  plain `Error: ...` line, and a managed `rigctld` killed outside the normal
  shutdown prints one plain line. The daily log file keeps its name, so the
  day you switch formats holds both text and JSON lines.
- **macOS:** `packaging/launchd/net.hagale.pancetta.plist` — `KeepAlive` with a
  `ThrottleInterval`. The supervisor's stdout and stderr go to
  `~/.pancetta/logs/launchd.out.log` and `~/.pancetta/logs/launchd.err.log`,
  which live in your home directory and so survive a reboot. With
  `--log-format json` in `ProgramArguments`, the log lines go to
  `launchd.err.log` instead of `launchd.out.log`. Install from the
  repository root:

    ```bash
    mkdir -p "$HOME/Library/LaunchAgents" "$HOME/.pancetta/logs"
    cp packaging/launchd/net.hagale.pancetta.plist "$HOME/Library/LaunchAgents/"
    # Edit the installed copy before loading it:
    # set ProgramArguments[0] to the absolute path of your release-built pancetta
    # binary (`cargo install` puts it at /Users/YOURNAME/.cargo/bin/pancetta;
    # see "Starting a long-running station from the release build");
    # replace /Users/YOURNAME in BOTH log paths with your absolute home directory.
    # Use the actual path, not ~ or $HOME inside the plist.
    "${EDITOR:-vi}" "$HOME/Library/LaunchAgents/net.hagale.pancetta.plist"
    plutil -lint "$HOME/Library/LaunchAgents/net.hagale.pancetta.plist"
    launchctl load -w "$HOME/Library/LaunchAgents/net.hagale.pancetta.plist"
    tail -f "$HOME/.pancetta/logs/launchd.out.log" "$HOME/.pancetta/logs/launchd.err.log"
    ```

  Upgrading an existing installation: `launchctl unload` the agent during a safe
  idle interval, repeat the sequence above, and reapply your binary-path
  customization to the new copy — the installed plist is a copy, so it keeps
  the old `/tmp` log paths until you replace it (launchd does not expand `~`,
  and old `/tmp` logs are not moved automatically; copy any you still need).
  A per-user LaunchAgent resumes after user login following a reboot. The two
  supervisor log files are **not** rotated; the 14-file retention below applies
  only to the daily application logs (`pancetta.log.*`).
- **Windows:** the release zip includes `windows/install-pancetta-service.ps1`
  and `windows/uninstall-pancetta-service.ps1`. Supply
  [NSSM 2.24-101-g897c7ad or newer](https://nssm.cc/download) in `windows\`
  or on PATH, extract to a stable folder, and open PowerShell as administrator
  using your station account.
  Run `.\windows\install-pancetta-service.ps1` and enter the account password
  to start the headless, auto-starting `Pancetta` service. Supervisor logs are
  under `%LOCALAPPDATA%\pancetta\logs`; application logs and data remain
  under `%USERPROFILE%\.pancetta`. Run
  `.\windows\uninstall-pancetta-service.ps1` to stop and remove the service
  while preserving all data. See the zip's `windows/README.md` for upgrades
  and the required first-run boot, audio and graceful-stop checks.

Always run the supervised station with `--headless` (no TUI). Use the TUI
interactively for setup, manual operation, and monitoring.

---

## Linux service readiness and watchdog recovery

Install or upgrade the user service from the repository root. The installed
`ExecStart` runs `%h/.cargo/bin/pancetta`, the release binary that
[Starting a long-running station from the release build](#starting-a-long-running-station-from-the-release-build)
installs; edit it only if your release binary lives elsewhere. Never point it
at a development build:

```sh
mkdir -p ~/.config/systemd/user
cp packaging/systemd/pancetta.service ~/.config/systemd/user/
"${EDITOR:-vi}" ~/.config/systemd/user/pancetta.service
systemctl --user daemon-reload
systemctl --user restart pancetta.service
systemctl --user enable pancetta.service
loginctl enable-linger "$USER"
systemctl --user show pancetta.service -p Type -p WatchdogUSec -p WatchdogSignal -p TimeoutStartUSec -p TimeoutStopUSec
```

The installed settings are `Type=notify`, `NotifyAccess=main`, `WatchdogSec=60`,
`WatchdogSignal=SIGTERM`, `TimeoutStartSec=120`, `TimeoutStopSec=45`,
`KillMode=mixed`, `Restart=always` and `RestartSec=2`. Start limits remain five
starts in 60 seconds. Expected properties are `Type=notify`,
`WatchdogUSec=1min`, `WatchdogSignal=15`, `TimeoutStartUSec=2min` and
`TimeoutStopUSec=45s`. Property order can vary by systemd version.

`systemctl start` and `restart` wait for `READY=1` and print nothing on success.
READY means startup has completed and audio, DSP, decoder and the rig loop have
initialized. Disabled rig control counts as ready for a receive-only station.
It does not promise successful RF operation. A slow component can become ready
later; one that never initializes causes the 120-second startup timeout.
WAV and replay diagnostics do not advertise station readiness.

Completed coordinator health passes send watchdog notifications. A stalled
monitor causes expiry after roughly 60 seconds without an accepted heartbeat,
plus stop and restart delays. The watchdog measures health-pass progress; it
does not detect every decoder or audio callback deadlock. SIGTERM gives the
normal unkey drain a chance to run while managed rigctld remains alive. A
completely wedged runtime can require a force-kill after 45 seconds. Software
cannot guarantee physical unkey after such a hang. A restart reloads
`[autonomous].enabled`; an in-memory emergency halt is not persisted.

Real systemd restart and macOS TCC qualification remain pending. To qualify the
service later, use a receive-only configuration with both
`[rig.interface].enabled = false` and `[autonomous].enabled = false`. Do not use
an on-air station for this test:

1. Install and start the unit. Confirm start waits for READY in the journal.
2. Record `systemctl --user show pancetta.service -p MainPID -p NRestarts`.
3. Send `kill -SIGSTOP <MainPID>` to that main process only.
4. Wait for the 60-second watchdog interval, the 45-second forced-stop budget
   and the restart delay. Check for a new MainPID, increased NRestarts and a
   watchdog event in `journalctl --user -u pancetta.service`.
5. Remove any temporary service overrides, reload the units and restore the
   intended configuration only after the test service is stopped.

## Field diagnostics

`pancetta doctor` runs eleven checks and prints a one-line fix for every warning
or failure. The new `network services` row probes enabled cqdx HTTP and
DX-cluster TCP endpoints within one three-second deadline. Network failure is
advisory. Disabled integrations send no probe. With no enabled services, the
row warns and explains how to enable one. This is not a general Internet test.

`wavelog upload` (the last row, advisory) passes as `not enabled (skipped)`
and sends nothing when `[network.wavelog]` is off. When it is on, it sends
`GET /index.php/api/v2/token` and a `POST /index.php/api/v2/qso` with
`"dryrun": true` to the configured host only, with no redirects, within one
5-second deadline. It passes when the token has `qso:write` and the dry run
parses the test record. It fails on a rejected token, a missing scope, a
refused station profile, a missing API v2 (Wavelog older than 3.1.0), a
redirect, or a private address without `allow_private_targets`. It warns on
a timeout or a 5xx. If the server ignores the dry run and imports the test
contact, the row fails and says which N0CALL contact to delete. The token is
never printed. A Wavelog failure never changes the verdict.

`log disk space` checks the volume containing `~/.pancetta/logs`, using its
nearest existing ancestor if the directory does not yet exist. It does not
create files. Less than 100 MiB available to this user warns; less than 10 MiB
fails. Free space on that volume while retaining `qsos.adi` and `qso.db`. A query
error warns and asks you to inspect the volume with the OS disk tool.

`microphone permission` queries macOS authorization without requesting approval.
Denied or restricted access fails even if a capture succeeds. Undecided or
unknown authorization warns with local approval instructions. Other operating
systems report that this permission check does not apply; audio capture is
checked separately. Silence alone does not prove a permission problem.
Disk exhaustion and known microphone denial affect doctor's existing failure
exit policy. Missing configuration does not suppress these two checks. All
checks continue so a network outage, full disk and denied microphone each show
their own fix in one run.

---

## Phase 5 — first autonomous QSO loop

This is the procedure for the first time you run pancetta with
`[autonomous].enabled = true` against a real antenna. Goal: complete
a full CQ → grid → report → RR73 exchange end-to-end without operator
intervention. Until that lands once successfully, treat every step as
operator-supervised.

### Pre-flight

1. **Build is current.**
   ```bash
   git fetch origin && {
     if [ "$(git rev-parse HEAD)" = "$(git rev-parse origin/main)" ]; then
       echo 'matches origin/main'
     else
       echo 'differs from origin/main'
     fi
   }
   ```
   If the revisions differ, inspect the local changes and branch history.
   A different revision is not necessarily behind. Run on a known-clean tree.
   Install that revision from the release build and confirm `pancetta info`
   prints `Build profile: release`, as
   [Starting a long-running station from the release build](#starting-a-long-running-station-from-the-release-build)
   describes.

2. **Test suite is green locally.**
   ```bash
   scripts/check.sh --fast      # fmt + clippy, ~30s
   ```
   Or full check (`scripts/check.sh`, ~10 min) if you've made any code
   changes since the last verified build.

3. **Hardware sanity.**
   - Rig powered on, USB cable seated, audio interface visible:
     `pancetta test-audio --list` shows your CODEC.
   - `rigctld --list | grep -i ftdx10` confirms the model number
     (`1042` for the FTdx10).
   - Dummy load attached — *don't* go live on antenna for the first
     run. We'll switch to antenna once the local pipeline behaves.

4. **Config sanity.**
   ```bash
   pancetta config --show
   ```
   Confirm:
   - `[station].callsign` is your real call (not `N0CALL` / `NOCALL`)
   - `[station].grid_square` is your real grid (4 chars minimum)
   - `[rig.interface].enabled = true`, port and baud match your CAT
     setup (FTdx10 default: model `1042`, baud `38400`)
   - `[audio]` device names match `pancetta test-audio --list` output verbatim
   - `[autonomous].enabled = false` for now (we toggle it last)
   - `[autonomous].max_concurrent_qsos = 1` for first run (don't pile
     QSOs on top of each other while you're learning the behavior)
   - `[autonomous].min_dx_score = 0.3` or higher — lower values
     respond to more stations, including weak/uninteresting ones

5. **Decode-only smoke test.**
   ```bash
   pancetta
   ```
   Listen on 20m FT8 (14.074 MHz dial). Within 60 seconds you should
   see decoded messages in the Band Activity panel. If not:
   - Audio level meter at bottom-right of TUI should bounce when
     stations transmit. Flat = audio device wrong or muted.
   - System clock must be NTP-synced within ±1s. If decode rate is
     zero on a known-active band, suspect clock drift first.

   Press `q` to exit cleanly.

### First manual TX (still on dummy load)

6. **Manual Space-bar test.** With `[rig.interface].enabled = true`
   but `[autonomous].enabled = false`, run pancetta. Wait for a CQ
   to appear in Band Activity, highlight it (↑/↓), press Space.
   Confirm in this order:
   - Status bar: `Calling KXXXX — TX queued (Hz)`
   - Rig display: PTT engages just before the next opposite slot
     boundary (`:00`/`:30` if DX was odd; `:15`/`:45` if DX was even)
   - Watch the rig: ALC stays clean, no flat-line; audio level looks
     normal. While keyed, Shift+S also shows the rig's forward power
     and ALC read over CAT (`TX meter:` under `Rig:`), when the rig
     reports them.
   - PTT releases ~12.7s + 50ms after audio start. The slot-aware
     scheduler ensures we never key during the DX's slot.

7. **Late-press test.** Wait for another CQ. Press Space about 1 second
   into the slot (so ~1s after the heard CQ ended). Confirm:
   - TX still happens *that same slot* (the opposite-parity one),
     using audio-cursor skip-ahead — not deferred 30s.
   - Rig audio is shorter than 12.64s (only the back portion of the
     waveform is emitted).

   This is the WSJT-X-style late-start path. The same-slot window is
   deliberately smaller than `[station].tx_late_max_ms` (default 3000):
   the scheduler holds back the 800ms coalesce window plus a safety
   margin, so at the default a press within roughly the first 1.7s of
   the slot still makes the current slot. Pressing later than that —
   try ~5s in on a second CQ — *should* defer TX by 30s to the next
   slot of the same parity; that is the correct result, not a fault (a
   frame that slipped past the cap between queue time and key time
   would be dropped at the final pre-PTT gate, never keyed
   undecodably). If a press well inside the window still defers,
   check `[station].tx_late_max_ms` (default 3000) and
   `[station].ptt_lead_ms` (default 80).

### Switch to antenna

- **Pick a clean TX offset:** with the operator's TX parity selected
  (Auto, Even, or Odd in `[station].tx_self_parity`), press `t` to
  auto-pick a 25 Hz candidate. `Shift+T` sends a tune carrier. The waterfall's
  occupancy strip (top row) shows the rationale: green/dim = clear, yellow = busy in
  opposite parity (won't collide but courtesy concern), red = busy in
  your parity. The TX cursor (`│`) recolors to match the column it's
  on so manual `[`/`]` adjustments give live feedback.

8. **Switch to antenna.** Disconnect dummy load, connect antenna,
   confirm SWR is sane on a brief tune-up tone. Use the rig's tune button or `Shift+T`
   for Pancetta's tune carrier. With `swr_protection` on (the default), Pancetta halts
   all TX after high-SWR keyed time reaches `swr_trip_delay_ms`, default 5000 ms, above
   `max_swr`, default 3.0. High keyed time accumulates across transmissions; unkeyed
   time does not count. A reading at or below the limit resets it, as does more
   than two minutes without a high reading. Zero delay trips on the first high reading. CAT
   support is required; real-rig trip qualification is pending.

   The strip then shows `■ RX ONLY` and `⚠ High SWR …`. Fix the antenna,
   press `g` to re-enable TX, then `a` to resume autonomous operation.
   The halt is held in memory; see the process-restart warning under [Operating modes](#modes-of-operation). If the strip shows
   `⚠ SWR protection is unavailable on this rig`, your rig or Hamlib
   build does not report SWR, so keep watching an external meter.
   If the strip shows `⚠ ALC overdrive: reduce audio drive …`, two ALC
   readings in a row were above `max_alc` while keyed: lower the
   computer's sound-card output level or the rig's USB/DATA input level
   until ALC stays at or below the limit. TX continues meanwhile; press
   `!` to acknowledge the warning.

9. **One real manual QSO.** Repeat steps 6–7 against an actual on-air
   CQ. Watch PSKReporter (within ~30s of TX) to confirm we got out.
   Look for `0 ≤ DT ≤ 0.3` in the spotting station's report — that
   means our timing is within the WSJT-X tolerance window.

### Enable autonomous mode

10. **Set `[autonomous].enabled = true`** in `~/.pancetta/pancetta.toml`.
    Save. Restart pancetta.

    The startup log line should include `Starting autonomous operator
    component`. If you see `Autonomous operator disabled in
    configuration`, the config didn't save or pancetta is reading a
    different file (`pancetta config --validate` prints which file(s) it
    loaded).

11. **Watch for one cycle.** With antenna live, watch the TUI for at
    least 5 minutes. Expected behavior:
    - Decoder runs every 15s slot, populates Band Activity.
    - Autonomous status (in the TUI) cycles through Hunting / Calling
      CQ / In QSO depending on what's heard.
    - When a high-priority station appears (rare DXCC, etc.) the
      operator initiates a response within one slot.
    - Watch PTT — it should engage on the right slot parity, every
      time.

12. **First end-to-end QSO.** Wait for the operator to start a QSO.
    The full progression is: heard CQ → respond with our grid →
    receive their report → send our R-report → receive their RR73 →
    send 73. Five MessageToSend events, all on the same latched
    parity. The QSO should land in `~/.pancetta/qsos.adi` with all
    fields populated.

    ```bash
    tail -1 ~/.pancetta/qsos.adi
    ```

    Spot-check: callsign, grid, RST sent/received, start/end time,
    band, mode (`FT8`).

### Failure modes & abort

- **Shift+T tunes the antenna.** Single tone at TX offset with PTT engaged for
  12 seconds (matches WSJT-X's tune semantics, except WSJT-X has no
  auto-stop; pancetta auto-stops to play nice with the 14-second
  PTT safety watchdog). Amplitude is 0.5 (fixed in source); operator
  is responsible for setting rig power *low* before pressing Shift+T.
  Press Shift+T again to abort early; `h` also halts; the auto-stop is the
  third backstop. **Workflow**: dial rig power down to ~10W, press
  Shift+T, watch your antenna analyzer / SWR meter, optionally press Shift+T
  again when you're done. Re-press Shift+T to extend past 12s.

- **`h` halts the current TX without exiting.** Same ~150ms PTT-release
  as `q` (interruptible_sleep wakes the TX worker, drops PttGuard
  → PTT-off), but pancetta keeps running and listening for the next
  slot. `h` also stops repeating CQ (so you don't immediately re-arm).
  Use `h` when you want to abort the *current* attempt — you misdialed,
  the conditions changed, you saw a higher-priority decode mid-TX.
  **Test this on dummy load before going live**: arm a manual Space-
  bar TX, hit `h` while audio is playing, confirm PTT releases within
  ~200ms and pancetta is still up.

- **`q` at any time releases PTT within ~150ms AND exits (with `[y/N]` confirm).** Three
  paths fire on shutdown (PAN-277): (1) the TX worker wakes within one
  50 ms chunk and its PttGuard queues PTT-off, which Hamlib executes while
  draining its shutdown queue; (2) the coordinator queues its own PTT-off
  for the same drain; (3) a fresh rigctld connection sends PTT-off directly
  with a 6 s budget and up to 3 s per reply. The worker and Hamlib drain then exit. Same dummy-load test applies; `h` is the lighter version.

- **Ctrl-C** also works for emergency shutdown. The signal-hook task
  triggers the same coordinator shutdown path.
- **TX into the DX's slot.** Should be impossible after the
  slot-aware-TX work, but if you ever observe it on a PSKReporter
  spot (DT > 5s on a DX you just answered), file a bug — that's a
  regression of the parity latch.
- **Self-decode ping-pong.** If the autonomous operator ever responds
  to a CQ from your own callsign, abort immediately. The `our_callsign`
  filter in `pancetta-qso/src/qso_manager.rs` is supposed to prevent
  this; a bug there would create an infinite ping-pong on alternating
  parities. Disable autonomous mode in config and report.
- **PTT stuck on.** Should not happen after `Ctrl-C` (PttGuard fires).
  If it ever does, kill the rig PTT manually via the radio's panel
  and report what state pancetta was in.

### Post-session

- Check the full session log:
  ```bash
  ls -lt ~/.pancetta/logs/ | head -5
  ```
- Skim for `WARN` / `ERROR` lines:
  ```bash
  grep -E "WARN|ERROR" ~/.pancetta/logs/pancetta.log.$(date -u +%Y-%m-%d) | head -50
  ```
  The same command matches JSON lines from `--log-format json`
  (`"level":"WARN"`).
  Logs rotate daily (UTC) and pancetta keeps the newest 14 files — this
  retention applies only to the daily application logs (`pancetta.log.*`),
  not to the unrotated launchd supervisor files (`launchd.out.log`,
  `launchd.err.log`) that may sit in the same directory.
- Confirm completed QSOs landed in ADIF:
  ```bash
  grep -c "<eor>" ~/.pancetta/qsos.adi
  ```
- Review what the station transmitted:
  ```bash
  tail -5 ~/.pancetta/tx-log.jsonl
  ```
  Each line is one frame whose audio went to the rig while PTT was keyed:
  UTC time, mode, TX dial, audio offset, the exact text, local or remote
  origin, and the QSO it belonged to (fields in `docs/CONFIG.md`, "TX log").

---

## Reading the TUI

A few things to know about the Band Activity surface:

- **The single-row banner above Band Activity** shows in-progress QSOs:
  `QSO: K1ABC (wait rpt · 0:42 · 1500Hz)`. Updated live every time the
  QSO state machine advances. Empty list shows `QSO: (none in progress)`.
- **Decodes addressed to your callsign are pinned to the top of the
  Band Activity table** (newest-first within the pinned region) and
  shown in bold + accent color with a `→` prefix on the call column.
  This is the "someone is calling me" surface — Space-pressing on a
  pinned row calls them back.
- **The highlight stays on whatever you targeted** even as new decodes
  arrive each slot. Without that, Space-press would call the wrong
  station every 15 seconds; the scroll position is bumped on insert
  to track your selection.

## Day-to-day operation

Once Phase 5 is verified, daily startup is just:

```bash
pancetta
```

This starts the release binary that `cargo install` put on your `PATH`
(see [Starting a long-running station from the release build](#starting-a-long-running-station-from-the-release-build)).
If the readiness strip shows `DEV BUILD: DECODE YIELD REDUCED`, you
started a development build; reinstall from the release build. To move a
running station to a newer revision, follow
[Updating a running station to a new release build](#updating-a-running-station-to-a-new-release-build).

The autonomous operator will pick up where it left off (worked-station
history is persisted in the QSO database, rebuilt from ADIF on each
start).

To suspend autonomous operation without exiting pancetta, press `a`
(toggle autonomous mode) or `Shift+P` (pause / resume) in the TUI.
Editing `[autonomous].enabled` in the config file does **not** change a
running station: it takes effect at the next restart (see
[CONFIG.md → Hot reload](CONFIG.md#hot-reload) for the few settings that
do apply live).

---

## Troubleshooting (operational)

For first-run / install issues, see [`TROUBLESHOOTING.md`](TROUBLESHOOTING.md).

### Revoking a suspect remote client

1. Edit `~/.pancetta/pancetta.toml` (or your `--config` file) and remove
   the client's keyId from `[network.station_agent].tx_allow_list`. Save.
2. Within a few seconds the TUI diagnostics show
   `tx_allow_list entry removed: {keyId} — session evicted, authorization
   revoked`. The client's session is dropped, its hello token is
   deny-listed, and it is disarmed if it held the arm or control. No
   restart is needed.
3. To cut off all remote transmission at once, also set
   `[network.station_agent].remote_tx_enabled = false` (live: queued
   remote frames are dropped, a transmission in progress stops).
4. To shut the whole remote-access channel down, set
   `[network.station_agent].enabled = false` (live: sessions close and
   the arm is disarmed).
5. cqdx-integrated stations: also revoke the client's edge in cqdx —
   the authorizations poll re-admits edges cqdx still returns.
6. Re-granting access (adding an entry back, re-enabling) requires a
   restart; the TUI says so on save.

If the TUI shows no `Config reloaded` line after a save, pancetta is
not watching that file (see [CONFIG.md → Hot reload](CONFIG.md#hot-reload)):
press `Shift+Q` to stop transmitting and restart pancetta so the edit
takes effect.

### Autonomous mode runs but never transmits

- Check `[autonomous].min_dx_score` — too high (close to 1.0) and
  nothing on a quiet band will clear the threshold.
- Check `[autonomous].cq_after_idle_cycles` — if 0 was set, validation
  rejects the config; if very large (50+), CQ takes a long time to
  start on a quiet band.
- Check `~/.pancetta/logs/pancetta.log.<YYYY-MM-DD>` for `Auto-responding to CQ from`
  log lines. If absent, no CQ has cleared filters yet.

### pancetta exits at startup with `config file … failed to load`

- A config file pancetta found exists but does not parse (syntax error,
  wrong value type) or cannot be read. The error names the file and the
  line.
- Run `pancetta config --validate`: it prints which file(s) it read and
  exits non-zero while any of them is broken. Fix the named file, then
  validate again. `pancetta setup` repairs only `~/.pancetta/pancetta.toml`:
  on save, it keeps that broken file as `pancetta.toml.bak` (or the next
  free `pancetta.toml.bak.N` if that name is taken) and writes a fresh
  one. It does not repair files in other search locations.
- Unattended/systemd hosts now fail to start on a broken config instead
  of running on all-default settings (callsign N0CALL). That fallback
  never applied the operator's file, so the station was never configured
  as intended.

### macOS: pancetta waits for microphone approval, or doctor shows FLAT LINE over ssh

macOS asks one process for microphone permission: the "responsible" one.
From a Terminal window that is Terminal, which already has access. Over
ssh, in a tmux session started over ssh, and under the LaunchAgent,
pancetta makes itself the responsible process and macOS asks about
pancetta itself (`net.hagale.pancetta`).

Approve it once:

1. Start the station over ssh (`pancetta --headless`) or load the LaunchAgent.
   pancetta says microphone access needs a one-time approval and waits.
2. At the Mac, log in as the same user, or connect with Screen Sharing,
   and click Allow on the microphone prompt for pancetta.
3. The waiting station starts by itself. Check with `pancetta doctor`
   over ssh; the audio level row should PASS.

If no prompt appears, open System Settings > Privacy & Security >
Microphone at the Mac and turn on pancetta.

Each new pancetta binary needs this approval again. Release binaries are
not signed with a Developer ID, so macOS ties the approval to the exact
binary, and an upgrade or a rebuild is a new binary. If pancetta is
listed and turned on but the station still waits after an upgrade, run
`tccutil reset Microphone net.hagale.pancetta` at the Mac and start
pancetta again to get a new prompt.

The ssh-started station runs as two processes: a small parent and the
station. Stop it with Ctrl-C or SIGTERM. A SIGINT sent to the parent's
pid alone is ignored, and a SIGKILL of the parent leaves the station
running; stop the station by its own pid in that case.

`PANCETTA_MACOS_RELAUNCH=0` turns the relaunch off. pancetta then uses
the launching app's approval, as before PAN-264.

### Logged QSOs don't appear in `qsos.adi`

- ADIF write is fail-soft: a failed open logs a `WARN` and the QSO
  goes to the SQLite index only. Check the log for `ADIF writer init
  failed`.
- The SQLite index at `~/.pancetta/qso.db` is rebuildable from ADIF on
  startup whenever its contacts differ from the ADIF, regardless of file times. If ADIF is the truth and the DB is stale, delete the DB and
  restart — the index gets replayed from ADIF.

### Pancetta is decoding fewer signals than WSJT-X on the same band

First run `pancetta info` and check that it prints `Build profile: release`.
If it prints `Build profile: development`, reinstall as
[Starting a long-running station from the release build](#starting-a-long-running-station-from-the-release-build)
describes, so you compare the build you leave on the air.

Otherwise this is the open decoder-sensitivity gap. The synthetic test fixtures
show pancetta beats `ft8_lib` (115.8% on cross-validation), but no
direct on-air comparison against WSJT-X has been measured rigorously.
If you observe this, capture a 15-minute recording (raw audio, both
pancetta and WSJT-X side-by-side) and we'll get a real number.

### Pre-push hook is slow

`scripts/check.sh` runs the full lane (`fmt`, `clippy`, workspace
tests, examples build, `cargo deny`) which takes ~10 minutes on a cold
cargo cache. For documentation- or config-only changes, bypass with:

```bash
git push --no-verify
```

The system prompt forbids this for code changes; reserve it for
genuinely no-Rust commits.

---

## Related docs

- [`README.md`](../README.md) — first-time install, build, config keys at a glance.
- [`docs/CONFIG.md`](CONFIG.md) — every config key, with examples and defaults.
- [`docs/ARCHITECTURE.md`](ARCHITECTURE.md) — crate layout, message bus, data flows.
- [`docs/superpowers/specs/2026-04-27-dx-slot-aware-tx-design.md`](superpowers/specs/2026-04-27-dx-slot-aware-tx-design.md) — slot-aware TX design.
- [`CLAUDE.md`](../CLAUDE.md) — project state, known gaps, development phases.

---

## Decoder Research Iteration Loop

The research harness produces scorecards and tracks experiments. This
loop is local-only (never in CI) and runs in normal Claude Code sessions
(not headless).

### First-time setup (one-shot)

```bash
# Build the research crate.
cargo build --release -p pancetta-research

# Generate the synth corpus.
cargo run --release -p pancetta-research --bin gen-synth -- \
    --config research/corpus/synth/manifests/clean.config.json \
    --output research/corpus/synth/manifests/clean.manifest.json

# Curate the operator's real-world WAVs.
# ~/.pancetta/recordings fills only on a station whose config sets [audio.recording] auto_record = true and directory = "~/.pancetta/recordings" (docs/CONFIG.md).
cargo run --release -p pancetta-research --bin curate -- \
    --source-dir ~/.pancetta/recordings --output-prefix research/corpus/curated/ft8

# Cache jt9 baseline for all tiers (~45 min total; one-time).
for tier in fixtures synth curated-hard-200 curated-hard-1000 wild-50; do
    cargo run --release -p pancetta-research --bin baseline -- --tier "$tier" --mode ft8
done

# Compute the main.json baseline.
#
# Canonical convention (as of 2026-05-31): main.json is generated with
# the harness-side FP filter ON (`--fp-filter-baselines`). The filter
# drops decodes whose callsigns are absent from the jt9-baselines union
# reference set — invisible to recall (truth matches are by definition
# already in the reference set) but it strips the marginal/likely-FP
# tail from `novel_decodes`. Every graduation sweep in this project's
# history was measured FP-filter-on, so main.json must match for
# apples-to-apples comparisons. The scorecard's
# `config.fp_filter_active` field records whether the filter ran;
# compare-tool/diffs assume it matches between sides.
# See: research/experiments/2026-05-31-hard-1000-novel-investigation.md
cargo run --release -p pancetta-research --bin eval -- \
    --tier fixtures,synth-clean,curated-hard-200,curated-hard-1000,wild-50 \
    --fp-filter-baselines research/baselines/ft8 \
    --mode ft8 --output research/scorecards/main.json
```

### Running an experiment (Claude-driven)

When you want to try an idea, ask Claude to:

> Pick the highest-priority hypothesis from `research/hypothesis_bank.md`
> and run a full experiment cycle.

Claude will:
1. Pick a hypothesis (respecting the wild-card budget ratio in the bank).
2. Create a worktree + branch: `experiment/ft8/<slug>`.
3. Write `research/experiments/<date>-<slug>.md` with hypothesis text.
4. Implement the change on the branch.
5. Run eval: `cargo run --bin eval -- --tier ... --output research/scorecards/<branch>.json`.
6. Run compare: `cargo run --bin compare -- research/scorecards/main.json research/scorecards/<branch>.json`.
   The compare output includes a `BOOTSTRAP CI` section with 95 % nonparametric
   confidence intervals on per-tier recall and novel deltas (Phase B, 2026-06-01;
   see `research/experiments/2026-06-01-phase-b-bootstrap-ci.md`). If the
   headline tier reports `NOT significant`, the win is statistically
   indistinguishable from same-config rayon/OSD noise — default to SHELVE
   unless a corroborating tier (hard-1000, wild-50, or synth-clean SNR-at-50%)
   also moves significantly. The CI requires `per_wav_records` on both
   scorecards (always present on eval runs from 2026-06-01 onwards;
   older scorecards in `history/` will trigger an explicit skip banner).
   Override knobs: `--no-bootstrap`, `--bootstrap-n N` (default 1000),
   `--bootstrap-seed S` (default 0xb007).
   If `compare` prints `BASELINE CACHE SCHEMA MISMATCH`, the two scorecards
   were scored on different jt9 baseline caches (PAN-679), and `main.json`
   must be regenerated on current caches before the delta is judged.
7. Decide merge/shelve/defer based on composite delta + regression flags.
8. If WIN: PR to main, scorecard moves to `history/`, journal updated, hypothesis-bank entry marked graduated.
9. If LOSS: journal documents learnings, follow-ups added to bank, branch deleted, artifacts marked for 14-day purge.
10. Report to operator and either continue (per `/loop`) or stop.

### Checking on the loop's state

```bash
./scripts/research-env.sh --status           # what's in flight, what shelved, what merged
cargo run --release -p pancetta-research --bin leaderboard   # ranked scorecards
./scripts/research-env.sh --preflight        # disk-cap check
```

### Stopping or recovering

- `Ctrl-C` an in-progress eval to abort (eval is idempotent; rerun resumes).
- `./scripts/research-env.sh --pin <slug>` to protect a specific experiment's artifacts from purge.
- `./scripts/research-env.sh --cleanup` (dry-run) shows what would be purged; add `--execute` to actually remove.

---

## Local FT8 benchmark (PAN-369, PAN-462)

The public repository does not run this benchmark in GitHub Actions. The former
workflow is retained as an inactive reference at
`.github/benchmarks/ft8-benchmark.yml`; it has no schedule or dispatch while
outside `.github/workflows/`. Run `cargo bench -p pancetta-ft8` locally on one
quiet Linux host. Compare only results produced on that same host.

### Disconnect any Actions runner

If a bench runner was previously registered, an administrator must stop its
runner service on the host, remove its repository-level registration in
Settings → Actions → Runners, and check whether an organization runner group
still grants this repository access. Withdraw that group access or remove the
runner from the group. Confirm the host no longer appears in this repository's
runner inventory. Moving the workflow file alone does not revoke runner access.
Keep this host disconnected from public repository Actions; future automation
requires a private environment limited to trusted workflows and reviewed source.

### Prepare the host

Use one quiet Linux machine with no competing runner, desktop session, or CPU
heavy cron job. Disable CPU frequency boosting when practical. Install `git`,
`python3`, a C compiler, and the pinned Rust toolchain in `rust-toolchain.toml`.
Use a trusted checkout of the reviewed default branch, including submodules.
Do not run a fork pull request's code on this host.

Criterion's baseline lives outside the checkout at
`${XDG_STATE_HOME:-$HOME/.local/state}/pancetta/ft8-bench/<rust-version>/<baseline-revision>`.
The Rust version comes from `rustc --version`; the baseline revision is `v1`
from the inactive reference's `BASELINE_REVISION`. Keep this directory across
runs. Set `baseline_revision` below to that value. Run this snippet from the
trusted checkout on the bench host. Set `seed_baseline=1` once for a new
namespace; leave it `0` for later comparisons.

```bash
(
  set -euo pipefail
  baseline_revision=v1
  seed_baseline=0
  version_line=$(rustc --version)
  rust_version=$(awk '{print $2}' <<<"$version_line")
  [[ $rust_version =~ ^[0-9]+\.[0-9]+\.[0-9]+ ]] || { echo "Invalid Rust version: $version_line" >&2; exit 1; }
  baseline_dir="${XDG_STATE_HOME:-$HOME/.local/state}/pancetta/ft8-bench/$rust_version/$baseline_revision"
  CRITERION_HOME=$(mktemp -d)
  export CRITERION_HOME
  trap 'rm -rf -- "$CRITERION_HOME"' EXIT
  cargo bench -p pancetta-ft8
  if [[ $seed_baseline == 1 ]]; then
    if [[ -e $baseline_dir ]]; then
      echo "Baseline already exists at $baseline_dir; refusing overwrite" >&2
      exit 1
    fi
    bash scripts/ci/check-criterion-regression.sh "$CRITERION_HOME" "$CRITERION_HOME" 15
    staging="$baseline_dir.tmp.$$"
    trap 'rm -rf -- "$staging" "$CRITERION_HOME"' EXIT
    mkdir -p "$(dirname "$baseline_dir")"
    cp -a "$CRITERION_HOME" "$staging"
    mv -T "$staging" "$baseline_dir"
    echo "Stored baseline at $baseline_dir"
  else
    bash scripts/ci/check-criterion-regression.sh "$baseline_dir" "$CRITERION_HOME" 15
  fi
)
```

The comparator prints each benchmark's baseline, current mean, and percentage
change. It fails for a mean more than 15% above baseline, a missing or extra
benchmark, or invalid estimates. Exactly +15% passes. The comparator's offline
tests run with `bash scripts/ci/tests/check-criterion-regression.sh`.

For a toolchain bump, the new Rust version creates a new baseline namespace:
seed it locally. For hardware changes or an accepted timing shift, bump
`BASELINE_REVISION` in the inactive reference through review and seed the new
revision. Never overwrite or edit a stored baseline to make a comparison pass.
