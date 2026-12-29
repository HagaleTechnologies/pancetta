# Pancetta User Guide

For the licensed ham who just built pancetta and wants to get on the air.
This guide is task-oriented: your first 5 minutes, your first QSO, then
"how do I…" answers. (Owner-operator procedures live in `docs/RUNBOOK.md`;
every config key lives in `docs/CONFIG.md`.)

---

## Your first 5 minutes

You've run `cargo build --release` (with `--recursive` on the clone — the
build warns if the C decoder is missing). Now:

### 1. Run the wizard (~2 minutes)

```bash
./target/release/pancetta
```

On first run (no config yet) pancetta walks you through:

- **Station** — callsign, Maidenhead grid (e.g. `FN42`), TX power.
- **Audio** — pick your rig's USB CODEC from a numbered list for **both**
  input and output. This is the #1 thing to get right: the wrong input
  device means zero decodes; the wrong output device means PTT keys the
  rig while your FT8 tones play through the laptop speakers.
- **Rig CAT control** — answer `y` if your radio is connected by USB now.
  Pancetta lists your serial ports (with USB product names), asks for the
  rig model (e.g. `FTdx10`, `IC-7300`; see
  [supported rigs](SUPPORTED_RIGS.md)), baud rate (38400 for a Yaesu
  FTdx10), and PTT method (**CAT** is right for most modern rigs).
  Answer `n` to stay decode-only; you can add the rig any time with
  `pancetta setup`.

Everything is saved to `~/.pancetta/pancetta.toml`.

### 2. Run the doctor (~10 seconds)

```bash
pancetta doctor
```

Seven independent checks — config, system clock vs NTP, audio input
device, a 2-second audio-level capture, the C decoder, rigctld, and the
git submodule — each with a one-line fix when it fails. **Green doctor =
you will decode.** The two classic first-run killers it catches:

- **Clock offset ≥ 1 s.** FT8 slots are aligned to UTC; a drifted clock
  fails every decode while looking otherwise healthy.
- **Flat-line audio.** The input device exists but no signal reaches it
  (OS-muted, wrong device, rig AF at zero). On macOS, doctor names a known
  missing microphone approval. Open System Settings > Privacy & Security >
  Microphone and allow access for pancetta or the terminal app running it,
  then restart that app and re-run `pancetta doctor`. Approval is normally
  needed only once. If macOS has not asked yet, allow access when it asks;
  restricted access requires the Mac's administrator. Approved or unknown
  access keeps the generic device and audio-level advice.

### 3. Start and watch the first decode (~30 seconds)

```bash
./target/release/pancetta
```

Tune the rig to an FT8 dial frequency (20 m: **14.074 MHz**, USB). Decodes
arrive in bursts at the end of each 15-second slot — within two slots the
**Band Activity** panel should fill. If it doesn't: `pancetta doctor`
again, then `Shift+D` (diagnostics history) and `Shift+S` (station health)
inside the TUI.

**Terminal size.** Pancetta lays out its panels from 80×20; 80×24 is the
smallest recommended size. The title bar keeps the slot clock, UTC clock,
callsign and TX policy, dropping the app name, grid and other chips first.
All default chips fit from about 126 columns. Below 80×20, the resize screen
still shows the title row. DX Hunter and Callers show fewer
columns in narrow panels — call, entity/message and SNR always stay. `?`
help scrolls with ↑/↓ when it doesn't fit.

That's the whole path. With a rig configured you are now one keypress from
transmitting.

---

## Your first QSO

FT8 exchanges are fixed-format and take ~1 minute. Pancetta runs the
sequence for you; you pick the station.

### Reading the Band Activity panel

Each row is one decoded transmission: UTC time, SNR (dB), time offset,
audio frequency, and the message. `CQ` rows are stations asking to be
called. Move with `Up`/`Down` (or jump panels with `1`–`5`:
Band Activity / QSO Status / Callers / DX Hunter / TX Placement).

