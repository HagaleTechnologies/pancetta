# Pancetta Configuration Reference

Pancetta's configuration lives in a single TOML file at
`~/.pancetta/pancetta.toml`. The file is loaded at startup. It is also
watched for changes. The operational settings and remote-access revocations
listed under [Hot reload](#hot-reload) apply to a running station; every
other key needs a restart.

This document covers the keys you'll actually touch, with explanations.
The complete schema — every section, every key, every default — is
[`pancetta-config/defaults.toml`](../pancetta-config/defaults.toml),
which is **generated from the code's `Config::default()`** and
drift-tested in CI, so it can't lie. Every table only needs the keys you
change; anything you leave out keeps its default. A misspelled key is
reported as a warning at startup and by `pancetta config --validate`.

> **Security:** the config file is plaintext on disk. If you set any
> integration password (LoTW, eQSL, Clublog, QRZ), `chmod 600` the file
> and don't commit it. See [`SECURITY.md`](../SECURITY.md) for the full
> threat model.

---

## Where pancetta looks for its config

With `--config <path>`, pancetta reads exactly that file and nothing else.
Without it, pancetta checks these directories in order, and in each one it
uses the first of `pancetta.toml`, `config.toml`, `pancetta.json`,
`config.json` that exists:

| # | Linux | macOS | Windows |
|---|---|---|---|
| 1 | `$XDG_CONFIG_HOME/pancetta` (only when set to something other than `~/.config`) | `~/Library/Application Support/pancetta` | `%APPDATA%\pancetta` |
| 2 | `/etc/pancetta` | `/etc/pancetta` | `%APPDATA%\Pancetta` |
| 3 | `/usr/local/etc/pancetta` | `/usr/local/etc/pancetta` | — |
| 4 | `~/.pancetta` | `~/.pancetta` | `%USERPROFILE%\.pancetta` |
| 5 | `~/.config/pancetta` | `~/.config/pancetta` | `%USERPROFILE%\.config\pancetta` |

pancetta never reads a config file from the current directory unless you name it with `--config`.

Every file found is loaded, and later rows override earlier ones. The
override is per file, not per key: a later file's defaults also replace
most values an earlier file set, even in sections the later file never
mentions. A file that exists but fails to load (syntax error, wrong
value type, unreadable) stops pancetta with an error naming it; it is
never silently skipped. Keep
a single file at `~/.pancetta/pancetta.toml`, and run
`pancetta config --validate` to see which file(s) were read. A table only
needs the keys you change; every key you leave out keeps its default.

With `--data-dir <DIR>` and no `--config`, pancetta searches only `DIR` for
those four file names. It does not merge the system directories,
`~/.pancetta` or `~/.config/pancetta`, so a second
station never picks up the first station's config. `PANCETTA_*`
environment overrides still apply. With both `--config <path>` and
`--data-dir <DIR>`, pancetta reads the `--config` file, and `DIR` holds
everything else (logbook, logs, keys, upload queue). `--data-dir` is a
global flag, so it works before or after a subcommand. A leading `~`
expands to your home directory even when the shell does not expand it,
and a relative path is resolved against the current directory. See
[Running a second station](#running-a-second-station).

---

## Minimum viable config

The fields you must set for Pancetta to do anything useful:

```toml
[station]
callsign = "YOURCALL"        # Your FCC/ITU-issued callsign
grid_square = "FN42"         # 4-character Maidenhead grid

[audio]
input_device = "USB Audio CODEC"
output_device = "USB Audio CODEC"

[rig.interface]
enabled = true
port = "/dev/tty.usbserial-A1"
baud_rate = 38400

[rig]
model = "FTdx10"
```

That's enough to decode and work stations manually. Hands-off operation
additionally needs `[autonomous] enabled = true` (see below).

---

## `[station]` — your identity

| Key | Type | Default | Notes |
|---|---|---|---|
| `callsign` | string | `"N0CALL"` | The license under which Pancetta will TX. **Required.** |
| `grid_square` | string | `"AA00aa"` | Your Maidenhead grid (4 or 6 chars). Used in `CQ` and grid-report exchanges. |
| `power_watts` | integer | `100` | Reported in spots; not used for actual rig power level. |
| `qth` | string | `"Unknown"` | Free-text location label, surfaced in the TUI. |
| `dxcc_entity` | integer | `291` | DXCC entity number (e.g. 291 = United States). Not used for needed or ATNO: pancetta takes your home entity from `callsign`. |
| `itu_zone` | integer | `8` | Used by some contest exchanges. |
| `cq_zone` | integer | `5` | Same. |
| `operator_name` | string | absent | Your name (optional, for log export). |
| `my_sig` | string | absent | Your own special-activity programme, written as ADIF `MY_SIG` on every logged QSO (for example `"POTA"` or `"SOTA"`). Empty or blank writes nothing. At most 32 printable ASCII characters, no `<` or `>`. Restart required. |
| `my_sig_info` | string | absent | Your own reference in that programme, written as ADIF `MY_SIG_INFO` (for example `"K-1234"` or `"W2/WE-003"`). Empty or blank writes nothing. At most 64 printable ASCII characters, no `<` or `>`. Restart required. |
| `tx_late_max_ms` | integer | `3000` | Hard cap on elapsed slot time at keying: a frame that would key past it is dropped at the final pre-PTT gate, never keyed undecodably. The queue-time same-slot acceptance reserves the unconditional coalesce window + safety margin below the cap — at the default, a request within roughly the first 1.7s of the slot still keys the current slot; later arrivals defer 30s to the next opposite-parity slot. A multi-TX bundle the worker receives already assembled skips that coalesce wait, so it reserves only the 0.5s margin and still keys the current slot if it arrives within roughly the first 2.5s at the default. 3s keeps both the middle and end Costas sync arrays and 49 of 58 data symbols (147 coded bits vs the 91 information bits LDPC needs) on the air. |
| `tx_self_parity` | string | `"auto"` | When calling CQ (no DX heard), pick TX slot parity by this rule. `"auto"` picks whichever next slot is closer; `"even"` / `"odd"` lock to the named parity. |
| `ptt_lead_ms` | integer | `80` | PTT engage lead time before the slot boundary. Drop to 50ms for fast solid-state keying; bump up to 150–200ms for slow mechanical relays. |

---

## `[audio]` — the link to the radio

| Key | Type | Default | Notes |
|---|---|---|---|
| `input_device` | string | `"default"` | Exact cpal device name. Run `pancetta test-audio --list` to enumerate. |
| `output_device` | string | `"default"` | Same. Most ham USB CODECs present input and output under the same name. |
| `sample_rate` | integer | `48000` | Capture rate in Hz: 48000, 96000 or 192000. Pancetta does not resample received audio. It divides the capture rate down to FT8's 12 kHz by a whole number (4, 8 or 16), so the rate must be a whole multiple of 12000 Hz. Any other value, such as 44100 or 22050, fails `pancetta config --validate`, startup and `pancetta doctor`. `decimation_antialias_filter` applies only at 48000, and raw 48 kHz capture needs 48000. |
| `buffer_size` | integer | `512` | cpal frame size. 512 trades latency for stability. |
| `input_channels` | integer | `2` | Most CODECs are 2-channel; Pancetta downmixes to mono. |
| `output_channels` | integer | `2` | TX path will write mono into both channels. |
| `decimation_antialias_filter` | boolean | `false` | Enable the unity-gain FIR anti-alias filter for 48 kHz to 12 kHz receive decimation. Set false to use the original subsampler. Restart required. Other supported input rates retain their existing path. The shipped default is false until station recordings show a strictly larger merged decode count with the filter ([PAN-320](measurements/PAN-320-decimation.md)). |

Nothing in the station reads the `[audio.processing]` block (bandwidth,
compression, equalizer); its keys have no effect. See `defaults.toml` for
the full key list.

The obsolete `[audio.agc]` section is ignored. Loading a legacy config
returns one warning for the section: "The [audio.agc] automatic-gain setting
no longer exists and has no effect. Remove this section from your config."
Fresh generated configs omit it. This setting never applied automatic gain.

Removed settings (PAN-410, PAN-524, PAN-624): old config files still load, but report one
warning listing all settings that no longer exist. For example:
`1 setting in your config no longer exists and has no effect. Remove it: audio.bit_depth`.
Delete the listed lines. PAN-524 removed 24 more settings that nothing read.
They had passed the unused-key check only because a code word shared their
name. An old file that sets them still loads and lists them in the same
warning. PAN-624 removed `audio.processing.bandwidth.filter_type`.

`[audio.levels].input_gain_db` applies a fixed gain at the resampler
input. Negative values attenuate; useful when a hot CODEC saturates the
ADC even with the rig's audio output turned all the way down.

`[audio.levels].output_gain_db` controls transmitted audio drive relative to
the former fixed level of 0.5 full scale. It defaults to 0 dB and remains the
station-wide value when automatic drive is disabled. F7/F8 change drive in
1 dB steps and select Manual for the current band when automatic drive is on.
F9 toggles Auto and Manual for that band. `output_gain_floor_db` defaults to
-20 dB and may be set between -20 dB and the ceiling.
`output_gain_ceiling_db` defaults to 0 dB and may be
set from -20 to +5 dB. A positive ceiling reserves headroom for FT audio
(single frames and bundles, both normalized to a 0.95 peak) before the
selected multiplier, so the ceiling peaks at -1 dBFS and FT transmissions at
0 dB are quieter than the original baseline in that mode; Tune is not
reserved. A finite legacy gain outside the selectable
range starts at the nearest bound with a warning. Invalid or non-finite
ceilings and non-finite gain values fail config validation.

`[audio.auto_drive]` enables per-band automatic drive by default. Its defaults
are `enabled = true`, `alc_onset = 0.10`, `step_up_db = 0.5`,
`step_down_db = 2.0`, and `start_db = -6.0`. A band without learned drive
starts at the bounded `start_db`. Valid ALC below the onset permits a slow
increase; confirmed ALC above `[rig.power_control.protection].max_alc` backs
drive off. Values between onset and limit hold drive. `alc_onset` must be below
the effective ALC limit while automatic drive is enabled. All numeric settings
must be finite, and step magnitudes must be positive. Config edits apply at
restart. A rig without ALC readback cannot train automatic drive.

### `[audio.recording]` — save decode windows as WAV (off by default)

Pancetta can save every live decode window it hands the decoder as a WAV
file, for offline decoder validation and corpus building. Recording is off
unless you turn it on:

```toml
[audio.recording]
auto_record = true
directory = "~/.pancetta/recordings"
```

| Key | Type | Default | Notes |
|---|---|---|---|
| `auto_record` | bool | `false` | `true` writes one WAV per live decode window. |
| `directory` | string | `""` | Where recordings go. Omitted or empty uses `<data-dir>/recordings` (`~/.pancetta/recordings` by default). Pancetta creates the directory if needed and expands a leading `~` to your home directory (`~user` is not expanded). |
| `raw_capture_minutes` | integer | `0` | Minutes of raw 48 kHz capture after each start, one WAV per FT8 slot, into `raw48/` inside `directory`. `0` is off. Needs `auto_record = true` and `[audio] sample_rate = 48000`. |

- Each file is a 12 kHz, mono, 16-bit WAV of one decode window (about
  300 KB for FT8), named `ft8_<UTC date>_<time>[_<band>].wav`. Windows of
  digital silence (rig off or unplugged) are skipped. A full day of FT8 is
  about 1.7 GB.
- A window is written as `ft8_….wav.part` and renamed to its `.wav` name
  only when complete, so a reader of the folder never sees a half-written
  recording. Pancetta deletes leftover `ft8_*.wav.part` files at start.
  Tools that read the folder should match `*.wav`.
- The directory is capped at 10 GB of top-level `*.wav` files. Past that,
  the oldest recording (by filename) is deleted for each new one.
- With recording on, pancetta also saves the first 90 s of raw capture once
  per start as `raw_48khz_diagnostic.wav` (about 17 MB) in the same directory,
  whatever `raw_capture_minutes` says.
- `--replay` and `--no-audio` runs never record, whatever this says.
- Changes take effect after a restart.
- The startup log says which way it went: `WAV recording enabled: dir=…`
  or `WAV recording disabled -- set audio.recording.auto_record = true …`.

**Station decoder corpus.** The corpus offload job (magazzino
`clients/pancetta-wav-offload.sh`) and the decoder research tools
(`curate --source-dir ~/.pancetta/recordings`, see docs/RUNBOOK.md) read
`~/.pancetta/recordings`. A station using the default data directory only
needs `auto_record = true`. With a custom data directory, point the tools
at that station's recordings or set `directory` explicitly as shown above.

**Raw 48 kHz capture.** For decimation studies, pancetta can also keep the
raw capture stream, before it is decimated to 12 kHz, for a set time after
each start:

```toml
[audio.recording]
auto_record = true
raw_capture_minutes = 30
```

- For `raw_capture_minutes` after each start, pancetta writes one WAV per
  FT8 slot into `raw48/` inside `directory`. Each file holds 15 s of the
  capture stream: 48 kHz, 16-bit, `[audio] input_channels` channels. That
  is 2,880,044 bytes in stereo (the FTdx10 default) and 1,440,044 in mono,
  so `[audio.recording] raw_capture_minutes = 30` is 120 files, about 346 MB
  in stereo.
- Sample 0 of a file is 0.5 s before the slot boundary (1.0 s with
  `[decoder] extended_capture_window_enabled`), the same lead the live
  decode window uses, so a slot's decode window is a prefix of its raw file.
- Files are named `raw48_<UTC date>_<UTC slot boundary>[_<band>][_tx].wav`,
  for example `raw48_20261110_122645_20m_tx.wav`. The time is the slot
  boundary, so its seconds are always 00, 15, 30 or 45. An unknown dial drops
  the band, as the 12 kHz files do.
- The 12 kHz decode-window files are named with the time the window was
  cut, 12.5 to 14 s after the slot boundary. So slot `122630` pairs with
  `ft8_..._122643_...`.
- `_tx` means one of pancetta's own TX-worker key-downs (a normal, multi-stream
  or tune transmission) overlapped the file's 15 s span. Manual PTT from the
  TUI, front-panel TX and other programs' TX are not marked.
- A slot is skipped when it is digital silence, when the dial, the mode or
  the receive gain changes during it, or when audio goes missing for more than
  250 ms (a shorter gap is not detected). The first, partial slot after start
  is skipped too.
- Raw capture records FT8 slots only. While FT4 or FT2 is active it pauses
  (`Raw 48 kHz capture paused: FT4 is active …`) and resumes when FT8 returns.
- `raw48/` has its own cap of 2 GB of top-level `*.wav` files (about 745
  stereo files, or 186 minutes). When the next file would pass it, raw
  capture stops for this run and logs `Raw 48 kHz capture stopped: … holds
  … MB and the next file would pass the 2.0 GB cap. Decode-window recording
  continues.` A later start finds the folder still full and stops again at
  its first slot, until you delete files. Pancetta never deletes anything in
  `raw48/`.
- `raw48/` does not count toward the 10 GB decode-window cap, and the corpus
  offload and decoder tools skip it, because they read only top-level files.
- It needs `[audio] sample_rate = 48000`. Any other rate logs
  `Raw 48 kHz capture off -- [audio] sample_rate is … Hz …` and writes no raw
  files. With recording off (`auto_record` unset, `--replay`, `--no-audio`)
  the key is ignored, with a log line saying so.
- File I/O runs on its own thread. If the disk falls about 30 s behind, a
  slot is dropped with a warning; decoding and transmitting are never delayed.
- Changes take effect after a restart. A component restart inside the
  same run does not extend the capture.
- The startup log says `Raw 48 kHz capture enabled: dir=…, length=30 min
  (until 12:56:19 UTC), …`. At the end it says `Raw 48 kHz capture finished:
  raw_capture_minutes = 30 ended at 12:56:19 UTC` and then `Raw 48 kHz capture
  wrote N files (… MB) to …`.

---

## `[rig]` — CAT control

```toml
[rig]
model = "FTdx10"            # Hamlib model name or numeric ID; see below

[rig.interface]
enabled = true              # false → mock rig, no real PTT or freq readback
port = "/dev/tty.usbserial-A1"
baud_rate = 38400
```

| Key | Type | Default | Notes |
|---|---|---|---|
| `model` | string | `"Generic"` | A model name from the bundled Hamlib 4.5.5 catalog (`"IC-7300"`, `"KX3"`, ...) or a numeric Hamlib model ID (`"1045"`). Case, hyphens and spaces are ignored; ambiguous names require the numeric ID; for an all-digit model name include the manufacturer (`"Barrett 950"`). Unknown, malformed or ambiguous values fail validation with the closest matches and numeric-ID hint. Empty and `"Generic"` stay placeholders (no model check). See [SUPPORTED_RIGS.md](SUPPORTED_RIGS.md). |
| `interface.enabled` | bool | `false` | Master switch. When false, all CAT calls go to a mock rig and TX is muted: rig control is off, so there is no PTT and no transmit audio (the `RigControlOff` mute, PAN-617), and the readiness strip reads `RX ONLY`. Only `PANCETTA_MOCK_RIG=1` or `--test-tx` still transmit on the mock rig, and `rig.ptt.method = "vox"` transmits through an audio-keyed interface with the dial set by hand (PAN-618, below). `rig.ptt.method` is checked only while it is true. Restart-required. |
| `interface.port` | string | `"/dev/ttyUSB0"` | Serial device path. `/dev/tty.*` (macOS), `/dev/ttyUSB*` (Linux), `COM<N>` (Windows). `host:port` is also accepted (rigctld network rig syntax). |
| `interface.baud_rate` | integer | `9600` | Must match the rig's CAT port setting. |

`rig.model` resolution is offline: Pancetta matches against a Hamlib 4.5.5
model list vendored in this repository, not against your installed Hamlib.
`rigctl -l` lists the models your installed Hamlib supports; a numeric ID
also works for models newer than the bundled catalog. Names must be spelled
as `rigctl -l` prints them (spaces included); the match itself ignores case,
hyphens and spaces.

### Optional rig data mode

`rig.mode` selects the station's FT8/FT4/FT2 waveform protocol. The separate
`rig.data_mode` selects an exact Hamlib CAT mode. Both new settings are off by
default. To opt in:

```toml
[rig]
model = "FTdx10"
mode = "FT8"
data_mode = "PKTUSB"
data_passband_hz = 3000
```

| Key | Type | Default | Notes |
|---|---|---|---|
| `data_mode` | string | absent | `PKTUSB`, `PKTLSB`, `USB`, or `LSB`, case-insensitive. Empty strings, whitespace and other CAT tokens are rejected. |
| `data_passband_hz` | integer | absent | 0 through 2147483647. Absent or 0 asks Hamlib for the rig's default width; positive widths are sent unchanged. Requires `data_mode`. |

When `rig.data_mode` is set, Pancetta applies that CAT mode on connection and
after commanded frequency or split changes. TX stays inhibited until the mode
is applied. Omit it to keep manual rig-mode control. Restart after changing
these settings. CAT-disabled simulation does not require mode confirmation.

For split operation, the receive and effective transmit VFO must both accept
the mode, and the receive VFO must be restored before TX becomes ready. If the
rig cannot establish its split state, TX remains inhibited until reconciliation
succeeds or a commanded simplex transition establishes it. A failed mode write
or reconnect blocks TX; successful retry restores mode readiness without
changing the operator's TX policy. PTT-off remains available while blocked.
Mode is applied on connection and Pancetta-commanded retunes, not continuously
after front-panel changes. Unsupported rig modes remain blocked rather than
falling back to a different CAT token. Hardware qualification is pending.

Config layering preserves an optional value when a higher layer omits it. A
supplied value replaces it. Remove the setting from the layer that defines it
to disable automatic mode control.

> **Network mode:** setting environment variable `RIGCTLD_HOST` to a
> non-loopback address tells Pancetta to talk to a remote `rigctld`.
> The TCP port is unauthenticated; if you do this on anything other
> than a trusted LAN, anyone who can reach the port can drive your rig.

### `[rig.ptt]` — how a transmission keys the rig

| Key | Type | Default | Notes |
|---|---|---|---|
| `method` | string | `"none"` | `"none"` and `"cat"` key through rigctld (`T 1`/`T 0`). `"serial_rts"` (or `"serial-rts"`) on a port other than `[rig.interface].port` asserts RTS on `device` itself. `"serial_rts"` on the CAT port, `"serial_dtr"` (or `"serial-dtr"`) and `"cm108"` are keyed by the rigctld pancetta starts, with `-P RTS`, `-P DTR` or `-P CM108` and `-p` naming `device`; when a rigctld pancetta did not start is already listening, TX refuses to key and the start says why. `"vox"` sends no PTT command anywhere: the interface keys on the TX audio itself (PAN-618, Experimental; see below). With `[rig.interface].enabled = true`, `"serial"`, `"parallel"`, `"usb"`, `"sound_card"` and `"network"` fail validation as not implemented. Restart to apply. |
| `device` | string | absent | The PTT line's device, required by `"serial_rts"`, `"serial_dtr"` and `"cm108"`. A serial port for the first two (it may be `[rig.interface].port`); the CM108 HID device for `"cm108"`, for example `/dev/hidraw0`, which must not be the CAT port. |
| `polarity` | string | `"positive"` | The line is raised to transmit; `"negative"` is refused for `"serial_rts"`, `"serial_dtr"` and `"cm108"`. |

Under `"cm108"`, Hamlib keys GPIO3 of the CM108, its default `ptt_bitnum`.
On Linux, `/dev/hidraw*` is usually readable by root only, so rigctld needs a
udev rule such as
`SUBSYSTEM=="hidraw", ATTRS{idVendor}=="0d8c", MODE="0660", GROUP="plugdev"`.
For these three managed PTT routes, a CAT redial keys again while the managed
rigctld is running. After it exits, a redial can still unkey the rig; restart
pancetta to key again.

Linux can raise DTR and RTS briefly when rigctld opens a serial PTT port.
The effect on a transmitter still needs a hardware check.

#### Audio keying (VOX), PAN-618

`method = "vox"` is for an interface that keys the radio when it hears audio
(VOX, SignaLink-class interfaces, DATA VOX). The TX audio is the only keying
mechanism: Pancetta sends no `T 1` or `T 0` to rigctld, drives no serial or
CM108 line, and needs no `device`. It is Experimental: no VOX interface has
been tested.

```toml
[rig.interface]
enabled = false   # or true: CAT then sets frequency and split only

[rig.ptt]
method = "vox"
```

- **CAT off** (`[rig.interface] enabled = false`): explicit `"vox"` is the
  opt-in that lifts the rig-control-off mute (I18), except under `--replay`.
  Pancetta cannot read the dial, so set it by hand: tune the radio, then
  press Shift+F and enter the same dial in MHz (for example `14.074`). The
  band-plan gate checks that dial plus the audio offset before each
  transmission. `pancetta doctor` reports
  `[PASS] rig / rigctld  keys on audio (VOX); dial set by hand`.
- **CAT on**: rigctld still reads and sets frequency, split and the optional
  data mode, and reads the meters. It is never asked to key or unkey.

Shift+Q disables TX and the next output callback is silent: the halt bumps a
station-wide generation that the VOX output ring checks before it plays a
sample, so silence does not wait on the TX worker. Audio queued before the
halt never plays, even after TX is re-enabled. The gate follows the PTT method
Hamlib installs, including changes made in the Rig Config picker. The radio's
own VOX hang time is outside that bound. The manual
`p` key refuses while idle. `pancetta test-rig --ptt` checks the CAT link and
frequency, then reports `PTT test: skipped (the interface keys on audio)`.
VOX hang time, VOX gain and threshold, and audio level are not managed.

### `[rig.receive_overload_guard]` receive overload protection

```toml
[rig.receive_overload_guard]
enabled = true  # default false; restart required
```

This opt-in guard applies only to live FT8 receive audio with a connected rig.
Omitting the table, using an empty table, or setting `enabled = false` disables
both automatic ATT writes and the feature's capability probes. `enabled` must
be a TOML boolean. Existing audio-level configuration is unchanged.

Three consecutive eligible receive windows with raw 12 kHz sample peaks at or
above -1 dBFS request one higher supported attenuator setting at the next safe
receive capture boundary. The peak is measured before software gain. The normal
0.25 to 0.28 full-scale reference is below the trigger. Three consecutive windows
strictly below -6 dBFS cancel a pending step. A confirmed step requires three new
hot windows before another step. Silence counts as cool audio; incomplete,
nonfinite, stale, mixed-gain or TX-contaminated windows cannot advance a streak.
Retunes, mode changes, audio gaps and reconnects clear pending work.
While receiving, the guard reads the rig's PTT every 500 ms. A window in which
the rig was keyed outside Pancetta (front-panel MOX or another CAT client) does
not count as receive and discards earlier pending work, and a window with more
than 2 s without an Off reading is invalid. A key shorter than about one poll
interval can go unseen. If PTT cannot be read, the guard warns once and counts
no receive windows until a read succeeds.

The guard discovers discrete integer-dB ATT settings from Hamlib. It reads the
current setting at execution time and selects the smallest supported setting
above it. There is no model-specific fallback and no configurable step list.
Discovery failure disables automatic attenuation for that connection. An already
maximum setting produces a warning without a write. Replay, WAV input, no-audio
and FT4/FT2 operation do not generate automatic changes.

Gain changes reserve the radio before CAT I/O. All PTT-on paths refuse while a
change is in progress or unconfirmed; PTT-off remains available. ATT changes
require confirmed receive state, including acknowledgement of queued unkey
commands. Missed capture boundaries are skipped. A command failure or mismatching
readback stops automatic writes and inhibits TX until reconnection confirms PTT
off and a stable ATT setting. Closing a timed-out socket cannot cancel a command
the hardware already received.

Diagnostics and headless logs use the target `rig.rx_overload`. A successful
notice is emitted only after acknowledgement and matching readback, for example:

```text
Receive overload on 40m: peak -0.5 dBFS; attenuator increased from 0 dB to 6 dB.
```

Unavailable, maximum and failure warnings are retained in Diagnostics without
per-window logging. The readiness blocker is `receive gain change is in progress
or unconfirmed`. The guard never restores attenuation, even after cool audio,
disabling the feature or restarting. The operator or a per-band preset owns
resetting it. It does not change PREAMP, RF gain, AGC or audio output gain.

Hardware qualification is pending, including FTdx10 supported-step discovery,
ATT acknowledgement/readback, physical overload response, TX deferral and
settling time. Container tests do not establish on-air qualification. Before
station use, with TX disabled, compare discovered ATT steps with the rig manual
and use a controlled source to check a three-window trip and cool-window hold.
Use the station's approved procedure for any later on-air checks.

### `[rig.receive_gain_presets]` — per-band preamp and attenuator

```toml
[rig.receive_gain_presets."10m"]
preamp_db = 10        # dB; FTdx10: 0 = IPO, 10 = AMP1, 20 = AMP2 (hamlib PREAMP)
attenuator_db = 6     # dB; FTdx10: 0/6/12/18 (hamlib ATT)

[rig.receive_gain_presets."40m"]
preamp_db = 0
attenuator_db = 12
```

| Key | Type | Default | Notes |
|---|---|---|---|
| `"<band>"` | table | absent | Canonical band names: `160m`, `80m`, `60m`, `40m`, `30m`, `20m`, `17m`, `15m`, `12m`, `10m`, `6m`, `2m`, `70cm`. Unknown keys fail validation. |
| `preamp_db` | integer | required | Nonnegative hamlib `PREAMP` value in dB. FTdx10: 0 = IPO, 10 = AMP1, 20 = AMP2. |
| `attenuator_db` | integer | required | Nonnegative hamlib `ATT` value in dB. FTdx10: 0/6/12/18. |

Pancetta applies a saved preset after a successful commanded band change,
including automatic band hopping. An absent preset leaves both controls
untouched. Startup and front-panel band changes do not apply presets. RF gain
stays manual. Unsupported rig levels produce a warning without undoing the retune.

Press `G` in the main TUI to read the live rig gain and save it for the current
band. The status line reports success or failure. Saving requires a TOML config
file. With `--headless`, hand-edit the table instead. Presets survive restart;
new saves also take effect on the next band change without restarting.

Omitting this table or specifying an empty table means no presets. In layered
configuration, a layer that mentions this table replaces the entire lower
layer's map; an absent table keeps it. Both fields are required in each entry,
and negative values fail validation at config load.

### `[rig.power_control.protection]`: SWR protection

```toml
[rig.power_control.protection]
swr_protection = true   # default true; needs CAT rig control ([rig.interface].enabled = true)
max_swr = 3.0           # default 3.0; halt when readings stay above this; must be a number above 1.0
swr_trip_delay_ms = 5000 # default 5000; how long SWR must stay high before TX halts; 0 to 30000
alc_overdrive_warning = true  # default true; warn (never block TX) when ALC stays above max_alc
max_alc = 0.5                 # default 0.5, uncalibrated; must be above 0.0 and below 1.0
```

| Key | Type | Default | Notes |
|---|---|---|---|
| `swr_protection` | bool | `true` | Halts all TX when the rig reports SWR above `max_swr` while keyed (any PTT path, manual PTT included): aborts the frame, PTT off, autonomous off, active QSOs cancelled, TX policy Disabled. Needs CAT rig control. Independent of `[rig.power_control].enabled`. |
| `max_swr` | float | `3.0` | Trip when readings are above this (strictly). Must be a number above 1.0 while `swr_protection` is on, or the config fails to load. |
| `swr_trip_delay_ms` | int | `5000` | How much keyed time with SWR above `max_swr` halts TX, so an antenna tuner can settle after key-down. Keyed high time adds up across transmissions, so short frames (FT4, FT2) still trip; unkeyed time never counts. A reading at or below the limit resets it, and so does a gap of more than 2 minutes without a high reading. `0` trips on the first high reading. Must be 0 to 30000. |
| `alc_overdrive_warning` | bool | `true` | Warn-only: never blocks, delays or halts TX. Raises one sticky warning to reduce audio drive when two consecutive ALC readings in one transmission are above `max_alc`, at most once per transmission. Needs CAT rig control and a rig that reports ALC. |
| `max_alc` | float | `0.5` | ALC limit on Hamlib's 0..1 ALC scale; a reading above it (strictly) counts as overdriven. Must be a number above 0.0 and below 1.0 while `alc_overdrive_warning` is on, or the config fails to load. Uncalibrated: on the FTdx10, Hamlib maps the raw ALC meter 0..64 onto 0..1. |

`[rig.power_control].enabled` (default false) controls rig power setting
only. SWR protection does not depend on it.

While the rig is keyed, pancetta reads its SWR meter every poll tick. When
readings stay above `max_swr` for `swr_trip_delay_ms`, pancetta halts the
station the same way Shift+Q does. The
readiness strip shows `■ RX ONLY` and an alert such as
`⚠ High SWR 4.20:1 (limit 3:1): TX halted. Check the antenna, then press g to re-enable TX`,
and Shift+D keeps an entry under `rig.swr`. To recover, fix the antenna,
press `g` to re-enable TX and `a` to resume autonomous. With `--headless`
there are no keys: the trip is logged at `error` (target `rig.swr`) and the
station stays RX-only until pancetta restarts.

A rig that cannot report SWR keeps transmitting; pancetta warns once and
never blocks TX for it. The strip shows one of:

- `⚠ SWR protection is unavailable on this rig (it does not report SWR over CAT)`
  when the startup check finds the rig has no SWR reading over CAT.
- `⚠ SWR protection is unavailable on this rig (no SWR reading during the last transmission)`
  when a transmission of at least 2 s brought no valid reading.

Headless, the same text is logged at `warn` (target `rig.swr`). Set
`swr_protection = false` to silence it. With rig control off (mock rig) no
such alert appears.

While the rig is keyed, pancetta also reads its forward-power and ALC meters
on the same poll tick, twice a second. The Shift+S station health panel shows
them in a `TX meter:` row under `Rig:`, for example
`TX meter: 48 W, ALC 0.12 (limit 0.50)`. Forward power is in watts when the
rig reports `RFPOWER_METER_WATTS`, otherwise a percent of maximum power from
`RFPOWER_METER`. A meter the rig does not report shows `n/a`, and a rig that
reports neither shows `TX meter: this rig does not report power or ALC over CAT`.
Neither case blocks TX. When not keyed the row reads
`TX meter: shown while transmitting`.

When two consecutive ALC readings in one transmission are above `max_alc`,
the readiness strip shows
`⚠ ALC overdrive: reduce audio drive (ALC above 0.50 while transmitting)`
until `!` acknowledges it; a repeat while unacknowledged counts up (`×2`).
Shift+D keeps the readings under `rig.alc`. Headless, the same detail is
logged at `warn` (target `rig.alc`). TX continues either way: lower the
computer's sound-card output level or the rig's USB/DATA input level until
ALC stays at or below the limit. Set `alc_overdrive_warning = false` to turn
the warning off; the readings still show.

Readings of 0, or anything else below 1.0, are ignored rather than treated
as a perfect match. A bad `max_swr` stops config validation:

```text
Error: Invalid configuration value: power_control.protection.max_swr = 0.5 (must be a number above 1.0 while swr_protection = true)
```

A bad `max_alc` stops it the same way:

```text
Error: Invalid configuration value: power_control.protection.max_alc = 1.5 (must be a number above 0.0 and below 1.0 while alc_overdrive_warning = true)
```

Changes apply on restart.

### `[rig.frequency.limits]` — remote retune dial bounds (PAN-613)

```toml
[rig.frequency.limits]
min_frequency = 1800000    # lowest remote dial, Hz; default 1.8 MHz
max_frequency = 440000000  # highest remote dial, Hz; default 440 MHz
```

Station-agent `setFrequency` and split-enabling `setSplit` refuse whole-hertz dials outside this inclusive range. The minimum must be below the maximum. Widen it for 2200 m, 630 m or 23 cm remote operation. The local TUI and autonomous band scheduler do not use these bounds. Changes apply on restart.

### `[rig.frequency.band_plan]` — amateur band privileges (TX gate + edge warning)

```toml
[rig.frequency.band_plan]
region = 2            # ITU/IARU region 1, 2 or 3 (2 = Americas; default 2)
edge_warnings = true  # master switch: the band-plan TX gate AND the TUI edge
                      # warning. false disables BOTH — the operator's opt-out
                      # (e.g. a CW/SSB station parked outside the FT8 tables).
                      # Default true.

[rig.frequency.band_plan.custom_bands]   # optional per-band override, keyed by Band::Display
"40m" = { name = "40m", ranges = [{ start = 7_000_000, end = 7_200_000, modes = [] }], default_mode = "FT8", band_type = "HF" }
# e.g. a national allocation narrower than the IARU region table
```

| Key | Type | Default | Notes |
|---|---|---|---|
| `region` | integer | `2` | Selects the IARU region tables (1, 2 or 3; they diverge on 40/60/80 m, 2 m, 70 cm). An invalid number falls back to the global table — never panics. |
| `edge_warnings` | bool | `true` | Master switch for both the hard TX refusal and the TUI's manual-frequency-entry warning. `false` disables both: nothing is refused, nothing warns. |
| `custom_bands."<band>"` | table | — | Overrides the region table for that band (in-band iff the RF falls within ANY of the entry's `ranges`, OR across ranges). Applies to frequencies the band table resolves to that band — the escape hatch for a national allocation narrower than your region's default. The TUI's entry warning checks one frequency (OR across ranges); a transmission must fit entirely inside ONE of the entry's `ranges` (PAN-208), so a frame straddling the gap between two ranges is refused before PTT. |

Since PAN-118 the band plan is enforced, not just displayed: every path that
asserts PTT (scheduled FT8 transmissions and multi-TX bundle items, F4 tune,
manual Shift+T PTT, remote-originated frames) is **refused before keying**
whenever the absolute TX RF it would transmit on — the effective dial (split
TX dial when split is active, else the RX dial) plus the frame's audio
offset — falls outside the plan, with a `TX blocked (TX frequency … Hz is
outside the configured amateur band plan)` diagnostic. A multi-TX bundle
drops only its out-of-privilege items; in-privilege siblings still key. The
check is skipped while the dial is not yet known (mock rig / CAT-disabled
modes). Edits take effect on restart (the band plan is not among the
[live-applied settings](#hot-reload)).

---

## `[autonomous]` — the brain

```toml
[autonomous]
enabled = false            # Master enable. Off by default; opt-in to TX.
unattended_policy = "off" # "off" or "respond_only"; requires restart
slot_parity = "auto"       # "even", "odd", or "auto"
cq_after_idle_cycles = 10  # Idle TX cycles before calling CQ (~150 s at 10)
cq_no_response_switch_after = 4 # Consecutive no-response self-CQs before switching TX frequency (Auto mode only)
qso_stall_switch_after = 4 # Consecutive stalled mid-QSO cycles before switching/reverting TX offset (Auto mode only)
hold_when_busy = false     # Hold a manual call's repeats while the DX works someone else (restart required)
max_concurrent_qsos = 1    # Cap on simultaneous in-flight QSOs
tx_offset_hz = 1500.0      # Preferred TX audio offset (100–3000 Hz)
min_dx_score = 0.3         # Minimum DX score (0–1) to answer a CQ
min_multi_slot_score = 0.7 # Higher bar (0–1) for opening a 2nd+ concurrent QSO
cq_direction = ""          # Directed CQ text ("DX", "NA", …); empty = general CQ
dry_run = false            # Log autonomous TX decisions without keying the rig
recent_failure_window_secs = 1800 # Seconds after the latest failed QSO; 0 disables; restart required
```

| Key | Type | Default | Notes |
|---|---|---|---|
| `enabled` | bool | `false` | When false, the autonomous engine never initiates TX. |
| `recent_failure_window_secs` | integer | `1800` | Nonnegative seconds since the latest failed QSO. Recent only while elapsed time is strictly less than this window; expires at the boundary. `0` disables the penalty. Requires restart. |
| `unattended_policy` | enum | `"off"` | `off` requires recent console activity to open an automatic reply to a direct caller. `respond_only` permits that reply without console activity. Autonomous CQ and calls to stations advertising CQ still require presence. Requires restart. |
| `slot_parity` | enum | `"auto"` | Slots alternate even/odd at the active mode's slot length (FT8 15 s, FT4 7.5 s); `auto` picks per conditions. |
| `cq_after_idle_cycles` | integer | `10` | TX cycles with nothing to do before calling CQ. Must be ≥ 1. |
| `cq_no_response_switch_after` | integer | `4` | Consecutive self-CQs with zero responses before switching TX frequency. Auto mode only (Hold mode tracks but never acts). Must be ≥ 1. |
| `qso_stall_switch_after` | integer | `4` | Consecutive stalled mid-QSO cycles before switching/reverting the QSO's TX offset. Auto mode only. Threaded into `pancetta_qso::QsoManagerConfig::TimeoutConfig::qso_stall_switch_after` by the coordinator. Must be ≥ 1. |
| `hold_when_busy` | bool | `false` | Hold repeat calls of a manual call while the DX is in a report exchange with another station. Resumes when the DX sends RR73, RRR, 73, RR or CQ, or after 90 s with no busy decode. Applies with autonomous mode off. Never applies to Hound calls. Never raises the call limit or extends the 5-minute call watchdog. The opening call and a call already handed to the transmitter still go out. Requires restart. |
| `max_concurrent_qsos` | integer | `1` | Simultaneous active QSOs (multi-stream TX). Also caps manual opens (PAN-78): a new manual call, caller reply, Hound engage or CQ is refused while this many QSOs are active (Fox mode uses `[fox].max_streams`). Must be ≥ 1. |
| `tx_offset_hz` | float | `1500.0` | Validated to 100–3000 Hz. |
| `min_dx_score` | float | `0.3` | 0.0–1.0. Decoded CQs scoring below this are not answered. |
| `min_multi_slot_score` | float | `0.7` | 0.0–1.0. Applies only to second-and-later concurrent QSOs. |
| `cq_direction` | string | `""` | Directed CQ modifier for autonomous CQs (`CQ DX <call> <grid>`). The same rule as the TUI's `Shift+J` prompt: 1 to 4 letters or exactly 3 digits, uppercased. An invalid value posts a warning and calls a plain CQ; it never fails config load. A callsign that cannot carry a modifier (compound, or a four-letter suffix) also calls a plain CQ with a warning. |
| `dry_run` | bool | `false` | Autonomous TransmitRequests are logged, not sent. Manual TX unaffected. |

Presence means a local console keypress within the last 120 seconds. Headless
startup has no presence; remote heartbeats do not refresh it. To permit a new
automatic reply to a decoded transmission addressed to this station without
console activity, opt in and restart:

```toml
[autonomous]
unattended_policy = "respond_only"
```

This setting applies to direct callers even when `autonomous.enabled = false`.
That switch controls the autonomous engine's own openings. Self-CQ and pouncing
on another station's CQ still require presence under either setting. This is
separate from the runtime `TxPolicy::RespondOnly` hotkey state; runtime
`TxPolicy::Disabled` still blocks replies. Existing QSOs can finish after
presence expires, including a response to a CQ already opened while attended.
Explicit manual actions and manual/Fox repeating CQ retain their existing rules.

On upgrade, omitted `unattended_policy` selects `off`. Before PAN-120, new direct
callers could be answered without presence. Select `respond_only` and restart
to retain that behavior. Invalid values fail config loading and list `off` and
`respond_only` as the allowed choices.

The repository's [§97.221(c) analysis](fcc-part97-compliance.md#2-automatically-controlled-digital-station--97221-the-binding-rule)
uses the rationale of responding to a locally or remotely controlled station.
A decoded callsign alone does not prove how the other station is controlled.
The product policy permits only direct-call replies to bypass presence; it
preserves the independent runtime TX policy, duplicate, parity, capacity, and
transmitter safety checks. The setting grants no remote authority or RF safety
exemption.

> **There is no `mode` key.** Earlier revisions of this document described
> `[autonomous_operator]` with `mode = "hunt" / "cq" / "hybrid"`,
> `slot_parity_preference`, and a top-level `[priority_weights]`. Those keys
> never existed in the code and were silently ignored. The real behavior is
> always both: answer scored CQs above `min_dx_score`, and fall back to
> calling CQ after `cq_after_idle_cycles` idle cycles. Startup now warns
> about unknown top-level sections, so a stale config will tell you.

### Local confirmation policy

`[autonomous] needed_means = "unworked"` is the default. It keeps cqdx-first
needed status and the local never-worked fallback. Set `needed_means =
"unconfirmed"` to evaluate need from local confirmations after the logbook has
loaded. It applies even with autonomous disabled and requires a restart.
Unsupported values are errors.

A positive `QSL_RCVD` or `LOTW_QSL_RCVD` of Y or V confirms an entity.
Global need means no confirmation on any band; band need means no confirmation
on that band, across modes. ATNO remains never worked. eQSL alone does not count.
Before the first successful local seed, cqdx and unknown behavior are unchanged.

Use `pancetta import-confirmations lotw-report.adi` for your own LoTW report.
It requires a unique call/band/effective-mode match within 30 UTC minutes and a
positive confirmation with a valid date. It adds no contacts. Conflicting pairs
and ambiguous matches are skipped with diagnostics. It writes a verified backup
and restart rebuild marker before changing the logbook in place. Restart to apply
the changes; no running index or cache is refreshed. For interrupted writes, stop
the station, restore the printed backup to `qsos.adi` and keep the marker for the
next start. Ordinary import undo refuses a block altered by this merge. See
README's LoTW confirmations section for field rules and recovery details.

### `[autonomous.priorities]` — what to prioritize

Each decoded CQ is scored against these weights (each validated to
−1.0…1.0; positive attracts, negative penalizes; the final score is
clamped to 0.0–1.0 and compared against `min_dx_score`).

```toml
[autonomous.priorities]
needed_dxcc            = 0.35
needed_grid            = 0.20
pota_sota              = 0.15
rarity                 = 0.10
signal_strength        = 0.05   # SNR weight — stronger = more likely to complete
duplicate_penalty      = -0.40  # already worked on this band
recent_failure_penalty = -0.15  # recently called, QSO didn't complete
atno_bonus             = 0.15   # extra premium on top of needed_dxcc for an
                                # all-time-new-one; inert unless cqdx.io flags it
```

### Sub-tables you'll rarely touch

- `[autonomous.frequency]` — the `SmartFrequencyAllocator` knobs (center
  bias, DX-proximity window, own-QSO separation, neighbor guard).
- `[autonomous.listen_cycle]` — adaptive forced-listen-slot cadence for
  collision detection.

Defaults for both live in `Config::default()`; see
`pancetta-config/src/autonomous.rs` for every field with doc comments.

### `[autonomous.band_hopping]` — automatic band changes

Off by default. When enabled, the autonomous operator changes band on its
own for three reasons, checked every slot in this order: a UTC plan window
starting (`[[autonomous.band_plan]]`, below), needed activity spotted on
cqdx.io, and the low-activity round-robin over `bands`. A hop never happens
while the rig is keyed, while a QSO partner has answered, or while Fox mode
is on (Shift+X); it waits and is re-evaluated next slot (PAN-447: a band
change you make yourself in Fox mode ends Fox mode, with the status line
`Fox mode OFF — band changed`). Each hop writes one line, naming its trigger, to the
Diagnostics overlay (Shift+D). Every key is restart-required.

| Key | Type | Default | Notes |
|---|---|---|---|
| `enabled` | boolean | `false` | Master switch for every automatic band change, including `[[autonomous.band_plan]]`. |
| `hop_threshold` | integer | `20` | Slots with no decodes before a low-activity hop; also the hop interval (`hop_threshold` slots, 5 min by default) that a needed-activity hop waits before another one. Must be at least 1. |
| `needed_activity` | boolean | `true` | Hop toward a band where cqdx.io spots more needed FT8/FT4 entities (all-time new ones first). Needs cqdx configured; inert without its data. |
| `needed_idle_secs` | integer | `600` | Seconds with no needed caller (a decoded CQ tiered new-DXCC-on-band or better) heard on the current band before a `needed_activity` hop. |
| `grey_line` | boolean | `true` | Within 30 min of local sunrise or sunset (computed from the station grid square), prefer bands below 14 MHz when needed-activity candidates tie, and on a plan window's start pick its first band below 14 MHz. |

`bands` is the ordered list of `[[autonomous.band_hopping.bands]]` entries
(`band_name`, `dial_frequency`, `priority`). Each `dial_frequency` must fall
inside an amateur band.

### `[[autonomous.band_plan]]` — UTC band plan

Optional, empty by default, restart-required, and used only when
`[autonomous.band_hopping]` `enabled = true` (otherwise loading warns that
the plan is not used). Each window names the bands to work during a UTC
time of day:

```toml
[autonomous.band_hopping]
enabled = true            # master switch for every automatic band change
hop_threshold = 20        # silent slots before a low-activity hop; also the hop interval
needed_activity = true    # hop toward needed entities spotted on cqdx.io
needed_idle_secs = 600    # no needed caller heard on this band for this long first
grey_line = true          # near sunrise/sunset prefer bands below 14 MHz on a tie

[[autonomous.band_hopping.bands]]
band_name = "20m"
dial_frequency = 14074000
priority = 1

[[autonomous.band_hopping.bands]]
band_name = "17m"
dial_frequency = 18100000
priority = 2

[[autonomous.band_plan]]
utc = "00:00-06:00"        # start inclusive, end exclusive
bands = ["40m", "80m"]     # preference order

[[autonomous.band_plan]]
utc = "06:00-24:00"
bands = ["20m", "17m"]
```

- `utc` is `HH:MM-HH:MM`, start inclusive and end exclusive. A start later
  than the end wraps midnight (`"22:00-02:00"`); `24:00` is allowed as an
  end (`"18:00-24:00"`, `"00:00-24:00"`). Start and end must differ.
- `bands` is a non-empty list of canonical lowercase band names (`"160m"`
  to `"6m"`), in preference order. Each band needs an FT8 dial frequency or
  a `[[autonomous.band_hopping.bands]]` entry on that band; a configured
  entry's `dial_frequency` wins over the standard FT8 dial.
- Windows are matched in file order, first match wins. Time not covered by
  any window has no plan constraint.
- A window acts on entry only. When UTC enters a window (or at startup
  inside one) and the rig is not on one of its bands, the operator hops to
  the first listed band, or, with `grey_line` on near local sunrise or
  sunset, to the first listed band below 14 MHz (the Diagnostics line then
  ends `grey-line sunrise favours 40m`). A manual QSY inside the window is left alone
  until the next window starts.
- While a window is active, needed-activity and low-activity hops choose
  only among its bands.

This is not `[rig.frequency.band_plan]`, which sets the band edges TX is
allowed within (PAN-118).

### `[duplicate_checking]` — don't call the same station twice

```toml
[duplicate_checking]
enabled = true
time_window_hours = 24
check_frequency = true # Same band, regardless of audio offset or dial movement within that band
```

Duplicate checking blocks autonomous calls to a callsign worked within the rolling window. With `check_frequency = true`, a prior contact blocks another call on the same band, regardless of audio offset. With `check_frequency = false`, a prior contact blocks another call on any band. Manual calls remain an explicit operator choice and bypass this duplicate gate. `enabled = false` disables the gate. A zero-hour window blocks no calls. The window uses the contact's start time and applies equally to memory and the persistent log index. If duplicate checking is enabled and required history cannot be read, autonomous calls are refused until history is available.

---

### `[database]` — QSO-log persistence

```toml
[database]
persist_qso_timeline = false
adif_backup_enabled = true
adif_backup_directory = "backups"
adif_backup_retain_count = 7
```

On live startup, `adif_backup_enabled` makes a byte-exact snapshot of a changed
`qsos.adi` before its writer opens. The default directory is
`~/.pancetta/backups`. Relative directories resolve beside `qsos.adi`;
absolute directories stay unchanged. `~`, `~/` and `~\` expand to the
operator's home. Blank directories and zero retention counts are rejected.
Changes require a restart.

Names use UTC, for example `qsos_adi_20261113_121238_123456.adi`, with a
six-digit numeric suffix on collision. Retention counts only these ADIF
snapshots, independently of SQLite backups and import `.bak` copies.
Unchanged bytes create no copy; reducing retention still prunes old snapshots.
Replay and refused migration create no snapshot. A missing source is skipped.
A busy logbook lock is skipped after one second; other backup failures log a
warning and allow startup to continue. Failed copies never trigger pruning.

`persist_qso_timeline` is off by default. When `true`, a completed or failed QSO's full
state-transition + message timeline (`QsoProgress.state_history` /
`.messages` — every rung the QSO climbed and every frame sent/received)
is persisted so it can be reconstructed offline, keyed by QSO id
(`QsoDatabase::get_qso_timeline`). Completed QSOs also get the real
timeline written into the existing `qsos.progress_data` column; failed
QSOs (which are never logged as contacts) get a row in a separate
`qso_events` table instead. Leave this off unless you're diagnosing why
QSOs are failing — the timeline is unbounded per-QSO JSON that
accumulates for the life of the SQLite index, so enabling it is a
deliberate storage/IO tradeoff, not a default an operator should pay
without asking for it. See `docs/observability-diagnostics-plan.md`
§"Persist the timeline" for the full design rationale.

---

### `[logging]` — attribution comment and N1MM UDP in logged contacts

```toml
[logging]
attribution_comment = false
# n1mm_udp = "127.0.0.1:12060"
```

| Key | Type | Default | Notes |
|-----|------|---------|-------|
| `attribution_comment` | bool | `false` | Append the Pancetta/cqdx software attribution to new ADIF comments. |
| `n1mm_udp` | string | absent | IP address and port that receives one N1MM Logger+ contactinfo datagram per logged QSO. Absent or blank: off. Hostnames are rejected. Never sent under --replay. See [INTEROP.md](INTEROP.md). |

Attribution covers `qsos.adi`, ClubLog/QRZ/eQSL/LoTW uploads, WSJT-X
LoggedADIF and the N1MM contactinfo comment. Operator notes and the HOUND
marker are always preserved. The cqdx.io JSON upload and `pancetta export` do
not add attribution. Existing records are not rewritten. Both settings require
a restart.

---

### `[decode_history]` — WSJT-X style ALL.TXT decode history

```toml
[decode_history]
enabled = true
directory = "history"
retention_months = 12
```

| Key | Type | Default | Notes |
|-----|------|---------|-------|
| `enabled` | bool | `true` | Append every decode and every transmitted frame to a monthly WSJT-X style ALL.TXT file. `false` writes nothing and deletes nothing. Restart required. |
| `directory` | string | `"history"` | A relative path is inside the data directory (`~/.pancetta/history`, or under `--data-dir`). An absolute path is used as is. `~/` means your home directory. Blank is rejected. Restart required. |
| `retention_months` | integer | `12` | At startup, and when a new UTC month begins, delete history files more than this many months older than the current month. `0` keeps every file. Restart required. |

Pancetta appends every decode it shows you, and every frame it transmits,
to one file per UTC month named `YYYY-MM-ALL.TXT`, for example
`~/.pancetta/history/2027-01-ALL.TXT`. The layout is WSJT-X's own
`ALL.TXT` layout, so tools that read WSJT-X's monthly files can read these.
See [INTEROP.md](INTEROP.md#decode-history-file-alltxt) for the columns.

```
270105_123015    14.074 Rx FT8     -7  0.2 1450 CQ DL1ABC JO31
270105_123030    14.074 Tx FT8      0  0.0 1450 DL1ABC K5TEST EM10
```

- A line goes into the file for the UTC month of its own timestamp. An Rx
  line carries the UTC start of the slot the audio was cut from. Its dial
  is the dial the audio was captured on; `0.000` means pancetta did not
  know the dial.
- A Tx line is written when the frame's audio starts playing, the same
  instant as `tx-log.jsonl`, so a frame you abort mid-transmission still
  has a line. Its dial is the effective TX dial (the split dial while split
  is on). A tune carrier gets no line.
- Retention compares whole months. With `retention_months = 12` and the
  current month January 2027, the January 2026 file (12 months back) is
  kept and the December 2025 file (13 months back) is deleted. Only files
  named exactly `YYYY-MM-ALL.TXT` are ever deleted; other files,
  directories and symlinks in the folder are left alone. Retention runs at
  startup and again when a running station sees a new UTC month.
- `[decode_history] enabled = false` writes nothing and deletes nothing in
  the history directory. `--replay` behaves the same way, so a replayed
  decode is never recorded as today's traffic. `--wav` playback is not
  recorded either.
- Decodes that WSJT-X sends to pancetta over UDP are not written; only
  pancetta's own decodes are.
- A dedicated writer thread does the disk work. Decoding and TX never wait
  for it. If a write fails (for example a full disk), pancetta logs one
  warning, keeps decoding and transmitting, drops history lines until a
  write succeeds, and then logs how many lines were lost. If the writer
  falls more than 1024 lines behind, it logs one warning and drops lines
  until it catches up.
- Writes are not fsynced. Lines still queued when pancetta exits may be
  lost. `tx-log.jsonl` stays the durable record of what was transmitted.
- Do not point `directory` at WSJT-X's own folder: retention would then
  delete WSJT-X's monthly files too.

This section is unrelated to `[autonomous.frequency] decode_history_cycles`,
which sets how many recent decode cycles the TX frequency allocator
considers.

## `[network]` — external services

QRZ.com, LoTW, eQSL, Clublog, PSKReporter all live under `[network]`.
Each has an `enabled` flag and a credentials block.

> **All passwords are stored in plaintext on disk.** If you don't need
> the integration, leave `enabled = false`. The fields used to be named
> `password_encrypted`; despite the name no encryption was ever
> implemented, so they have been renamed to `password` to be honest
> about what's on disk.

```toml
[network.qrz_xml]
enabled  = false
username = ""
password = ""        # plaintext on disk

[network.lotw]
enabled          = false
tqsl_path        = ""   # path to your installed tqsl binary
station_location = ""   # must match a "Station Location" name in TQSL
password         = ""   # optional Callsign Certificate password, plaintext on disk

[network.eqsl]
enabled      = false
username     = ""
password     = ""        # plaintext on disk
qth_nickname = ""         # only needed if your eQSL account has >1 location
```

`psk_reporter` doesn't require credentials, but — unlike its historical
reputation as "the default-on spotter" — it is **off by default**
(`PskReporterConfig::default().enabled == false`, verified by
`test_default_network_config`). Set `enabled = true` to have your local
copy contribute spots back to the global PSKReporter database, which
makes you reciprocally visible for spot lookups. As with every section,
a partial block is enough:
```toml
[network.psk_reporter]
enabled = true
```
See "Customizing PSKReporter" below if you want to see or change the
other defaults.

LoTW has no username or `base_url` fields — unlike the other
integrations, pancetta never talks to LoTW's servers directly. It shells
out to your locally-installed `tqsl` binary, which signs the QSO record
with your TQSL certificate and handles the actual upload itself.

The optional password unlocks your TQSL Callsign Certificate. It is stored in
plaintext in your local config and passed to tqsl with `-p`. Keep the config
readable only by you. Omit it or leave it empty for a certificate without a
password. Local users who can inspect process arguments may see it.

LoTW signing uses `-a compliant -d -x -u -l <station_location>`, with the
optional password and ADIF path passed as separate arguments. Exit codes 8
and 9 are accepted duplicate outcomes, including records outside the date
range. Acceptance is a delivery result, not QSL confirmation. Fake-tqsl
integration tests cover this path; live-account qualification is pending.

### Per-QSO log upload — ClubLog, QRZ Logbook, LoTW, eQSL, and Wavelog

When a QSO completes, pancetta can upload that single QSO (as one ADIF
record) straight to your online logbooks or your own Wavelog server. All
five integrations are **opt-in and default `enabled = false`**. They never
block or fail the QSO pipeline. ClubLog, QRZ Logbook, LoTW, eQSL, Wavelog and
cqdx.io uploads go through a
durable pending-upload queue (`~/.pancetta/upload_outbox.json`) with
retries and readiness-strip warnings — see
[Upload retries and the pending-upload queue](#upload-retries-and-the-pending-upload-queue)
below. Results are logged under the `qso.upload` target. **Credentials stay local** — they are read from
this file and never logged. Keep the file readable only by you:
`chmod 600 ~/.pancetta/pancetta.toml`.

> **LoTW auto-upload works differently from ClubLog/QRZ.** Each record
> must be digitally signed with your TQSL certificate, not a raw ADIF
> POST — so instead of an HTTP client, pancetta shells out to your
> locally-installed `tqsl` binary per completed QSO (`[network.lotw]`
> above). If `tqsl` is missing or fails, the outbox retains the record
> and retries with the same backoff as the HTTP services. `~/.pancetta/qsos.adi` remains
> available if you'd rather point WSJT-X / TQSL at it manually.

```toml
[network.clublog]
enabled  = false
email    = ""        # your ClubLog account email (NOT a callsign), plaintext on disk
password = ""        # ClubLog password (an Application Password is recommended), plaintext
callsign = ""        # station call the log uploads into; empty = use the QSO's own call
# api_key: OMIT this line on an official release binary — it falls back to
# Pancetta's own baked-in ClubLog application key. Only set it if you
# registered your own ClubLog application, or you're building from source.

[network.qrz_logbook]
enabled = false
api_key = ""         # per-logbook API access key, plaintext on disk

[network.cqdx]
enabled            = false   # also gates the spot-discovery integration; when true with a
                              # token set, each completed QSO is ALSO logged to your cqdx.io logbook
token              = ""      # cqdx.io Personal Access Token (pat_…), plaintext on disk
base_url           = "https://cqdx.io"   # not actually optional to omit — see note below
poll_interval_secs = 30      # how often to poll for new priority spots
```

> As with every section, a partial table (just `enabled`/`token`) works
> fine. The values shown above ARE the real defaults, so copying this
> block verbatim and only changing `token` is equally safe if you'd
> rather see everything explicitly.

> With `[network.station_agent]` also enabled, both of its URLs set and the
> agent paired, `enabled = true` with a `token` starts the station agent's
> authorization poll. cqdx.io then decides which remote clients may connect
> and use non-TX control (QSY, split, stop CQ, take control). A client can
> still arm TX only with a device key stored by
> `pancetta trust-client <keyId> --key-file <path>`; see
> [Station-agent local TX trust](#station-agent-local-tx-trust) and
> [SECURITY.md](../SECURITY.md#remote-operation). Turning cqdx `enabled`
> off or clearing `token` stops that poll only after a restart; setting
> `enabled = false` in `[network.station_agent]` cuts off station-agent
> remote access at once.

| Key | Service | Notes |
|---|---|---|
| `clublog.enabled` | ClubLog | Master switch. When `true`, `email`, `password`, and `api_key` are all required (validation fails otherwise). |
| `clublog.email` | ClubLog | The email registered with your ClubLog account. |
| `clublog.password` | ClubLog | Account password. Plaintext on disk. |
| `clublog.callsign` | ClubLog | The station callsign the log is filed under. Leave empty to use each QSO's own callsign. |
| `clublog.api_key` | ClubLog | Application API key. **Omit this key entirely** (don't set it to `""`) on an official release binary — it falls back to Pancetta's own application key, baked in at build time. Only set it if you registered your own ClubLog application, or you're building from source (which never has the baked-in key, see below). |
| `qrz_logbook.enabled` | QRZ | Master switch. When `true`, `api_key` is required. |
| `qrz_logbook.api_key` | QRZ | Per-logbook API access key. |
| `eqsl.enabled` | eQSL.cc | Master switch. When `true`, `username` and `password` are required. |
| `eqsl.username` | eQSL.cc | Account username. |
| `eqsl.password` | eQSL.cc | Account password. Plaintext on disk. |
| `eqsl.qth_nickname` | eQSL.cc | Optional "Profile" name — only needed if your account has more than one QTH location configured. |
| `cqdx.enabled` | cqdx.io | Master switch for the cqdx.io integration. When `true` **and** `cqdx.token` is non-empty, each completed QSO is uploaded to your cqdx.io logbook (in addition to the spot-discovery features the same flag enables). |
| `cqdx.token` | cqdx.io | Personal Access Token (`pat_…`). Plaintext on disk; never logged. |
| `cqdx.base_url` | cqdx.io | API base URL. Only change this for local development against a non-production cqdx.io instance. |
| `cqdx.poll_interval_secs` | cqdx.io | How often to poll for new priority spots. |

**Getting the keys:**

- **ClubLog:** create a free account at <https://clublog.org> and set
  `email`/`password` (an Application Password is recommended) —
  that's it for an official release binary. ClubLog issues its API key
  per *application*, not per operator, so Pancetta's own key is baked
  into official release binaries at build time
  (`pancetta-config/src/network.rs`'s `option_env!("CLUBLOG_API_KEY")`,
  set only by `release.yml`'s `CLUBLOG_API_KEY` repo secret) — leave
  `api_key` out of your config file entirely to use it. Only request
  your own key on the ClubLog API page
  (<https://clublog.org/need_api.php>) if you're building from source
  (source builds never have the baked-in key) or want your own
  application identity. The realtime upload POSTs to
  `https://clublog.org/realtime.php` with your email + password +
  callsign + API key. A duplicate QSO is accepted (HTTP 200) and is
  harmless.
- **QRZ Logbook:** open your logbook on <https://logbook.qrz.com>, go to
  the logbook's **Settings**, and copy the **API access key** (this is a
  per-logbook key, distinct from your QRZ XML subscription). Uploads POST
  to `https://logbook.qrz.com/api` with `ACTION=INSERT`. A QSO that QRZ
  already has is reported as a duplicate and skipped (non-fatal).
- **cqdx.io:** cqdx.io is the operator's own first-party logbook service.
  Create a Personal Access Token (`pat_…`) and set `cqdx.token`. Each
  completed QSO is POSTed as structured JSON to `POST /api/v1/qsos`
  (documented in `docs/cqdx-api-requirements.md`) with the dial+offset RF
  frequency and both grids. A QSO cqdx already has is reported as a
  duplicate and skipped (non-fatal). The same `[network.cqdx]` block also
  drives live spot discovery; enabling it turns on both.
- **Wavelog:** Wavelog 3.1.0 or later. In Wavelog, open your account's
  API settings and create an API v2 token (it starts with `wl2_`; a v1 API
  key does not work) with the `qso:write` scope. The station location id
  is the number in the station location's edit link (Station Locations
  page). See [Wavelog](#wavelog-your-own-log-server-pan-570) below.
- **eQSL.cc:** use your existing eQSL.cc account username and password —
  there's no separate API key. Uploads POST a single-record ADIF file to
  `https://www.eqsl.cc/qslcard/importADIF.cfm`. If your account has more
  than one "Profile" (QTH) configured on eQSL, set `qth_nickname` to the
  one uploads should file under; leave it empty for a single-location
  account.

#### Wavelog (your own log server, PAN-570)

Each completed QSO is POSTed as one ADIF record to your Wavelog server's
API v2 (`<url>/index.php/api/v2/qso`, `Authorization: Bearer <token>`).
**Requires Wavelog 3.1.0 or later.** The older Cloudlog/Wavelog v1 API is
not supported. For a Wavelog server on your home network:

```toml
[network.wavelog]
enabled               = true
url                   = "http://192.168.1.20"   # your Wavelog address; pancetta adds /index.php/api/v2/qso
token                 = "wl2_…"                  # API v2 token with the qso:write scope, plaintext on disk
station_profile_id    = 1                        # the Wavelog station location contacts are filed under
allow_private_targets = true                     # needed for a home-network or plain-http address
```

| Key | Meaning |
|---|---|
| `enabled` | Master switch, default `false`. When `true`, `url`, `token` and `station_profile_id` are checked at load. |
| `url` | Base address of the Wavelog install, `http` or `https`, with an optional sub-path (`https://example.org/wavelog`). No user name, password, query, fragment, `/index.php` or `/api/` part. |
| `token` | Wavelog API v2 token (`wl2_…`) with the `qso:write` scope. Never printed, never logged, never written to the upload queue. Plaintext on disk. |
| `station_profile_id` | The numeric id of a Wavelog station location owned by the token's user. Must be 1 or more. |
| `allow_private_targets` | Default `false`. Without it, an address that is loopback, private, link-local, `.local`/`.internal`/single-label, or plain `http` is refused, both at load and after DNS resolution (the same rule as `[alerts.webhook]`, PAN-361). |

- A refused address stops startup and `pancetta config --validate` with a
  message that names `network.wavelog.allow_private_targets`; it never
  prints the URL or the token.
- Redirects are never followed. A server that answers 3xx stops Wavelog
  uploads until restart with a "redirected" reason; set `url` to the
  address the server redirects to.
- A self-signed `https` certificate is not accepted (the same TLS trust as
  the other upload clients). On the home network use `http` with
  `allow_private_targets = true`, or a publicly trusted certificate.
- A contact Wavelog already has (`skipped`, no error message) counts as
  uploaded. A 401/403 stops Wavelog uploads until restart; a 5xx or a
  timeout is retried from the queue.
- `pancetta doctor` checks the settings with a dry run that creates no
  contact (row `wavelog upload`).

### Upload retries and the pending-upload queue

Every ClubLog, QRZ Logbook, eQSL, Wavelog and cqdx.io upload for a completed QSO
is written to `~/.pancetta/upload_outbox.json` **before** its first
attempt, and leaves it only when the service accepts it (or reports it as
a duplicate). The queue is sent again at every start, so a service
outage or a restart no longer loses an upload. LoTW (tqsl) uses this same queue.

`[network.reliability.retry]` sets the quick retries:

```toml
[network.reliability.retry]
max_attempts       = 3       # tries in the quick burst, counting the first (>= 1)
base_delay_ms      = 1000    # wait after the first failure
max_delay_ms       = 10000   # cap on any quick-retry wait (>= base_delay_ms)
backoff_multiplier = 2.0     # each wait = previous × this (>= 1.0)
jitter_factor      = 0.1     # each wait varies by ± this fraction (0.0–1.0)
```

| Key | Meaning |
|---|---|
| `max_attempts` | Tries in the quick burst, counting the first. Must be at least 1. |
| `base_delay_ms` | Wait after the first failure. Must not exceed `max_delay_ms`. |
| `max_delay_ms` | Cap on any quick-retry wait. Upload retries never wait longer than 24 hours, whatever this says. |
| `backoff_multiplier` | Each wait is the previous one times this. Finite, at least 1.0. |
| `jitter_factor` | Each wait varies by ± this fraction. Finite, 0.0–1.0. |

With the defaults a failing upload is tried at 0 s, about 1 s and about
2 s. After that its service retries every 5 minutes until it accepts an
upload again (and again at every start). Each service is retried on its
own, one upload at a time, with sends spaced 1 s apart; an upload that
keeps failing never blocks the ones behind it. A change to this section
needs a restart.

How failures are treated:

- **Transient** (HTTP 5xx, 408/425/429, a timeout, a refused
  connection, an unrecognised response page): retried as above. After
  the quick retries the readiness strip shows
  `⚠ <SERVICE> UPLOAD RETRYING · N QUEUED` until the service accepts an
  upload again.
- **Login rejected** (HTTP 401/403, QRZ `RESULT=AUTH`, an eQSL bad
  login, an invalid cqdx.io token): pancetta stops sending to that
  service for the session and shows `⚠ <SERVICE> LOGIN REJECTED`. Every
  upload for it stays queued. Fix the credentials and restart; the held
  uploads go out at startup.
- **Record rejected** (any other 4xx, QRZ `RESULT=FAIL`, an oversized
  response): that one upload is held and the strip shows
  `⚠ <SERVICE> REJECTED N QSO(S)`; the others keep going. Held uploads
  are tried again at the next start. Nothing is ever dropped
  automatically.

These are **warnings**: they can be acknowledged with `!`, are listed in
the Shift+S station-status overlay, get one Shift+D diagnostics row per
change, and never hold TX.

The queue holds at most 5,000 uploads. Past that, new uploads are not
queued (the strip shows `⚠ UPLOAD QUEUE FULL`); those QSOs are still in
`~/.pancetta/qsos.adi`.

The queue file (mode 0600 on Unix) is pretty-printed JSON holding QSO
data only — credentials are added at send time and are never stored.
Each entry has a `destination` (`clublog`, `qrz_logbook`, `eqsl`,
`cqdx`), the `payload` that is sent, the attempt count, the last error
and a `state` (`pending` or `held`). To discard queued uploads, stop
pancetta and delete the file, or delete single entries from it. A file
pancetta cannot read is never deleted: it is renamed to
`upload_outbox.json.corrupt-<unix-seconds>-<random id>` (for example
`upload_outbox.json.corrupt-1793075331-dc9739adfebb4f0988c42523f9a4257d`)
and pancetta starts with an empty queue. Each unreadable file gets its own
name, so an earlier one is never replaced. `--replay` never opens the queue.

### Customizing PSKReporter

`psk_reporter` ships off (`enabled = false`) with otherwise-sane
defaults — most operators only need to flip `enabled` to `true` and
nothing else (see the note above). This block is the verified-complete
set of current defaults, shown here so you can see and tweak any of
them; nothing here needs to be copied verbatim unless you're changing
it:

```toml
[network.psk_reporter]
enabled = false
upload_interval_seconds = 300
max_pending_reports = 2000

[network.psk_reporter.reporter_info]
software_name = "Pancetta"
software_version = "0.9.6"   # informational only

[network.psk_reporter.filters]
enabled_modes = ["PSK31", "PSK63", "FT8", "FT4", "JS8"]

[network.psk_reporter.heard_by]
enabled = false
```

`max_pending_reports` (PAN-285) is how many reception reports Pancetta
keeps while it cannot send them, for example while DNS or the network is
down. When the queue is full, the oldest report is dropped first and the
log says how many were dropped. When the server is reachable again, the
backlog goes out in datagrams of at most 1400 bytes. The queue is in
memory only, so a restart empties it. It must be at least 1 when
`enabled = true`.

### `[network.psk_reporter.heard_by]` — who hears you (PAN-569)

When nobody answers, PSKReporter can tell you whether your signal is getting
out. With this key on, pancetta asks pskreporter.info which stations reported
your signal in the last 30 minutes. `Shift+Y` lists them with SNR, distance
and age, farthest first, and the TX strip shows a summary
(`heard by 12, best 9,400 km`) when it has room. It is off by default because
it sends your callsign to a third party.

```toml
[network.psk_reporter.heard_by]
enabled = true
```

| Key | Type | Default | Notes |
|---|---|---|---|
| `enabled` | bool | `false` | Ask pskreporter.info which stations reported your signal, for the Shift+Y view and the TX-strip summary. Sends `[station].callsign` and nothing else, at most once every 5 minutes, only within 30 minutes of a transmission. Independent of `[network.psk_reporter] enabled`. Restart required. |

The one request pancetta sends (station K5TEST) is
`GET https://retrieve.pskreporter.info/query?senderCallsign=K5TEST&flowStartSeconds=-1800&rronly=1&noactive=1`
with the User-Agent `pancetta/<version>`. It carries no email address, no grid
and no other station data. Uploads (`[network.psk_reporter] enabled = true`)
do not turn this on, and this does not turn uploads on. `--replay` never
queries, and a station still on `N0CALL` never queries. The client itself
refuses a second query within 5 minutes of the last attempt, failed attempts
included. The reports are display only: they never change scoring, power,
band, offset or any autonomous choice.

### `[network.lotw_activity]` — who is likely to confirm (PAN-575)

With this key on, pancetta downloads ARRL's public Logbook of the World
user-activity file — the same source WSJT-X and GridTracker use — and marks
stations whose newest LoTW upload is recent. Band Activity and DX Hunter
append ` L` to the callsign cell, and the station card appends `LoTW` to the
first line, when the width allows. The marker is text, so it reads without
colour, and it never changes scoring, calling or logging. It says the
station uploaded to LoTW recently, not that your contact will be confirmed.

It is off by default because turning it on sends one HTTPS request to
`https://lotw.arrl.org/lotw-user-activity.csv` (public, no account), at most
once every seven days. The saved copy lives at
`<data-dir>/lotw-user-activity.csv`, is loaded off the startup path, and is
replaced only after the whole file validates, through a temporary file and an
atomic rename. A failed download keeps the saved copy and logs one warning
(`LoTW activity refresh failed`); the markers keep working from the saved
data. Turning this off stops the download and the markers. Restart required;
full-screen TUI only (`--plain`, `--headless` and `--replay` never download).

```toml
[network.lotw_activity]
enabled = true
max_age_days = 365
```

| Key | Type | Default | Notes |
|---|---|---|---|
| `enabled` | bool | `false` | Download ARRL's weekly LoTW user-activity file and mark recent uploaders in Band Activity, DX Hunter and the station card. Full-screen TUI only; restart required. |
| `max_age_days` | integer | `365` | How recent an upload must be, in UTC calendar days, inclusive. Must be at least 1. |

A station is marked when the activity file's newest row for its callsign is
no older than `max_age_days`: the exact callsign first, then the base call
for `/P` and `/M` callsigns. An upload today and one exactly at the limit
are marked; one day older is not.

### `[network.dx_cluster.filtering]` — which cluster spots reach DX Hunter

With `[network.dx_cluster] enabled = true`, pancetta filters every cluster spot
locally before it reaches DX Hunter. It does not rely on the cluster server's
own filters.

```toml
[network.dx_cluster.filtering]
bands = ["20m"]
modes = ["FT8"]
min_frequency = 14000000
max_frequency = 14350000
duplicate_window_minutes = 10
```

This admits FT8 spots on 20m between 14,000,000 and 14,350,000 Hz, limits
included. A spot whose comment says `CW 25 WPM` is excluded, even at 14074.0
kHz. An FT8 spot at 7074.0 kHz is excluded.

- `bands` and `modes` are allowlists that combine with AND. An empty list
  turns off that restriction. Names are trimmed; bands are matched after
  lowercasing (`20M` works) and modes use pancetta's mode names (`ft8` works).
  A spot comment saying `SSB` counts as `USB`, so list `USB` to keep SSB spots.
  Only FT8, FT4, CW, USB, RTTY and PSK31 are read from comments, so listing
  another valid mode name, such as `LSB`, matches no spot.
- A spot's band comes from its frequency through pancetta's shared band table.
  Its mode comes from the comment (FT8, FT4, CW, SSB, RTTY, PSK31). A spot
  whose band or mode is unknown is excluded only when that list is nonempty.
- `min_frequency` and `max_frequency` are in Hz and inclusive. Either may be
  left out.
- `duplicate_window_minutes` hides a repeat spot of the same call on the same
  kHz for that many minutes (default 10). `0` shows every repeat. A spot the
  filters exclude does not start this window.
- With the cluster enabled, an unknown band or mode name, or `min_frequency`
  above `max_frequency`, is a startup error: pancetta reports, for example,
  `Invalid DX cluster band filter "bogus"` and does not start. It does not drop
  the bad entry and widen the list.
- Changes take effect when the DX cluster component starts or restarts, not on
  a live config edit.

DX Hunter shows each spot's band in a `Band` column (`---` when unknown).

### `[network.wsjtx_udp]` — GridTracker / JTAlert / logger interop

Pancetta can speak the WSJT-X-compatible UDP protocol that GridTracker,
JTAlert, and most loggers already consume — decodes, status, and logged
QSOs show up live with zero work on the companion app's side. It can
also *consume* the protocol's Reply/HaltTx requests, which is what makes
a GridTracker double-click call a station on pancetta's behalf. Default
**off** end to end: `enabled = false` binds no companion-broadcast socket and
emits nothing, and `accept_decodes = false` binds no decode listener.
See `docs/GUIDE.md`'s "…use GridTracker with pancetta?" section for the
same-host and cross-machine setup recipes, and its "…feed WSJT-X's decodes
into pancetta?" section for the decode listener.

```toml
[network.wsjtx_udp]
enabled = false                     # companion broadcast: emit nothing, bind nothing
destination = "127.0.0.1:2237"      # unicast host:port or multicast group:port
multicast_interface = ""            # LAN IP to send multicast from ("" = OS default)
multicast_ttl = 3                   # only used for multicast destinations
instance_id = "WSJT-X - pancetta"   # the protocol Id field
accept_udp_requests = false         # master switch for ALL inbound processing
allow_tx_initiation = false         # Reply(4) may start a QSO (arm-gated, see below)
allowed_request_hosts = []          # required for multicast inbound; unicast infers the peer
accept_decodes = false              # listen for a same-host WSJT-X's Decode/Status datagrams
decode_listen = "127.0.0.1:2238"    # loopback address:port WSJT-X's UDP Server points at
```

| Key | Type | Default | Notes |
|---|---|---|---|
| `enabled` | bool | `false` | Companion-broadcast switch (pancetta in the WSJT-X role). `false` ⇒ the companion-broadcast socket is never bound and nothing is emitted. The decode listener has its own switch, `accept_decodes`. |
| `destination` | string | `"127.0.0.1:2237"` | Where pancetta sends. A unicast `host:port` for a same-host or point-to-point companion, or a multicast group `address:port` (e.g. `"224.0.0.73:2237"`) to reach multiple companions / another machine. |
| `multicast_interface` | string | `""` | Local LAN interface IP to send multicast from. `""` = OS default (which is typically loopback-only — cross-host multicast needs this set to your real NIC's IP). Only used when `destination` is a multicast group. |
| `multicast_ttl` | integer (`u32`) | `3` | IP multicast TTL/hop-limit. Only used for multicast destinations; GridTracker uses `3` for its own sends, so `3` is a safe match. |
| `instance_id` | string | `"WSJT-X - pancetta"` | The protocol's `Id` field. Companion apps display and route by it; a second pancetta instance should get a distinct value. Must be non-empty when `enabled = true`. |
| `accept_udp_requests` | bool | `false` | Master switch for processing **any** inbound request (Reply, HaltTx, Replay, …). `false` ⇒ every inbound datagram is ignored (with an audit entry) — the same "Accept UDP requests" checkbox WSJT-X itself has. |
| `allow_tx_initiation` | bool | `false` | Whether an inbound `Reply(4)` (a GridTracker double-click on a CQ) may **create** a QSO. Consent is tracked per channel (PAN-98), so this setting gates only the WSJT-X UDP channel's own request path — it never arms anything and never satisfies the station-agent channel's `[network.station_agent].remote_tx_enabled`. Putting the resulting QSO's frames on the air additionally requires a **live remote-TX arm**, which only the station-agent channel can establish: `[network.station_agent].remote_tx_enabled = true` plus a paired, TX-arm-eligible remote client that has armed and keeps heartbeating (see `docs/DECISIONS/remote-operation.md`). With no live arm the QSO is created but every transmission is dropped and audited `not-armed`. Requires `enabled = true` and `accept_udp_requests = true` (in addition) for an inbound `Reply` to actually be dispatched. Fail-closed: `false` means no Reply-initiated QSOs. |
| `allowed_request_hosts` | list of strings (IPs) | `[]` (empty) | For a **multicast** `destination`: the IP addresses allowed to send inbound requests. Empty ⇒ every request is refused (and logged), even with `accept_udp_requests = true` — you must opt a host in explicitly. For a **unicast** `destination`, the peer is inferred (the configured destination host must also pass source-port pinning below) and this list is unused. |
| `accept_decodes` | bool | `false` | Listen on `decode_listen` for a same-host WSJT-X's Decode(2) and Status(1) datagrams (PAN-381). Live decodes are shown in Band Activity and DX Hunter tagged `EXT` and scored like pancetta's own; display and scoring only, they never start a transmission. Independent of `enabled`: the listener runs whether or not the companion broadcast is on. Restart required. |
| `decode_listen` | string | `"127.0.0.1:2238"` | Loopback `address:port` WSJT-X's UDP Server is pointed at. Checked only when `accept_decodes = true`: it must be an IP address and port, a loopback address (`127.0.0.1` or `[::1]`), a fixed (non-zero) port, and must differ from `destination`. Restart required. |

`destination` must parse as a valid `host:port` socket address, and
`instance_id` must be non-empty, whenever `enabled = true` — otherwise
config validation rejects the file.

#### WSJT-X decode listener (PAN-381)

With `accept_decodes = true`, pancetta binds a second, receive-only UDP socket
on `decode_listen` and never sends a datagram from it. Point WSJT-X's
**Settings → Reporting → UDP Server** at that address and port. The listener
learns WSJT-X's dial from its Status datagrams and drops every Decode until
that WSJT-X instance has sent a Status with a non-zero dial; there is no
fallback to pancetta's own dial. It keeps only live, confident FT8 (`~`) and
FT4 (`+`) decodes: replays (`New = false`), `.wav` decodes, low-confidence
decodes, other modes and datagrams carrying pancetta's own `instance_id` are
dropped silently. At most 250 decodes are accepted per 15 s window.

An accepted decode reaches the TUI only. Band Activity shows `EXT` before
its message; DX Hunter's Src column shows `EXT` (heard only through WSJT-X)
or `EX+N` (heard through WSJT-X and spotted on the network). As soon as
pancetta's own decoder hears the station, the row becomes `RX` or `RX+N`.
It is scored by the same priority scorer as a native decode, banded by
WSJT-X's Status dial. It never reaches the QSO engine, the autonomous
operator, alerts, PSKReporter, the remote gateway or the WSJT-X re-emit.

Validation runs at load only when `accept_decodes = true`:

```
network.wsjtx_udp.decode_listen 0.0.0.0:2238 is not a loopback address; the decode listener accepts only a same-host WSJT-X, so bind to 127.0.0.1 or [::1]
network.wsjtx_udp.decode_listen needs a fixed port (got 0) so WSJT-X can be pointed at it
network.wsjtx_udp.decode_listen must differ from network.wsjtx_udp.destination (127.0.0.1:2237), or pancetta would receive its own datagrams
Invalid configuration value: network.wsjtx_udp.decode_listen = localhost:2238
```

Diagnostics go to the Shift+D overlay under target `remote.wsjtx`: one Info
line when the listener binds, one Warn line when it cannot bind (the station
keeps running with WSJT-X decodes off), and at most one summary per 60 s when
datagrams were dropped for an operator-actionable reason, for example
`WSJT-X decode listener dropped 4 datagrams in the last 60 s: 4 before WSJT-X sent a Status`
(Info when the only reason is a missing Status, Warn otherwise). Headless
mode and `--replay` do not start the listener; each writes one log line.
Both keys need a restart to take effect.

#### WSJT-X UDP admission and Replay (PAN-312)

Unicast uses the route-selected local IPv4 address and an ephemeral port on one
unconnected socket, including outbound-only configurations. A separate UDP route
probe sends no application datagram. Route discovery or bind failure disables the
companion component for this run and drains its bus channel; the station continues.
There is no wildcard fallback. IPv6 destinations are unsupported. Multicast keeps
its wildcard bind and configured TTL/interface options.

After decoding and matching the instance Id, inbound admission requires
`accept_udp_requests = true` and the destination host (unicast) or an explicitly
listed `allowed_request_hosts` IP (multicast; an empty list refuses all).
The first valid, correctly targeted datagram from an allowed host pins its source
address and port and may act immediately, supporting companions without Heartbeats.
A correctly targeted Heartbeat from that host refreshes its port. Other datagrams
must match the pin exactly and cannot change it. Wrong Ids and refused hosts never
learn pins. Pins last until component restart, including across Close and Clear.
A port change without Heartbeats requires a restart.

HaltTx requires all those admission checks but does not require initiation consent.
For example, after Heartbeat from `192.168.1.20:2237`, HaltTx from
`192.168.1.20:40000` is ignored with a Warn diagnostic on `remote.wsjtx`:
`refused request from 192.168.1.20:40000: HaltTx`.
The pinned port's HaltTx retains the existing stop behavior.

Replay has one global one-second minimum interval across all peers. An accepted
burst sends the retained ring in order as `New=false`, then Status. Empty rings and
failed sends consume the interval too. Requests inside the interval are skipped,
without replay decodes, post-Replay Status or deferred work; refusals do not extend
the interval. Equality at one second permits another burst. Pins, Heartbeats and
band changes do not reset it. A skipped request emits an Info diagnostic:
`Replay from 192.168.1.20:2237 ignored (rate-limited; minimum interval 1s)`.
Ordinary timer Status and Heartbeat traffic continues independently. Wrong-source
or wrong-Id requests do not consume the budget.

These checks reduce exposure; UDP source pinning does not authenticate a sender.
Forged pinned tuples or allowed Heartbeats remain possible. Disabled defaults,
wire encodings and downstream Reply consent, policy and arm checks are unchanged.

### `[network.station_agent]` — remote operation

The station agent's keys (`enabled`, `remote_tx_enabled`, `relay_url`,
`pairing_api_url`, `key_dir`, `tx_allow_list`, …) and their defaults are
in [`defaults.toml`](../pancetta-config/defaults.toml); the design is in
[`docs/DECISIONS/remote-operation.md`](DECISIONS/remote-operation.md).
Revocations — `remote_tx_enabled = false`, removing a `tx_allow_list`
entry, `enabled = false` — apply to a running station when you save;
every other change to this table needs a restart. See
[Hot reload](#hot-reload).

Station-agent `relay_url` requires `wss://` and `pairing_api_url` requires
`https://`. Plain `ws://` and `http://` are allowed only for the exact
hostname `localhost` or an IP whose `is_loopback()` is true, including
`127.0.0.2` and `::1`. No DNS lookup grants this exception. Private LAN
addresses, `0.0.0.0`, and names such as `localhost.attacker.com` do not qualify.
Each plaintext loopback URL emits one unencrypted-link warning per validation.
Supplied URLs must be absolute, have a host, and have no surrounding whitespace,
even when the agent is disabled. Absent URLs remain valid when disabled.
The `pair --pairing-api-url` override follows the same rule and is checked
before identity creation or enrollment.

#### The remote-access audit log (`audit_log_path`)

`audit_log_path` defaults to `~/.pancetta/agent-audit.log`. Pancetta
manages that exact file plus three archives beside it, `<path>.1`
(newest), `<path>.2` and `<path>.3` (oldest); don't put other files at
those names. Each file is at most 1 MiB (1,048,576 bytes), so normal
operation keeps at most 4 MiB. When the active file is full it becomes
`.1` and the oldest archive is deleted. These are size limits, not a
fixed number of days.

Each line is one JSON object with `ts_unix_ms`, `kind`,
`operator_callsign` and `detail`. Operator callsigns are capped at 64
bytes and details at 1,024 bytes (cut text ends in `...[truncated]`).
The log records arm, disarm, remote TX request and denial, local kill and
consent changes. `HelloGranted` records a verified remote hello with its client
key id, granted scopes and token `jti`; `ControlChanged` names the previous
and new controller when control is taken, and the releasing key id and cause
when control ends (`releaseControl`, the controller disconnecting, its
capability expiring or being cleared, or the control channel being lost; an
authorization-revoked eviction stays log-only); `Retuned` names the client key
id and frequency for a remote `setFrequency` or `setSplit` forwarded to the
rig path — the record confirms the Hamlib inbox accepted the command, not
that the rig applied it. These records contain key ids,
scopes and `jti`, never token text.
Each event kind may write a burst of 20 records, then 10 per second.
Events over that rate are counted rather than written, and a `Summary`
record (operator `null`) reports them about every five seconds, for
example `audit summary: TxRequested coalesced=80 failed=0 first_ts=1000
last_ts=1000`. `coalesced` counts events summarized by the rate limit;
`failed` counts events whose recording could not be confirmed (some of
them may have reached the file). Treat the log as a bounded diagnostic
history, not a complete ledger, and handle the `Summary` kind in any
tool that reads it.

On upgrade, a managed file already larger than 1 MiB is reset to zero
bytes before anything else is written, and a `Summary` records
`audit retention: reset oversized active file; discarded_bytes=N` (or
`archive=1` … `archive=3`). Copy the old file elsewhere first if you need
it. Counts not yet written are lost if pancetta crashes.

When a write fails (disk full, permissions, missing directory), the
readiness strip shows `⚠ DEGRADED: Remote audit unavailable; events may
be missing`, and headless mode logs the same text at ERROR (first
failure, then at most once a minute). Remote arming keeps working, and
disarm and PTT-off never wait on the log. To recover, check free space
and the permissions of the configured file and its directory. Pancetta
retries about every five seconds, writes the missing counts, clears
the warning and logs `Remote audit recording recovered`.

---

### `[network.remote_gateway]` — local read-only view (Panino)

The default-off gateway serves station and contact data to authenticated clients.
Generate a secret with `openssl rand -hex 32`, put it in `auth_token`, and protect
this file with `chmod 600`.

```toml
[network.remote_gateway]
enabled = true
bind_addr = "127.0.0.1:4080"
auth_token = "<paste the generated secret here>"
allowed_origins = [] # for a browser dev client: ["http://localhost:8081"]
allow_network_exposure = false
```

| Key | Default | Rule |
|-----|---------|------|
| `enabled` | `false` | Enable the read-only WebSocket listener. Disabled sections are not validated. |
| `bind_addr` | `"127.0.0.1:4080"` | An IP literal and port, such as `127.0.0.1:4080` or `[::1]:4080`; hostnames are refused. |
| `auth_token` | absent | Required when enabled; at least 32 characters, with no whitespace or control characters. |
| `allowed_origins` | `[]` | Bare `http://` or `https://` browser origins, with a host and optional port; no path, query, fragment, credentials, whitespace or trailing slash. Each entry must be written exactly as a browser sends it in `Origin` (ASCII case aside): no default port (`http://localhost`, not `http://localhost:80`) and no host the URL parser would rewrite. A non-canonical entry is refused, and the error names the origin a browser would send. |
| `allow_network_exposure` | `false` | Explicitly acknowledge serving station and contact data unencrypted over the network when binding a non-loopback address. A token is still required. |

Connect to `ws://<bind_addr>/ws` and send `hello.gatewayToken` as the first text
frame within 5 seconds. The gateway sends no Welcome, snapshot or live events
until that token matches. Authentication failure closes with WebSocket code
1008 and reason `authentication required`. Inbound messages and frames are
limited to 64 KiB. Authenticated clients can only read; commands are ignored.

The gateway holds at most 16 concurrent TCP connections, authenticated or not.
A further connection is accepted and closed immediately, with no bytes sent. A
connection that has not sent a complete request head within 5 seconds is closed,
and so is one that has not upgraded to a WebSocket within 5 seconds.
A connection that fails authentication is closed by the end of the 5-second
hello window; the 1008 Close is skipped if its socket cannot take it by then.
An authenticated client whose socket has accepted no data for 30 seconds is
closed when the next write to it is due, or when a write already blocked reaches
that 30 seconds. All of these free the connection's slot. These
limits are constants, not configuration keys; like the other gateway settings
they take effect on restart.

Browser requests must carry an Origin matching an entry in `allowed_origins`,
ignoring ASCII case. Unlisted origins and `null` receive HTTP 403 before upgrade.
Native requests without Origin still need the token. There is no implicit
localhost Origin allowance.

Loopback includes 127.0.0.0/8 and ::1. Unspecified addresses, LAN addresses and
IPv4-mapped IPv6 addresses require `allow_network_exposure = true`. A non-loopback
bind is still plain `ws://`, without TLS. The listener logs its actual address
and warns when network-exposed. Gateway settings take effect on restart.

`pancetta config --validate` reports the following exact validation messages:

```text
# enabled = true, no auth_token (or shorter than 32 chars, or containing whitespace)
Configuration validation: FAIL
Error: Validation error: network.remote_gateway.auth_token must be set to a secret of at least 32 characters with no whitespace when the gateway is enabled (generate one with: openssl rand -hex 32)
exit 1

# enabled = true, auth_token set, bind_addr = "0.0.0.0:4080", allow_network_exposure = false
Configuration validation: FAIL
Error: Validation error: network.remote_gateway.bind_addr 0.0.0.0:4080 is not a loopback address, so station and contact data would be served unencrypted to the network; bind to 127.0.0.1 or [::1], or set network.remote_gateway.allow_network_exposure = true to accept that
exit 1

# enabled = true, bind_addr = "localhost:4080"
Configuration validation: FAIL
Error: Validation error: network.remote_gateway.bind_addr "localhost:4080" must be an IP address and port, e.g. "127.0.0.1:4080" or "[::1]:4080"
exit 1

# enabled = true, allowed_origins = ["https://cqdx.io/app"]
Configuration validation: FAIL
Error: Validation error: network.remote_gateway.allowed_origins entry "https://cqdx.io/app" must be a bare browser origin: http:// or https:// followed by a host and optional port, with no path, query or trailing slash
exit 1

# enabled = true, auth_token set, bind_addr = "0.0.0.0:4080", allow_network_exposure = true
Configuration validation: PASS
exit 0
```

---

## `[hound]` — DXpedition (Fox/Hound) chasing

Pancetta follows the WSJT-X Fox/Hound convention when you engage a Fox with
`Shift+H`. The Hound calls in the call region, where a WSJT-X Fox listens.
When the Fox sends you a report, pancetta sends its R-report at the Fox's own
audio offset. After the Fox's RR73 it logs the QSO and sends no 73.

```toml
[hound]
call_min_hz = 1000.0
call_max_hz = 2700.0
response_min_hz = 300.0
response_max_hz = 900.0
```

| Key | Type | Default | Notes |
|---|---|---|---|
| `call_min_hz` / `call_max_hz` | float | `1000.0` / `2700.0` | Where the Hound calls the Fox. The opening offset is picked inside this range per Fox call. |
| `response_min_hz` / `response_max_hz` | float | `300.0` / `900.0` | Admissibility envelope for the Fox's offset. A Fox report outside it is ignored: no R-report, no state change. It is never a pool to pick another frequency from. |

Omitting the section uses these defaults. All four values must lie in
200-2900 Hz, and each minimum must be below its maximum. After the Fox's
report the Hound stays on the Fox offset: stall switches, reverts and `u`
nudges cannot move it. A later report from the Fox on another stream inside
the envelope moves it there.

**Migrating (PAN-259):** releases before PAN-259 inverted these regions
(calling at 300-900 Hz). If your config sets the old explicit values
`call_min_hz = 300`, `call_max_hz = 900`, `response_min_hz = 1000`,
`response_max_hz = 2700`, replace them with the example above or delete the
section. With the old values a WSJT-X Fox never sees your call.

## `[ui]` — TUI behaviour

| Key | Type | Default | Notes |
|---|---|---|---|
| `theme` | string | `"default"` | TUI palette (PAN-387): `"dark"` (also `"default"` or empty), `"light"` or `"high-contrast"`. Trimmed and case-insensitive; `"high_contrast"`, `"highcontrast"` and `"HighContrast"` are also accepted. `PANCETTA_THEME` overrides it. Restart required. |

An unknown `theme` value starts the TUI in the dark theme and adds this load
warning:
`Unknown ui.theme "<label>"; using the dark theme. Valid values: dark, light, high-contrast.`
Dark keeps the colours of earlier releases. Every panel and overlay, including
the pickers and modals, follows the selected theme. `[ui.waterfall]` (below)
sets the waterfall palette and gain. The remaining schema keys are listed in
`defaults.toml`. Apart from `theme`, `[ui.accessibility] high_contrast`, the
`[ui.waterfall]` palette and gain, and `[ui.dx_hunter] show_network_spots`,
those `[ui]` settings have no effect on
the terminal layout or colours. Keybindings are not configurable;
see [KEYBINDINGS.md](KEYBINDINGS.md), or press `?` in the TUI. The
`[ui.keyboard]` section was removed in PAN-303. Old configs still load with
one warning naming the removed section.

### `[ui.accessibility]`

| Key | Type | Default | Notes |
|---|---|---|---|
| `high_contrast` | bool | `false` | `true` selects the high-contrast theme whatever `[ui] theme` says (PAN-387). Restart required. |

The contrast figures the theme tests enforce (at least 3:1 for every Light
token, at least 4.5:1 for HighContrast) are computed on the xterm default
palette; every theme uses the 16 named ANSI colours, so a terminal with a
different palette shows different contrast.

### `[ui.waterfall]` — waterfall palette and gain

```toml
[ui.waterfall]
palette = "viridis"   # classic (default) | spectrum | thermal | viridis
gain_db = 6           # -12.0 to 12.0 dB, default 0.0; positive brightens
```

| Key | Type | Default | Notes |
|---|---|---|---|
| `palette` | string | `"classic"` | One of classic, spectrum, thermal, viridis. 16-colour terminals ignore it. |
| `gain_db` | float | `0.0` | -12.0 to 12.0. Positive brightens: the noise floor shows `gain_db` dB higher on the 12 dB colour scale. |

An unknown palette fails the config load, and the error lists the four valid
names. A gain that is out of range or not a finite number fails startup with
`Invalid configuration value: ui.waterfall.gain_db = …`. The default
(`classic`, `0.0`) draws exactly the colours of earlier releases.

The palette has no effect on 16-colour terminals, which show intensity with
density glyphs. Gain still applies there.

**Live keys.** In the Monitor view, Tab focuses the waterfall panel (a left
click on it does too). While it is focused, `{` and `}` step the gain down and
up by 1 dB, and `b` and `B` cycle the palette forward and back. The title shows
the current palette and gain. The same keys in any other panel only show a hint.

**Persistence.** A live change is saved in `~/.pancetta/session_state.json`,
like the decode effort (PAN-270), and restored at the next start. The file also
records the config value that was running when you made the change. If the
config value differs at the next start, the config edit is newer: it applies,
and that saved choice is dropped. The palette and the gain are compared
separately, so editing one keeps the other's saved choice.

**Restart required.** Edits to `[ui.waterfall]` in `pancetta.toml` take effect
at the next restart, like every other `[ui]` key.

**What a dB means.** Gain is applied when the waterfall is drawn and never
changes the data the TX allocator reads. The live rows (one per second) scale
signal above the per-bin noise median over 12 dB, so on them the dB value is
exact. The rows drawn once per decode window are stretched between that
window's minimum and maximum, so on them it is approximate.

### `[ui.dx_hunter]` — network-only rows in DX Hunter

```toml
[ui.dx_hunter]
show_network_spots = true   # default false
```

| Key | Type | Default | Notes |
|---|---|---|---|
| `show_network_spots` | bool | `false` | `true` shows DX Hunter rows for stations only cqdx.io or the DX cluster reported. `n` in DX Hunter flips it for the session. Display only; spot reporting is unaffected. Restart required. |

A network-only row is a station someone else heard. Space on it QSYs and calls
(PAN-287), so with the default `false` DX Hunter lists only stations pancetta
or its same-host WSJT-X heard (PAN-590). Hidden rows still receive cqdx.io
rarity and needs, so a later decode shows them complete. `n` with DX Hunter
focused shows or hides them until the next start; the status line says
`Network spots: on` or `Network spots: off`. Turning them off never stops
pancetta reporting its own decodes to PSKReporter or cqdx.io.

---

## Environment variables

The first nine variables override config fields. Numeric loader overrides use
unsigned integers and ignore parse failures. The remaining variables control
runtime behavior.

Internal relaunch markers such as `PANCETTA_MACOS_RELAUNCHED`, test/rebless
variables such as `PANCETTA_REGEN_DOCS`, `PANCETTA_BLESS_KEY_EFFECTS`,
`PANCETTA_BLESS_TX_ABORT`, `PANCETTA_BLESS_THEME_SNAPSHOTS` and `PANCETTA_TX_LOG_CRASH_CHILD`, and benchmark
instrumentation are not supported operator settings.

| Variable | Effect |
|---|---|
| `PANCETTA_CALLSIGN` | `station.callsign` |
| `PANCETTA_GRID_SQUARE` | `station.grid_square` |
| `PANCETTA_POWER_WATTS` | `station.power_watts` |
| `PANCETTA_CAT_PORT` | `rig.interface.port` |
| `PANCETTA_CAT_BAUD` | `rig.interface.baud_rate` |
| `PANCETTA_AUDIO_INPUT` | `audio.input_device` |
| `PANCETTA_AUDIO_OUTPUT` | `audio.output_device` |
| `PANCETTA_SAMPLE_RATE` | `audio.sample_rate` |
| `PANCETTA_THEME` | `ui.theme` |
| `PANCETTA_WORKER_THREADS` | Tokio worker count, default 2 |
| `PANCETTA_QSO_FILTER_OFF` | `1` disables the in-QSO bandwidth filter |
| `PANCETTA_SCOPED_FAST_PATH` | `1` forces on, `0` forces off; otherwise the probe decides |
| `PANCETTA_STUB_AUDIO=1` | Replace the cpal audio thread with a synthetic 1500 Hz tone generator. Useful for offline testing. |
| `PANCETTA_MACOS_RELAUNCH=0` | macOS only. Do not relaunch pancetta as its own microphone-responsible process; macOS then uses the launching app's microphone approval (behavior before PAN-264). |
| `PANCETTA_MOCK_RIG=1` | Force `[rig.interface].enabled = false` regardless of config. Developer opt-in: unlike plain rig-off (where rig control is off and TX is muted, `RigControlOff`, PAN-617), the mock rig still keys and transmit audio still plays. |
| `RIGCTLD_HOST` | Override the rigctld bind host. Default `127.0.0.1`. |
| `RIGCTLD_PORT` | Override the rigctld TCP port. Default `4532`. |
| `RUST_LOG` | Standard `tracing` filter. `info` is recommended; `debug` for triage. |

CLI flags (e.g. `--audio-device`, `--no-audio`) take final
priority over both config and environment.

---

## Hot reload

Pancetta watches its config file for changes while it runs: the file
given with `--config`, otherwise `~/.pancetta/pancetta.toml`. If that
path is a symlink, both edits to the file it points at and repointing
the symlink itself are picked up. Device, rig and bookmark choices saved
from the TUI go to the file the symlink points to at the moment you save.
The file's directory is watched even
while the file does not exist, so creating it later is picked up too
(when the directory itself does not exist, nothing is watched and every
change needs a restart). Changes to the config file and its symlink target
start a reload. In a watched directory, this includes changes to links in
the chain and creation of the first missing directory on the target path.
These changes are also picked up when you reach the watched directory
through a symlink.
Without `--config`, while `pancetta.toml` is absent, creating or saving
`config.toml`, `pancetta.json` or `config.json` in its directory also starts a
reload. The watcher ignores events that name an unrelated file, such as a
log beside the config, even if it shares the target's name. A save is picked
up within a few seconds. With `--config`, each save is compared with that
file's previous content.
Without `--config`, each save re-loads and validates every config file and
`PANCETTA_*` environment variable the way startup does, and the merged
result is compared with the previous one: a setting a higher-priority file
(for example `~/.config/pancetta/pancetta.toml`) overrides does not change
when you edit it in `~/.pancetta/pancetta.toml`, and an edit to that other
file is applied the next time the watched file is saved. A save made while
pancetta is starting is applied when watching begins.

Deleting the watched file is a change too. Without `--config`, the
remaining config files, environment variables and defaults then apply,
so a remote-TX consent or `tx_allow_list` entry that only the deleted
file granted is revoked live. With `--config`, the file is the whole
configuration: deleting it keeps the previous config active and shows
`Config reload failed: … — previous configuration still active`.
Editors that save by removing the file and writing a new one are read
as a save, not a deletion: while the file is missing, pancetta waits a
moment longer before reloading.

**Applied live: operational settings (Unreleased)**

- `[autonomous]`: `enabled`, `min_dx_score`, `min_multi_slot_score`,
  `pounce_min_tier`, `cq_after_idle_cycles`, `cq_no_response_switch_after`,
  `cq_direction` and `dry_run`. Decisions use the new policy on their next
  pass, within one FT8 slot under normal watcher operation. A configured
  `pounce_min_tier` replaces the numeric pounce threshold.
- `[station]`: `tx_late_max_ms`, `ptt_lead_ms` and `tx_self_parity`. The late
  cap also applies to queued frames at their final pre-PTT check. Lead and
  parity changes apply to new scheduling attempts; sleeping or keyed attempts
  retain their schedule, and active-contact parity takes precedence.
- `[rig.receive_gain_presets]`: adding, changing, removing or clearing entries
  applies on the next successful known-band crossing. Saving sends no CAT
  command. A missing preset leaves the rig controls untouched.

File permission and the operator's pause are separate. Disabling then
re-enabling `autonomous.enabled` preserves an `a` pause or Shift+Q stop and
never changes TX policy. Headless startup can enable autonomy through a later
file edit; interactive startup still needs operator opt-in. Disabling autonomy
leaves manual TX and the direct-caller reply policy unchanged. The readiness
strip and Shift+S show `AUTO OFF IN CONFIG` until the file permits autonomy.

For example, these settings can be merged into your existing configuration:

```toml
[autonomous]
enabled = false
min_dx_score = 0.8
min_multi_slot_score = 0.9
cq_after_idle_cycles = 10
cq_no_response_switch_after = 4
cq_direction = "DX"
dry_run = false

[station]
tx_late_max_ms = 2000
ptt_lead_ms = 120
tx_self_parity = "even"

[rig.receive_gain_presets.20m]
preamp_db = 0
attenuator_db = 6
```

**Applied live — remote-access revocations (security):**

- `[network.station_agent].remote_tx_enabled` — the station-agent
  channel's local consent. Setting it to `false` immediately refuses all
  remote transmission: queued remote frames are dropped and audited
  `not-armed`, and a transmission in progress stops within ~50 ms (PTT
  off). The arm record itself is kept; re-enabling consent re-allows an
  existing arm only while its arm window, authorizing capability expiry,
  TX enablement horizon and heartbeat limit all remain valid. At the earliest
  authority deadline TX is denied, even at equality. Expiry consumes the arm;
  re-enabling consent or refreshing hello authority cannot revive it.
  Capability wins tied deadlines, then enablement, then arm, with audit reasons
  `capability-expired`, `tx-enablement-expired`, and `ttl-expired`.
  Already keyed remote playback releases PTT before confirmed audio flush;
  the roughly 50 ms permission poll also depends on device and transport latency.
  To kill a client's arm,
  remove it from `tx_allow_list` (below) or disarm from the TUI.
- `[network.wsjtx_udp].enabled` / `allow_tx_initiation` — the WSJT-X UDP
  channel's own consent bit (`enabled && allow_tx_initiation`), same
  mechanics. It never arms anything and never satisfies the
  station-agent channel's consent. Only the consent bit is live: the UDP
  socket itself opens and closes on a restart.
- Removing an entry from `[network.station_agent].tx_allow_list` — the
  client's session is evicted (Noise transport dropped, hello-token JTI
  deny-listed), and it is disarmed and loses control if it held either.
  On cqdx-integrated stations (`[network.cqdx]` enabled with a token)
  the authorization poll stays authoritative: a removed entry is evicted
  immediately but is re-admitted by the next successful poll if cqdx
  still returns its edge — revoke it there too.
- `[network.station_agent].enabled` set to `false` — the relay session
  and authorization poll stop and remote TX is disarmed, live.

### Station-agent local TX trust

`<key_dir>/clients/<keyId>.pub` is the station-local TX trust root. Each file
contains a raw 32-byte Ed25519 device public key.
`pancetta trust-client <keyId> --key-file <path>` creates the `clients/` directory with mode 0700 and its file
with mode 0600 on Unix. The input can be raw bytes, base64 or base64url text.
Compare the 12 printed device-key words with the client's own words before it
transmits. Existing files require `--force` for atomic replacement. Windows
uses inherited per-user directory ACLs rather than POSIX modes.

`pancetta untrust-client <keyId>` removes the file. Removing an absent file is
safe. The next local trust refresh disarms that client and the TX
worker drops queued frames or aborts a keyed frame on its next recheck. It
remains admitted for read and status; remove its cqdx edge or static
`tx_allow_list` entry to revoke admission too.

The live `tx_arm_allow_list` is the explicit intersection
`txArmSet = localTrust ∩ owner edges` in cqdx mode, or
`txArmSet = localTrust ∩ static tx_allow_list` in static mode. It starts empty
in cqdx mode until the first successful poll. Both modes reread local keys
at `[network.cqdx].authorizations_poll_interval_secs` intervals, default 45 s,
minimum 10 s. Static refreshes read the current admission list, respecting
live config removals. Cloud mode retains the last successful admission and
owner-edge sets on fetch failure, but refreshes their intersection with local
keys every interval, including while a cloud request is stalled. Local
revocation does not depend on cqdx availability.

**Explicitly restart-required (a diagnostic says so on save):**

- Autonomous `slot_parity`, `needed_means`, `unattended_policy`,
  `max_concurrent_qsos`, `tx_offset_hz`, `qso_stall_switch_after`, `hold_when_busy`, `frequency.*`,
  `listen_cycle.*`, `band_hopping.*`, `band_plan` and `priorities.*`.
- Station identity and `power_watts` (log metadata), and every rig setting
  except receive gain presets, including hardware bindings, band plans and
  protection settings.
- Adding a `tx_allow_list` entry, `station_agent.enabled = true` on a
  disabled station, and the station agent's `relay_url`,
  `pairing_api_url`, `pairing_origin`, `key_dir` and `audit_log_path`.
- `[network.remote_gateway]` changes take effect on restart, including
  `auth_token` and `allowed_origins`: until pancetta restarts, the
  running gateway still accepts the old token and origins and keeps
  clients that are already connected.
- Every other key: `[audio]` device names, `[rig.interface]`,
  unlisted `[station]` and `[autonomous]` keys, `[ui]`, upload/logging settings, …
  Nothing outside the live list above is applied to a running process,
  not even to its in-memory copy of the config; restart pancetta to
  enforce them. Changes outside the live allowlist are restart-required;
  a restart applies `[ui] theme`, `[ui.accessibility] high_contrast` and
  `[ui.waterfall]` (see `[ui]` — TUI behaviour above). (`[station].callsign`,
  `[station].grid_square` and `[autonomous].slot_parity` in particular
  can never change under an in-progress QSO.)

When a reload succeeds you see a `Config reloaded` line in the TUI
diagnostics, plus one line per security action and, when other keys
changed, `Saved changes take effect after a restart: …` naming them. A
misspelled or unrecognized key shows a `Config warning: …` line on the
save that introduces it; that key has no effect. Otherwise a save that
changes nothing shows nothing. When a reload fails (typo, schema violation), the
previous config stays active and
`Config reload failed: … — previous configuration still active` shows
in the TUI diagnostics.

To revoke a suspect remote client step by step, see
[RUNBOOK.md → Revoking a suspect remote client](RUNBOOK.md#revoking-a-suspect-remote-client).

---

## Pancetta data files

All persistent state lives in the data directory: `~/.pancetta/` unless
`--data-dir` names another. The paths below use `~/.pancetta/`; with
`--data-dir`, the same files are in that directory instead. An explicit
`[network.station_agent] key_dir` or `audit_log_path`, `[audio.recording]
directory`, `[database] adif_backup_directory` or `[decode_history]
directory` still wins over the data directory, and `~` inside a config
value still means your home directory.

Before upgrading, stop all writers and follow [Upgrade and rollback](UPGRADING.md).
Pancetta keeps up to seven changed startup snapshots of qsos.adi by default.
These copies do not include contacts logged since the latest startup.
Preserve the whole stopped installation before upgrading, including configuration
and external keys.

### QSO log files

| File | Role | Recoverable? |
|---|---|---|
| `~/.pancetta/qsos.adi` | Durable, append-only ADIF source of truth. Point WSJT-X / N1MM / LoTW / eQSL at this file directly. | Startup snapshots omit contacts logged since startup. Back this up. |
| `~/.pancetta/qso.db` | sqlx-backed query index. Rebuilt from ADIF on startup if missing or if its contacts differ from the ADIF; writes `qso.db.new` and swaps it in. | Yes — safe to delete; the next run will replay ADIF into a fresh index. |
| `~/.pancetta/qso.db.pre-rebuild[.N]` | Previous index kept when it held contacts ADIF lacked or could not be read. | Yes, safe to delete. |
| `~/.pancetta/qso.db.pre-migration`, `qso.db.pre-migration-wal` | Legacy index copied before the first migration. | Keep until migration is confirmed. |
| `~/.pancetta/qsos.adi.bak`, `qsos.adi.bak.N` | Your logbook as it was before a `pancetta import` or `--undo` changed it. | This *is* the recovery copy. |
| `~/.pancetta/qsos.adi.lock` | An empty file. Pancetta's logging and `pancetta import` lock it while writing `qsos.adi`, so they take turns. This is the per-write lock. | Yes — safe to delete while nothing runs. |
| `~/.pancetta/pancetta.lock` | An empty file. A running station (no subcommand, or `run`) locks it from startup until it exits, so a second station on the same data directory refuses to start with `another pancetta is running (pid N)`. Subcommands such as `import`, `export` and `doctor`, `--wav` and `--replay` never take it. The operating system releases the lock when the station exits or crashes. | Never delete it while a station runs. Safe to delete while nothing runs. |
| `~/.pancetta/pancetta.pid` | The process id of the last station that took `pancetta.lock`. The refusal message reads it. It goes stale after that station exits, and the next station overwrites it. | Yes, safe to delete. |
| `~/.pancetta/imports/import-YYYYMMDD-HHMMSS.json` (UTC; `-2`, `-3`… if one already exists) | One receipt per import that added contacts, owner-only (0600). `--undo` reads it. Kept after the undo, marked `undone_at`. | No — `pancetta import --undo` needs it to remove that import. |
| `~/.pancetta/backups/qsos_adi_YYYYMMDD_HHMMSS_microseconds.adi` | Changed startup snapshots of the ADIF source. Seven kept by default, configurable under `[database]`. | Contains contacts only through the latest snapshot. |
| `~/.pancetta/backups/qso_backup_YYYYMMDD_HHMMSS.db` | Automatic backups of `qso.db` (every 24 h, 7 kept), regardless of the directory Pancetta was launched from. Covers the query index only; ADIF snapshots have independent retention. | Yes — same recovery path as `qso.db`. |

Durability: each `qsos.adi` record is one `write_all`, a flush and a
`sync_all` before the write returns, so a logged QSO survives a pancetta
crash immediately afterwards, and an fsync is requested for OS crash or
power loss (a disk's own write cache is outside that promise). This costs
about 1 ms per QSO. Every `qso.db` connection syncs its write-ahead log at
each commit (`synchronous = FULL`); if a power cut still leaves `qso.db`
without a QSO that `qsos.adi` holds, the next start rebuilds it from
`qsos.adi`. There are no settings for this (PAN-281).

**Migration note:** if you are upgrading from an earlier release that wrote only
`qso.db`, the first startup will automatically export every row from the old database
into a fresh `qsos.adi` before switching over. No manual action required.

**Bringing in another logger's log:** run `pancetta import <file>` (add
`--dry-run` to preview). It appends only the contacts you don't already have
and backs up `qsos.adi` first. Do not copy another logger's file over
`qsos.adi`: that replaces your own contacts.

### Running a second station

Give each station its own data directory. For example, to run a 40 m
station beside the 20 m station that uses `~/.pancetta`, create its
config first:

```bash
pancetta --data-dir ~/.pancetta-40m setup
pancetta --data-dir ~/.pancetta-40m config --validate
```

Then start it:

```bash
pancetta --headless --data-dir ~/.pancetta-40m
```

That station keeps its config, logbook, logs, station keys and upload
queue in `~/.pancetta-40m`:

```
~/.pancetta-40m/
  pancetta.toml          config (unless --config names another file)
  pancetta.lock          locked by the running station; never delete it while a station runs
  pancetta.pid           pid of the last station that took the lock
  qsos.adi  qsos.adi.lock  qso.db*  imports/  backups/
  logs/
  agent/  agent-audit.log
  upload_outbox.json
  session_state.json  tui_state.json  tx-log.jsonl*  tier_cache.json
  contest_serial.txt  callsign_seed.txt  recordings/  history/
```

Each data directory runs one station at a time. A second station started
on a directory that already has one running exits with status 1 and
prints:

```
Error: another pancetta is running (pid 4242) with data directory /home/op/.pancetta
Stop it first, or give this station its own directory with --data-dir.
```

Two spellings of one directory (a relative path, `..`, a symlink) still
point at one lock file, so they are refused too. Maintenance commands run
beside a station on the same directory, for example
`pancetta --data-dir ~/.pancetta-40m export`. Commands that print a
follow-up command, such as `config --validate` and `identity`, include
`--data-dir` in it when you gave one.

The two stations still need separate rigs, audio devices and listener
ports. Pancetta does not check those.

### TX log

| File | Role | Safe to delete? |
|---|---|---|
| `~/.pancetta/tx-log.jsonl` | One JSON line per transmitted frame, appended (and fsynced) as the frame's audio starts. Written headless and with the TUI. A frame whose key-down the rig never confirmed keeps its line; a `tx.ptt` warning in the log marks it (PAN-643). | Yes — an operating record only; not used by pancetta at runtime. |
| `~/.pancetta/tx-log.jsonl.1` … `.7` | Rotated archives, `.1` newest. Rotation happens before an append that would push the active file past 8 MiB; a bundle is never split across files. At most 64 MiB in total. | Yes — an operating record only; not used by pancetta at runtime. |
| `~/.pancetta/tx-log.jsonl.rotating` | The active file mid-rotation; normally absent. A rotation that fails (for example another program holds the file open on Windows) puts it back and pancetta keeps appending to the active file without shifting or dropping archives; one left by a crash holds records and is moved to `.1` by the next rotation. | Yes, but it holds the most recent records before the archives. |

Each line:

```
{"v":1,"utc":"2026-10-18T14:30:15.012345678Z","mode":"FT8","dial_hz":14074000,"offset_hz":1500.0,"text":"CQ W5AU EM10","origin":"Local","qso_id":null}
```

| Field | Meaning |
|---|---|
| `v` | Record schema version, `1`. |
| `utc` | When the audio output started playing the frame: the instant pancetta's audio thread saw the output callback take the frame's first sample (RFC 3339, UTC). If pancetta cannot confirm that within 100 ms, or the audio was not played, it is the moment the audio was handed to the audio output, and the app log has a WARN line saying so. The same instant as the TUI Band Activity row. |
| `mode` | `"FT8"`, `"FT4"` or `"FT2"`. |
| `dial_hz` | Effective TX dial in Hz, split-aware (the split dial when split is active, otherwise the RX dial). `null` when no dial is known yet (rig not reporting, rig-less dev modes). |
| `offset_hz` | Audio offset in Hz. RF = `dial_hz + offset_hz`. |
| `text` | The exact message transmitted. |
| `origin` | `"Local"` or `"Remote"` (station-agent remote operation). Per frame: in a multi-TX bundle that mixes local and remote streams, each item keeps its own origin. |
| `qso_id` | The QSO this frame belongs to; `null` for CQ / manual / test frames. |

A record means the frame's audio was accepted for output while PTT was keyed.
It does not mean the whole frame went out: an operator abort or remote disarm
mid-frame still leaves the record, and a mid-slot re-key with fresher text
adds a second record. Frames refused before PTT, denied at the last
authorization check, or whose audio could not be enqueued get no record. The
items of a multi-TX bundle each get a line and share one `utc`.
A frame whose audio pancetta saw discarded before it played (for example a
re-key while the output device had stalled) still gets a record, stamped
when its audio was handed to the output; the app log's `WARN` line names it.

Durability: each append is one `write_all` followed by `sync_data`, so a
record survives a pancetta crash immediately afterwards, and an fsync is
requested for OS crash or power loss (a disk's own write cache is outside
that promise). A write failure never stops TX; it logs an `ERROR` line
carrying the frame text. `--replay` opens no TX log. There are no settings
for this file.

### Decode history

| File | Role | Safe to delete? |
|---|---|---|
| `~/.pancetta/history/YYYY-MM-ALL.TXT` | One WSJT-X style ALL.TXT file per UTC month: every decode pancetta showed and every frame it transmitted, appended as they happen (Tx lines when the audio starts). Files older than `[decode_history]` retention (12 months by default) are deleted at startup and at each new UTC month. See the `[decode_history]` section above. | Yes — pancetta never reads it. |

### Decode-window recordings

Decode-window WAVs exist only on a station whose config sets
`[audio.recording] auto_record = true`. They land in `<data-dir>/recordings`
unless `audio.recording.directory` names a path (see the `[audio.recording]`
section above).
Releases before this setting existed recorded every window into
`~/.pancetta/recordings` unconditionally; upgrading does not touch those
files, and deleting them reclaims the space (the directory was capped at
10 GB). The `raw48/` subdirectory holds raw 48 kHz captures
(`raw_capture_minutes`), which the decoder corpus tools skip: they read only
top-level files or only 12 kHz mono files.

---

## Where to look next

- The complete generated schema is
  [`pancetta-config/defaults.toml`](../pancetta-config/defaults.toml); the
  annotated source of truth is the Rust structs under
  `pancetta-config/src/`.
- Rust types and validation logic live under `pancetta-config/src/`.
- See [`docs/ARCHITECTURE.md`](ARCHITECTURE.md) for how config flows
  through the coordinator.

## DX tiers, alerts and watchlist

`[autonomous].pounce_min_tier` is optional. When set, it replaces both numeric
pounce score thresholds with tier admission. Rarer tiers win first, and the
weighted score breaks ties within a tier. All other pounce gates still apply.
Omitting it preserves score-based pouncing. Pins never cause or boost TX.

| Name | Rank (lower is rarer) | Meaning |
|---|---|---|
| `atno` | 1 | All-time new DXCC entity |
| `per_band_dxcc_new` | 2 | Entity new on this band |
| `special_station` | 3 | Special event, government, research or UN station |
| `per_band_grid_new` | 4 | Grid new on this band |
| `standard` | 5 | Ordinary station |
| `suspect` | 6 | Implausible callsign |

Each alert channel has its own `min_tier`. For example, `special_station`
admits ranks 1 through 3. Unknown names fail configuration loading.

```toml
[autonomous]
# pounce_min_tier = "atno"

[watchlist]
ttl_secs = 150
pinned = []

[alerts]
dedupe_secs = 300

[alerts.bell]
enabled = false
min_tier = "atno"
on_called = false
on_logged = false

[alerts.ntfy]
enabled = false
server = "https://ntfy.sh"
topic = ""
min_tier = "atno"
on_called = false
on_logged = false
on_health = false

[alerts.webhook]
enabled = false
url = ""
min_tier = "atno"
# Accept plain http://, loopback, private, link-local, CGNAT and unspecified
# addresses, and localhost/.local/.home.arpa/.internal/single-label names.
allow_private_targets = false
# Webhook POSTs allowed in any 60 s, summaries included (1 to 600).
max_per_minute = 10
on_called = false
on_logged = false
on_health = false
```

`ttl_secs` governs automatically remembered near-miss stations; operator pins
survive expiry and restart until removed or worked. `Shift+W` toggles a typed
or focused callsign. Pins are saved in `~/.pancetta/pancetta.toml`.

Alerts trigger on CQs meeting the channel's tier, or on any decode of a pinned
callsign. Two more triggers are off by default on every target (PAN-563):
`on_called` alerts when a decode is addressed to `[station].callsign`, and
`on_logged` alerts once when a contact is logged. A plain 73 addressed to us
does not count as a call. When one decode is both a call to us and a tier or
pin alert, a target with `on_called` sends only the called-me alert.
`dedupe_secs` suppresses repeats per channel, alert kind, callsign and band; a
logged-contact alert is sent once per contact and ignores that window. Repeat
health alerts are suppressed per condition.
Both duration fields must be at least 1. Enabled ntfy requires a non-empty
topic and an HTTP(S) server. An enabled webhook must be an `https://` URL on
a public host: plain `http://`, loopback, private, link-local, CGNAT,
unspecified and broadcast addresses (including IPv4 inside IPv6), and
`localhost`, `.localhost`, `.local`, `.home.arpa`, `.internal` and
single-label names fail validation unless `allow_private_targets = true`.
Validation does not resolve names. Instead, the webhook client checks every
address a name resolves to when it posts and connects only to public unicast
addresses, so a public name that resolves, or is rebound, to a private address
is refused at delivery and counts as a failed delivery. Without the opt-in the
webhook client also ignores `HTTP_PROXY`/`HTTPS_PROXY`, because a proxy would
resolve the name itself. URL errors never print the URL.
Bell emits terminal BEL in TUI mode. Every raised alert produces an INFO
line naming the call, entity, band and audio offset. The webhook receives
one JSON POST per alert, at most `max_per_minute` (1 to 600, default 10) in
any 60 s. Alerts over the cap are held and sent as one `decode_alert_summary`
POST (`count`, `window_secs`, `max_per_minute`, and the rarest 20 alerts)
when the window has room, or as a plain `decode_alert` when only one was
held; the summary counts toward the cap, and a paused target delays it.
Ntfy receives a JSON notification. A called-me alert reaches the webhook as a
called_me_alert payload with the caller's call, entity, band, audio offset,
SNR and decoded text. A logged-contact alert reaches it as a qso_logged_alert
payload with the call, entity, band (`"unknown"` when no rig dial was known),
mode and both reports (`null` when not exchanged). Held called-me and
logged-contact alerts lead a `decode_alert_summary` and keep their `type`
there, while held decode alerts are stripped as before. Failed requests
are logged without retry; three consecutive failures pause that target for
five minutes. Tier alerts suppress uncertain cqdx fallback evidence during
need-list outages, while locally established band needs and pins remain usable.
These settings require a restart, like existing autonomous score settings.

### Station health alerts

With `on_health = true` on an enabled ntfy or webhook target, pancetta alerts
when the station stops working and again when it recovers (PAN-564). It
watches five conditions: the rig CAT link is lost, receive audio is dead,
transmit audio is dead, the clock is skewed, and the rig has not confirmed
PTT off. A condition must last 60 s before it alerts; an unconfirmed PTT off
alerts at once. A recovery is sent once, after 60 s of health, and only after
a lost alert, so a short glitch sends nothing. After a lost alert the same
condition does not alert again until `dedupe_secs` has passed. Under
`--no-audio` receive audio is never reported, a mock or disabled rig never
reports the rig link, and an unreachable or rechecking clock neither opens
nor closes a clock alert. `--replay` sends none. Health alerts share the
three-failure pause and the webhook's `max_per_minute` with decode alerts;
while every health target is paused, a due alert waits rather than being
dropped, even if the fault clears meanwhile; its recovery then follows 60 s
after that alert if the condition stays healthy. Such a late alert's
down_secs is how long the fault lasted, the same value its recovery reports;
its message still says when the fault began. The webhook receives a
health_alert JSON payload with condition, state (lost or recovered),
down_secs, title and message; held over the cap, it keeps its type inside the
decode_alert_summary. Messages come from a fixed table and never include
URLs, file paths, error text or the station callsign.
Alerting only reads the station's health and never changes a transmit mute.
An unconfirmed PTT off during process shutdown may not be sent.

### `[alerts]`

| Key | Type | Default | Notes |
|---|---|---|---|
| `dedupe_secs` | integer, seconds (at least 1) | `300` | A target does not repeat an alert of the same kind for the same callsign and band within this window. A logged-contact alert is sent once per contact and ignores this window. A station health alert for one condition waits this long before it is sent again. Restart required. |

### `[alerts.bell]`

| Key | Type | Default | Notes |
|---|---|---|---|
| `enabled` | bool | `false` | Ring the terminal bell when an alert fires. Full-screen TUI only; `--plain` prints a line reading alert, and a headless run never rings. Restart required. |
| `min_tier` | enum (tier name) | `"atno"` | Rarest-first tier a CQ must reach to ring. Any decode of a pinned callsign rings. Does not apply to `on_called` or `on_logged`. |
| `on_called` | bool | `false` | PAN-563: also ring when a decode is addressed to `[station].callsign`, including portable and hashed forms. A 73 does not ring. Needs `enabled`. |
| `on_logged` | bool | `false` | PAN-563: also ring once when a contact is logged. Needs `enabled`. |

### `[alerts.ntfy]`

| Key | Type | Default | Notes |
|---|---|---|---|
| `enabled` | bool | `false` | Send ntfy notifications. Needs a non-empty `topic`. Restart required. |
| `min_tier` | enum (tier name) | `"atno"` | Rarest-first tier a CQ must reach to notify. Any decode of a pinned callsign notifies. Does not apply to `on_called` or `on_logged`. |
| `server` | string, http or https URL | `"https://ntfy.sh"` | ntfy server; the JSON request goes to its root and names `topic` in the body. |
| `topic` | string | `""` | ntfy topic. Required when `enabled`. |
| `on_called` | bool | `false` | PAN-563: also notify when a decode is addressed to `[station].callsign`, naming the caller, band, audio offset and SNR. A 73 does not notify. Needs `enabled`. |
| `on_logged` | bool | `false` | PAN-563: also notify once when a contact is logged, naming the call, band, mode and reports. Needs `enabled`. |
| `on_health` | bool | `false` | PAN-564: send ntfy notifications when the station stops working and when it recovers. Needs `enabled`. Repeats wait `[alerts].dedupe_secs`. Restart required. |

### `[alerts.webhook]`

| Key | Type | Default | Notes |
|---|---|---|---|
| `enabled` | bool | `false` | POST a JSON alert to `url`. Restart required. |
| `url` | string, https URL | `""` | Webhook target. Must be https on a public host unless `allow_private_targets` is set. Never printed in logs. |
| `min_tier` | enum (tier name) | `"atno"` | Rarest-first tier a CQ must reach to post. Any decode of a pinned callsign posts. Does not apply to `on_called` or `on_logged`. |
| `allow_private_targets` | bool | `false` | Accept plain http and loopback, private, link-local, CGNAT and unspecified targets (PAN-361). Applies to every alert kind. |
| `max_per_minute` | integer, 1 to 600 | `10` | Webhook POSTs allowed in any 60 s, summaries included. Alerts over the cap are held and sent as one summary. Applies to every alert kind. |
| `on_called` | bool | `false` | PAN-563: also post a called_me_alert when a decode is addressed to `[station].callsign`. A 73 does not post. Needs `enabled`. |
| `on_logged` | bool | `false` | PAN-563: also post one qso_logged_alert per logged contact. Needs `enabled`. |
| `on_health` | bool | `false` | PAN-564: POST a health_alert payload when the station stops working and when it recovers. Needs `enabled`. Repeats wait `[alerts].dedupe_secs`. Restart required. |

## Never-call list

`[never_call]` lists stations pancetta never calls or answers (PAN-565). It
covers the autonomous pounce, the automatic answer to a station calling us,
a reply to our own CQ, manual calls (Space, Callers Enter, `Shift+H`), remote
calls from the station agent and WSJT-X UDP, queued manual calls and
keep-calling re-sends. A contact the station has already answered finishes.
The list only removes transmissions; it never relaxes another gate.

```toml
[never_call]
# Stations pancetta never calls or answers. An exact call also covers its
# portable forms (DL1ABC covers DL1ABC/P and W1/DL1ABC). A trailing * matches
# a prefix (X9* covers X91AA). A contact the station has already answered
# finishes. Default: empty.
calls = ["DL1ABC", "X9*"]
```

Entries are trimmed and uppercased. Letters, digits and `/` are allowed, plus
one `*` at the end. An empty entry, a bare `*`, a `*` anywhere but the end, or
any other character fails loading with
`Invalid value for field never_call.calls`. A station that is also pinned in
`[watchlist]` keeps its alerts but is never called; `pancetta config
--validate` prints one `WARNING:` line per such call.

In the TUI, `Shift+E` adds the focused or typed callsign or prefix* (PAN-589).
It applies at once: the shared list refuses the station on every transmit
path before the file is written, including a frame already queued in a
multi-frame bundle, which is dropped while the other frames still go out.
The entry is then appended to the file's own `[never_call] calls` array,
keeping its comments and every entry already there, so it survives a restart.
If the save fails, or the config file is not TOML, a warning says the
station is blocked only until pancetta restarts. `Shift+E` only adds;
removing an entry is a file edit that applies at restart. Band Activity marks
a listed row with `⊘` in front of the call, and the station card shows
`⊘ never call` and, in place of `Space=call`, why Space will not call it.

## Contest scoring

Contest scoring is off when `[contest]` is absent. It is startup-only and
applies to new manual attempts within the configured UTC periods. It does
not enable autonomous contest operation or change general duplicate admission.

```toml
[contest]
instance_id = "KSQP-2026-W5AU"
profile_id = "us-state-qso-party"
rules_id = "ksqp-ft-2026"
operator_region = "TX"
periods = [
  { start = "2026-08-29T14:00:00Z", end = "2026-08-30T02:00:00Z" },
  { start = "2026-08-30T14:00:00Z", end = "2026-08-30T20:00:00Z" },
]
```

For South Carolina fixed digital, use a separate instance and
`rules_id = "scqp-digital-fixed-2026"`. For example:

```toml
[contest]
instance_id = "SCQP-2026-W5AU"
profile_id = "us-state-qso-party"
rules_id = "scqp-digital-fixed-2026"
operator_region = "SC"
periods = [{ start = "2026-02-28T15:00:00Z", end = "2026-03-01T02:00:00Z" }]
```

Regions are US state/DC codes, Canadian province/territory codes, or `DX`.
Period ends are exclusive. Use a new instance id for each edition or entrant;
conflicting logged rules, entrant or periods make its score unavailable.
Set `[contest] enabled = false` to disable explicitly, then restart.

The score strip shows local claimed score, multiplier count, trailing-hour
rate, scored contacts, dupes, pending and excluded contacts. Kansas has no
multipliers and displays `n/a`. SC requires explicit partner county/state
facts. Standard ADIF `STATE` and `CNTY` or the versioned contest application
evidence provide them. A grid or QRZ lookup never supplies a county.
SC's Field Day exchange is not implemented here; grid-only SC contacts stay
pending. Historical contacts without an explicit contest instance stay outside
scoring. Duplicate contacts remain loggable. See
[contest scoring rules and persistence](superpowers/specs/2026-11-05-contest-scoring.md).
