# Troubleshooting

[← Back to the README](../README.md)

### Make a support bundle for a bug report

`pancetta support-bundle --output pancetta-support.tar.gz` writes one
owner-only `.tar.gz` (0600 on Linux and macOS; on Windows the file takes the
folder's permissions) with everything a bug report needs:

- `doctor.json` — an offline `pancetta doctor --json` report. The rows that
  would use the network, audio devices or the rig say `not checked`; run
  `pancetta doctor` at the station for those.
- `config.toml` — the configuration pancetta loads, with every password,
  token, API key, custom-service value, the webhook URL and the ntfy topic
  replaced by `<redacted>`. An unset secret stays `""`.
- `version.txt` — version, build profile, OS and data directory.
- `logs/` — the `pancetta.log` files changed in the last 24 hours, at most
  20 MiB in all, newest lines kept.
- `manifest.json` — what is in the bundle, and what was left out and why.

Redaction runs twice: the known secret fields are replaced, and then every
loaded secret value is removed from every file, raw or escaped, together
with your home directory path and its name. Your callsign, grid square,
ClubLog email and service user names stay, because they help diagnose login
and upload faults. If the config file cannot be parsed, its text and the
logs are left out (the secrets in it could not be read), the manifest says
so, and the command still exits 0. A secret is found only as written in the
config or JSON-escaped: one that a log wrote base64- or URL-encoded is not
found. Nothing is uploaded, an existing file is never replaced, and the
command opens no network socket, audio device or rig. Look through the
bundle before you attach it.

### pancetta exits at startup with `config file … failed to load`

A config file pancetta found exists but does not parse (syntax error,
wrong value type) or cannot be read; the error names the file and the
line. Run `pancetta config --validate` to see which file(s) pancetta
reads (the search order is in [`CONFIG.md`](CONFIG.md#where-pancetta-looks-for-its-config))
and fix the named file, then validate again. `pancetta setup` repairs only
`~/.pancetta/pancetta.toml`: on save, it keeps that broken file as
`pancetta.toml.bak` (or the next free `pancetta.toml.bak.N` if that name is
taken) and writes a fresh one. It does not repair files in
other search locations. pancetta no longer
falls back to all-default settings (callsign N0CALL) when a file is
broken, so unattended/systemd hosts fail to start until it is fixed.

### "Audio init failed" appears in the TUI status

Most often: cpal can't find the input device named in your config.
Run `pancetta test-audio --list` to see the names cpal sees and copy one
verbatim into `[audio].input_device`. Wireless USB CODECs sometimes
present a transient name on first plug-in; unplug, replug, restart.

### No decodes appear, even with strong signals

1. Confirm audio is actually flowing: the audio-level meter on the
   bottom-right of the TUI should bounce when stations are on. If it's
   flat, your input device is wrong or muted at the OS level.
2. Confirm slot timing: FT8 slots are aligned to UTC second `:00` and
   `:15` etc. If the host clock is more than ~1 second off, decodes will
   fail systematically. NTP fixes this; `chrony` is the recommended
   daemon on Linux.
3. Confirm the band — set the dial on your rig (CAT auto-syncs at
   startup), or use the `=` / `-` band keys in the TUI. Listening on the
   wrong band against a CW segment looks identical to "no signal" from
   the decoder's point of view.

### `Call X failed: duplicate QSO`

Pancetta refuses to call the same station within the configured
`duplicate_checking.time_window_hours` rolling window (by default, the
in-memory check scopes this to within 50 Hz of the same frequency —
see `[duplicate_checking]` in [`CONFIG.md`](CONFIG.md)).
Adjust the window in config, or — if the prior contact was a test —
remove it from the log. Remove it from the **ADIF**, not the database:
`~/.pancetta/qsos.adi` is the durable source of truth and `qso.db` is
only a query index rebuilt from it (see
[`ARCHITECTURE.md`](ARCHITECTURE.md#asyncqsologger-pancetta)), so a
record deleted from the database alone comes back — and the duplicate
rejection with it — the next time the index is rebuilt.

With Pancetta stopped:

```sh
cp ~/.pancetta/qsos.adi ~/.pancetta/qsos.adi.bak   # always keep a copy
# Edit ~/.pancetta/qsos.adi and delete the record: everything from its
# first field through its closing <eor> tag, inclusive.
rm -f ~/.pancetta/qso.db                           # drop the stale index
```

Restart Pancetta. The index is rebuilt when missing or when its contacts
(callsign and start time to the second, including duplicate counts) differ
from the ADIF. Saving or touching an unchanged logbook triggers no rebuild.
Watch for `Index missing at ... — replaying from ADIF` or
`Index at ... differs from ADIF at ...: ...; rebuilding` in the startup log.
Deleting a record keeps the previous index as `qso.db.pre-rebuild`, then
`.pre-rebuild.1`, `.2`, and so on. These recovery copies are safe to delete.

The duplicate check is intentional — it prevents embarrassing
repeat-calls during a contest or grid hunt.

### `rigctld` won't connect

Pancetta spawns `rigctld` automatically when `[rig.interface].enabled`
is true. Check:

- The serial device path in `[rig.interface].port` exists (`ls /dev/tty.*`
  on macOS, `ls /dev/ttyUSB*` on Linux, Device Manager on Windows).
- The hamlib model number matches your radio (`rigctl --list`).
- The baud rate matches the radio's CAT port setting (38400 is correct
  for the Yaesu FTdx10 default).
- No other process holds the serial device (e.g. WSJT-X is not running).

If `rigctld` itself works (`rigctld -m 1042 -r /dev/tty... -s 38400`)
but Pancetta refuses to spawn it, check the log line that begins
`Refusing to spawn rigctld with suspicious port path` — Pancetta now
allow-lists `/dev/tty*`, `/dev/cu.*`, `COM<N>`, and `host:port` only.

### `rigctld` died mid-session

When the `rigctld` that Pancetta started exits while the station runs,
Pancetta recovers it by itself (PAN-611), including under `--headless`:

- The log gets one WARN, `Managed rigctld exited (<status>) — recovering
  rig control automatically`. TX is inhibited while the link is down.
- Within about a minute (the next 5 s health check plus the bind wait),
  Pancetta stops the dead child, unkeys, and starts a new `rigctld`.
- When CAT answers the new child, the log gets one INFO, `Managed rigctld
  recovery complete — CAT restored, TX re-enabled`, and TX is allowed
  again.

Pancetta waits instead of respawning while PTT is active, and while a
previous serial PTT line has not been confirmed low. It respawns as soon
as that line is confirmed low.

After five restarts in ten minutes Pancetta stops trying: the log and
Diagnostics say `Hamlib restarted too many times — rig control failed,
needs manual recovery`, and TX stays inhibited. Check the serial cable,
the radio's power, and the `rigctld` lines in the log, then re-apply the
rig with `i` in the TUI or restart the service.

A `rigctld` you started yourself is never respawned by Pancetta; restart
it, and Pancetta reconnects on its own.