### Calling: Space

Select a CQ row and press **Space**. Pancetta answers with your grid in
the next appropriate slot and then runs the standard exchange (your
callsign here shown as K1ABC):

```
CQ W1AW FN31          ← they call CQ
W1AW K1ABC EM13       ← you answer with your grid       (pancetta sends)
K1ABC W1AW -07        ← they send your report
W1AW K1ABC R-12       ← you roger + their report        (pancetta sends)
K1ABC W1AW RR73       ← they confirm; QSO is complete
W1AW K1ABC 73         ← courtesy sign-off               (pancetta sends)
```

Watch it in the **QSO Status** panel (`2`). The QSO logs automatically to
`~/.pancetta/qsos.adi` (+ the query index `qso.db`). Space is
context-aware: if the selected station is already mid-exchange with you,
it re-sends the *correct next message*, not your grid.

If someone answers **your** CQ, they appear in the **Callers** panel
(`3`) — select and press **Enter** to reply at the right step.

### Keys you must know before transmitting

| Key | Effect |
|---|---|
| `h` | **Halt current TX** — drops PTT within ~150 ms and unkeys a `p` key-down |
| `Shift+Q` | **EMERGENCY STOP** — abort TX and unkey the rig, autonomous off, TX policy → Disabled |
| `g` | Cycle TX policy: **Full → Respond-only → Disabled**; landing on Disabled halts TX and unkeys the rig |
| `k` | Abort the selected QSO immediately, no confirmation (any panel) |
| `r` | Re-send your last message in the selected QSO (QSO Status panel only) |
| `Esc` | Clear the stop banner / dismiss any overlay |

Pancetta refuses to CQ as `N0CALL`, the rig interface is **disabled by
default**, and autonomous mode is **off by default** — nothing transmits
until you configured a rig and pressed a key that means "transmit".

---

## How do I…

### …work a specific DX station?

The **DX Hunter** panel (`4`) scores every decoded station by what *you*
need (new DXCC, grid, rarity), with a portable callsign suffix (`/P`, `/POTA`…)
as a possible POTA/SOTA hint. Press `w` for the reason behind a ranking and
its score breakdown. Select and press **Space** — same
exchange as above, but pancetta places your TX and picks the slot parity to
match theirs. `c` starts a repeating CQ of your own; `s` stops it.

DX Hunter lists only stations pancetta (or its WSJT-X) has heard, unless you
turn network spots on. Network-only rows are stations only someone else heard:
`NET` rows from cqdx.io, and DX cluster spots. Space on one QSYs and calls a
station you may not hear, so they are hidden by default. Set
`[ui.dx_hunter] show_network_spots = true` in `pancetta.toml` to show them at
start, or press `n` with DX Hunter focused to show or hide them for the
session; the status line says `Network spots: on` or `Network spots: off`.
Hiding them never changes what pancetta reports: its own decodes still go to
PSKReporter and cqdx.io. A station you hear that the network also spots keeps
its row (`RX+N`), with your band, SNR and offset.

### …hold my TX frequency vs. letting pancetta pick?

- `f` toggles **HOLD** (your offset is pinned) vs **AUTO** (pancetta picks
  a clear one).
- `t` auto-finds a clear 25 Hz-aligned offset and moves your cursor there.
- `←`/`→` or `[`/`]` nudge the TX offset ±50 Hz; `o` types an exact offset
  in Hz (200–2900; blank = back to Auto; setting one implies Hold).
- `u` says "try something else, now" without leaving AUTO: it moves the
  in-progress QSO to a freshly-scored offset, or — with no QSO running — the
  CQ-hunting offset. AUTO only; in HOLD it reports a no-op rather than
  breaking your pin. In AUTO, pancetta also does this on its own after
  `[autonomous] qso_stall_switch_after` cycles with no reply.
- `Shift+F` sets the **dial** frequency (and optional split TX dial) via CAT. Pancetta's band and dial move to it when you press Enter.

### …enable autonomous operation (the supervised way)?

Press `a` to toggle autonomous mode (or set `[autonomous] enabled = true`
in `~/.pancetta/pancetta.toml`; `Shift+P` pauses/resumes). Pancetta then
hunts, calls, completes, and logs QSOs using the priority weights under
`[autonomous.priorities]` (`needed_dxcc`, `needed_grid`, `pota_sota`,
`rarity`, `signal_strength`, penalties — see `docs/CONFIG.md`).

**Compliance framing (US operators; see
`docs/fcc-part97-compliance.md`):** with you present and able to
intervene — at the keyboard, or watching over SSH/screen share — this is
*local/remote control* under §97.109 and is fully compliant on the normal
FT8 frequencies, including originating CQ. **Unattended** operation is
*automatic control* (§97.109(d)), and the standard FT8 frequencies are
outside §97.221(b)'s automatic-control segments — so an unattended station
must at most **respond** to calls (§97.221(c)), never originate CQ.
Practical rule: **stay present while autonomous runs** (the ARRL's
contemporaneous-initiation posture), and if you must step away, press `g`
until the policy reads **Respond-only** — or `Shift+Q` to stop TX
entirely. The licensee remains responsible either way (§97.103).

### …measure which preamp setting helps on this band?

Stop the station, keep RF gain and AGC fixed, and run a headless experiment:

```sh
pancetta --headless --gain-sweep-seconds 600 --gain-sweep-report gain-20m.json
```

The report compares common stations across alternating receive-gain settings.
It restores the original controls before reporting a recommendation. Fewer than
six valid windows per setting or too few matched stations is inconclusive.
TX windows and pending transmission requests are skipped. Fixed TX parity
reserves those slots even without a queued frame. The feature has no live rig
qualification yet.
See [receive-gain sweep](receive-gain-sweep.md) for timing, setup and cleanup limits.

### …upload my logs (QRZ / LoTW / ClubLog / eQSL)?

eQSL upload is experimental, and no upload is retried if it fails; see
[Capability status](../README.md#capability-status).

Every QSO is appended to `~/.pancetta/qsos.adi` (durable ADIF — back it
up). For live per-QSO uploads, enable the blocks in
`~/.pancetta/pancetta.toml` (then `chmod 600` the file — credentials are
plaintext):

```toml
[network.qrz_logbook]
enabled = true
api_key = ""        # logbook Settings → API access key (per-logbook key)

[network.clublog]
enabled  = true
email    = ""       # your ClubLog account email
password = ""       # an Application Password is recommended
callsign = ""       # empty = each QSO's own station call
# api_key: OMIT this line on an official release binary — it falls back to
# Pancetta's own baked-in ClubLog application key. Only set it if you
# registered your own ClubLog application, or you're building from source.
```

**LoTW:** per-QSO upload is wired via TQSL signing (not a raw ADIF POST) —
enable it in `[network.lotw]`:

```toml
[network.lotw]
enabled          = true
tqsl_path        = ""   # path to your installed tqsl binary
station_location = ""   # must match a "Station Location" name in TQSL
```

Each completed QSO is signed with your TQSL certificate (pancetta shells
out to `tqsl`) and uploaded — no raw ADIF POST. If you'd rather sign
manually, or don't have `tqsl` installed, point TQSL/WSJT-X's importer at
`~/.pancetta/qsos.adi` instead. Bulk export with filters:
`pancetta export --since 2026-10-01 --band 20m --mode FT8 --output mylog.adi`.
Export reads `qsos.adi` directly; omit `--output` to write ADIF to standard output.

### …bring in my log from another program?

Export your log as an ADIF (`.adi`) file first. WSJT-X keeps
`wsjtx_log.adi` in its log directory (File → Open log directory); N1MM,
LoTW and QRZ each have an ADIF export. Then preview the import, which
changes nothing:

```bash
pancetta import ~/wsjtx_log.adi --dry-run
```

It prints how many contacts would be added, how many are duplicates, and
each record it could not read (by position and callsign). If that looks
right, run it for real:

```bash
pancetta import ~/wsjtx_log.adi
```

- **Duplicates are skipped.** A contact counts as already logged when the
  callsign, band and mode match and the start times are at most 30 minutes
  apart (the tolerance LoTW uses). Re-running the same import adds nothing.
- **Contacts are kept as written.** Each one is appended to
  `~/.pancetta/qsos.adi` with every field unchanged, QSL status included.
- **Your log is backed up first.** Before the first write, `qsos.adi` is
  copied to `~/.pancetta/qsos.adi.bak` (or the next free `.bak.N`). The
  output names the backup.
- **You can undo it.** The output ends with the undo command,
  `pancetta import --undo <receipt>`, naming the receipt the import saved
  in `~/.pancetta/imports/`. Undo removes only the contacts that import
  added, keeps anything logged since, and works while Pancetta runs.
- **Nothing is uploaded.** Imported contacts never go to QRZ, LoTW,
  ClubLog or cqdx; only QSOs pancetta completes do.

Pancetta loads the imported contacts into its worked-station history the
next time it starts. An import that finds Pancetta writing to your logbook
waits for it to finish.

### …see what I have worked?

```bash
pancetta stats
pancetta stats --since 2026-01-01 --json
```

The report counts QSOs, calls, DXCC entities, four-character grids and US states by band. Confirmed means a QSL card or LoTW confirmation marked Y or V; `pancetta import-confirmations` merges LoTW reports. The command reads `qsos.adi` and writes nothing.

### …switch bands or modes?

- `=` / `-` step the band up/down (CAT moves the dial; active QSOs are
  torn down safely — turning the rig's physical dial does the same).
- `Shift+F` for any arbitrary dial frequency, including split.
- `Shift+M` cycles FT8 → FT4 → FT8 in release builds. FT2 is experimental
  and available only in custom builds with the `ft2` feature;
  it is not a qualified on-air capability. See [Capability status](../README.md#capability-status).
  Switching can be refused while a QSO is in flight. Finish or press `k` to cancel the QSO first.
- `e` cycles decode effort (Eco → Standard → Deep → Max → Auto) if you're
  CPU-bound.

### …use Hound mode (work a DXpedition Fox)?

Select the Fox in the DX Hunter panel (`4`) and press **Shift+H**.
Pancetta engages the WSJT-X Fox/Hound convention: calls above 1000 Hz,
then obeys the Fox's QSY instruction after being called.
On a row tagged `EXT` or `EX+N`, Shift+H works only when WSJT-X heard the
Fox on pancetta's dial and mode; otherwise the status line explains why, as
it does for Space.

`Shift+X` toggles Fox mode itself (running your own pileup). In FT8 it
runs a WSJT-X-style Fox (PAN-386, unreleased). The CQ and every answer
transmit at 300-900 Hz, each on its own 60 Hz slot. An RR73 to one Hound
and a report to another are multiplexed into one frame. A contact is
logged when its RR73 airs. This has been checked with pancetta's own
decoders only, not yet with a real WSJT-X Hound or on the air. Read
`docs/DECISIONS/modes.md` on Fox mode before using this in anger.

### …use GridTracker with pancetta?

Pancetta speaks the WSJT-X-compatible UDP protocol, so GridTracker (and
JTAlert, and most loggers) light up with pancetta's decodes, status, and
logged QSOs — no work needed on the companion app's side. It's off by
default; enable it in `~/.pancetta/pancetta.toml`.

**Same host (pancetta and GridTracker on one machine):**

```toml
[network.wsjtx_udp]
enabled = true
destination = "127.0.0.1:2237"
```

Point GridTracker at `127.0.0.1` port `2237` (unicast, no multicast
needed for same-host). Restart both after changing network settings.
You should see pancetta's decodes appear in GridTracker's Band Activity
and its map populate from your Status.

**Cross-machine (pancetta on the rig machine "A", GridTracker on another
machine "B" on your LAN):**

```toml
[network.wsjtx_udp]
enabled = true
destination = "224.0.0.73:2237"     # multicast group; GridTracker's recommended choice
multicast_interface = "192.168.1.50" # A's real LAN NIC IP — NOT "" (loopback-only default)
multicast_ttl = 3
```

On machine B, open GridTracker's **Settings → General**: set port
**2237**, turn on **Multicast**, and enter the same group IP
(`224.0.0.73`, or any `239.255.x.x`). GridTracker binds 2237 and joins
the group on every IPv4 interface. Restart both programs after changing
network settings.

**Firewall note:** machine B's OS firewall must allow inbound UDP 2237 /
multicast for GridTracker to receive anything. Machine A doesn't need an
inbound rule for the emit-only direction, but the Reply/HaltTx path below
sends back unicast to A's source port — keep that in mind if A also has a
strict inbound firewall.

**Double-click-to-call (GridTracker calling a station through pancetta):**
GridTracker's double-click sends a `Reply` request, which is *remote TX
initiation* — pancetta treats it with the same care as any other
remote-TX path. It only works when **all three** of the following are
set:

```toml
[network.wsjtx_udp]
accept_udp_requests = true      # 1. master switch for ALL inbound requests
allow_tx_initiation = true      # 2. Reply(4) specifically may start a QSO
allowed_request_hosts = ["192.168.1.60"]  # 3. machine B's IP, for multicast destinations
```

Miss any one of the three and the double-click is refused (and logged —
`Shift+D` in the TUI shows every honored and refused request under
`remote.wsjtx`). Two more gates apply but aren't config toggles — the
`Reply` must match a CQ decode pancetta itself sent, and the TX policy
must permit initiation — so if the three above are all set correctly and
a double-click is still refused, check those next.

Those three settings only get the QSO **created**. Before anything keys
the air, the frame also has to pass the shared remote-TX arm gate, and
arming is exclusively a station-agent-channel act: it needs
`[network.station_agent].remote_tx_enabled = true` and a paired,
TX-arm-eligible remote client that has armed and keeps heartbeating
(the arm drops ~30 s after the client goes silent). With no live arm,
the double-click still creates the QSO but every transmission it asks
for is dropped and audited `not-armed` — the WSJT-X settings alone
never put a signal on the air. For a unicast `destination` the peer host is inferred
automatically, so `allowed_request_hosts` isn't needed in that case —
but `accept_udp_requests` and `allow_tx_initiation` are still both
required. GridTracker's "Halt TX" button (`HaltTx`) is always honored
once `accept_udp_requests = true`, independent of `allow_tx_initiation`
— stopping TX doesn't need the same consent as starting it.

What has been checked with each logger: [compatibility table](INTEROP.md).

### …feed WSJT-X's decodes into pancetta?

If WSJT-X runs on the same machine as pancetta (for example as a second
receiver on another radio, or as your modem while pancetta watches), pancetta
can show WSJT-X's decodes in Band Activity and DX Hunter and score them with
the same priority scorer as its own. Turn the listener on in
`~/.pancetta/pancetta.toml` and restart:

```toml
[network.wsjtx_udp]
accept_decodes = true
decode_listen = "127.0.0.1:2238"
```

Then in WSJT-X, open **File → Settings → Reporting** and set **UDP Server**
to `127.0.0.1` and **UDP Server port number** to `2238`. WSJT-X's own "Accept
UDP requests" box does not matter: pancetta never sends anything to WSJT-X.
`accept_decodes` does not need `enabled = true`; the companion broadcast to
GridTracker stays off unless you turn it on.

- **`EXT` marks a WSJT-X decode.** Band Activity shows `EXT` before the
  message. DX Hunter's Src column shows `EXT` (heard only through WSJT-X) or
  `EX+N` (heard through WSJT-X and spotted on the network). Once pancetta's
  own receiver hears the station, the row shows `RX` or `RX+N`.
- **`NET` rows need network spots on.** A station only cqdx.io or the DX
  cluster reported shows only with `[ui.dx_hunter] show_network_spots = true`
  or after `n` in DX Hunter; `EXT`, `EX+N`, `RX` and `RX+N` rows always show.
- **Nothing transmits on its own.** A WSJT-X decode never starts a QSO, an
  autonomous call, an alert or a PSKReporter report. Answering it is still
  your own key press.
- **Only on pancetta's dial and mode.** Space, Callers Enter and Shift+H
  (Hound) refuse an `EXT` decode or `EX+N` row unless WSJT-X heard it
  within 10 Hz of pancetta's dial (the dial the rig reports, or the
  band-key dial without CAT) and in pancetta's mode. The one exception is
  Space on an `EX+N` row with a network spot frequency: it retunes to the
  spot, as on any network-spotted row. This works on any dial, including
  4m, 630m, 2200m and custom dials,
  though the band-plan gate still blocks TX outside the configured band plan
  unless `edge_warnings = false`, as it does for any call. The status line
  explains the mismatch, for example
  `Can't work N4BP. WSJT-X heard it on 40m FT8. Pancetta is on 20m FT8.` or,
  for another dial on the same band,
  `Can't work N4BP. WSJT-X heard it on 14.090 MHz FT8. Pancetta is on 14.074 MHz FT8.`
  Pancetta never retunes to WSJT-X's dial, so tune the rig there first.
  After a band key, Shift+F or spot QSY, pancetta holds the new target
  for up to 3 seconds while the rig still reports the old band. During
  that time the action is refused. Shift+F sets the target when you
  press Enter and shows, for example, `Dial 7.074 MHz (simplex)`.
  When a front-panel change or an autonomous hop takes the rig to another
  band and pancetta adopts the readback, the status line shows, for
  example, `Rig is on 7.074 MHz (40M)` (PAN-475).
- **Decodes wait for WSJT-X's status.** Pancetta bands each decode by the
  dial WSJT-X reports in its Status messages, so it drops decodes until
  WSJT-X has sent one (normally within a few seconds of starting). Only live
  FT8 and FT4 decodes are shown: replays, `.wav` decodes and low-confidence
  decodes are dropped.
- **WSJT-X sends to one UDP Server.** Pointing it at pancetta stops its
  traffic to companions on port 2237, such as GridTracker. Pancetta does not
  pass WSJT-X's decodes on. Its own companion broadcast (`enabled = true`,
  above) feeds GridTracker pancetta's own decodes and logged QSOs, not
  WSJT-X's.
- **Loopback only.** `decode_listen` must be `127.0.0.1` or `[::1]` with a
  fixed port that differs from `destination`; anything else is refused at
  load. `Shift+D` shows the listener's bind line and any dropped-datagram
  summary under `remote.wsjtx`.

### …use pancetta with a screen reader?

Start the station with `pancetta --plain` (or `pancetta run --plain`). The
full-screen view redraws constantly, which a screen reader cannot follow.
`--plain` replaces it with plain text: pancetta prints one line for each
event and reads commands you type, one per line, ending with Enter. Lines
are never redrawn or overwritten, and there is no colour, box drawing,
emoji or prompt character. Your own screen reader (VoiceOver, NVDA, Orca)
reads the output; pancetta has no built-in speech. `--plain` works with
`--replay` and `--no-audio`, but not with `--headless` or `--wav`.

Commands (upper or lower case; `?` also means `help`):

- `help`: read the list of commands.
- `list`: read the stations heard recently, with their numbers. Stations
  calling you come first, then needed stations, then the rest by signal
  strength; at most 20 are read, then `and N more not read.`
- `needed`: read only the needed stations heard recently.
- `call N`: call station number N. It makes the same decision as Space in
  the full-screen view: answer a station calling you, call a CQ, or refuse
  with the same reason (for example a station that already has an active
  QSO).
- `cq`: call CQ at your TX offset.
- `stop`: stop the current transmission (the full-screen view's `h`). It unkeys the rig.
- `estop`: emergency stop (the full-screen view's `Shift+Q`). It unkeys
  the rig, stops transmitting, turns autonomous off, sets the TX policy to
  Disabled and cancels every QSO.
- `band 20m`: change band (`20m`, `20M` and `20` all work). Bands: 160m
  80m 60m 40m 30m 20m 17m 15m 12m 10m 6m 2m.
- `status`: read band, dial frequency, mode, TX policy, autonomous state,
  whether pancetta is transmitting, the transmit readiness check, each
  active QSO, and the last decode period's counts.
- `quiet`: read only stations calling you and needed stations. This is
  the default.
- `all`: read every decode.
- `quit`: stop transmitting and exit.

**Station numbers.** Each station heard gets a number, and keeps it until
the band or mode changes; then numbering starts again at 1. So `call 3`
reaches the station you just heard as 3, even after a newer decode
period. `list` and `needed` read the stations heard in the last three
decode periods, because FT8 stations transmit every other period.

**Quiet and all.** In the default quiet mode pancetta reads, after each
decode period, the stations calling you first, then needed stations, at
most four decode lines, then one summary such as `35 decoded, 2 needed,
1 calling you. Type list to hear the rest.` when some were not read. A
period with nobody calling you and nothing needed prints nothing; `status`
still reports its counts. Type `all` to hear every decode, and `quiet` to
go back. Transmit start and end, what is being sent, and each QSO step are
always read, one line each.

**`stop` versus `estop`.** `stop` ends the frame on the air now, but an
active QSO can transmit again next period; pancetta reminds you of this
when a QSO is active. `estop` stops everything. `--plain` has no command to
turn transmit back on after `estop`: restart pancetta to transmit again.

**Ending.** `quit`, or the end of input (Ctrl+D; Ctrl+Z then Enter on
Windows; or a closed pipe), stops transmitting and exits cleanly. Ctrl+C
also shuts down through the usual path.

**Presence.** Every line you type, even an empty or unknown one, counts as
being at the console, exactly like a key press in the full-screen view;
presence lasts 120 s from your last line. Printed output never counts.
See `docs/fcc-part97-compliance.md`.

### …see why something isn't working?

1. `pancetta doctor` from a shell — config, clock, audio, decoder, rig.
2. `Shift+D` in the TUI — retained diagnostics history (why TX was
   dropped, why a QSO failed, rig errors).
3. `Shift+S` — the station-health panel (one screen: is the station
   healthy right now?). While the rig is keyed, its `TX meter:` row
   shows forward power and ALC read over CAT.
4. Badges in Station Info: `⚠ TX→system default` (TX audio going to your
   speakers, not the rig) and `⚠ RX→fallback device` (configured input
   device not found).
5. Logs: `~/.pancetta/logs/` (daily rotation, 14 kept).
6. What went out on the air: `~/.pancetta/tx-log.jsonl`, one JSON line
   per transmitted frame (written headless too).

TX audio drive is set on the station. Press `F7` to lower drive by 1 dB or `F8` to raise it by 1 dB. The Station Health `TX meter` row shows the selected drive even when the rig does not provide CAT power or ALC readings. A change takes effect on the next transmission or Tune carrier and is saved in the station config. If an ALC overdrive warning appears, try F7 before changing sound-card output or the rig USB/DATA input level.

For a station TUI running in a named tmux session, attach from another terminal with `ssh -tt station.example 'tmux attach-session -t pancetta'`. The keys act on that running station. After reattaching, Station Health shows the current drive. Your SSH account controls terminal access; the read-only WebSocket gateway does not carry these keys.

Press `?` any time for the complete key list.
