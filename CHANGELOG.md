# Changelog

All notable changes to Pancetta are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

- PAN-686: a manual key-down (`p`) held across a host suspend is now unkeyed within about a second of the wake on Linux and macOS. The 14 s PTT safety watchdog counted keyed time on a monotonic clock that stops while the host sleeps, so a rig keyed 3 s before a 60 s suspend stayed keyed for up to 11 more seconds after the wake. The watchdog now stamps each key-down on both the monotonic and the suspend-aware clock and forces PTT off when either passes 14 s; its `PTT SAFETY WATCHDOG` log line now shows both readings. A wall-clock step moves neither clock and changes nothing. Windows is unchanged, because its suspend-aware clock falls back to the monotonic one (PAN-687). Verified with injected clocks on a mock rig only; a real suspend on hardware remains an open check.
- PAN-618 (Experimental): `[rig.ptt] method = "vox"` now transmits through an audio-keyed interface. Pancetta plays the TX audio and sends no PTT command anywhere: no `T 1` or `T 0` to rigctld, no serial or CM108 line, and nothing to the mock rig. Validation accepts it with CAT on or off and needs no `rig.ptt.device`; the hint for unimplemented methods now also offers `"vox" to key on audio`. With `[rig.interface] enabled = false`, an explicit `"vox"` lifts the PAN-617 rig-off mute (not under `--replay`); set the dial with Shift+F, and the band-plan gate checks it plus the audio offset. With CAT on, CAT still sets frequency, split and the optional data mode, and a VOX connect checks that PTT is off instead of sending `T 0`; shutdown sends no direct `T 0` once a VOX Hamlib generation is installed. Shift+Q silences a VOX station at the next output callback, without waiting on the TX worker, and audio queued before the halt never plays, even after TX is re-enabled. `pancetta doctor` reports `[PASS] rig / rigctld  keys on audio (VOX); dial set by hand` for a CAT-off VOX profile, `pancetta setup` offers `VOX (the interface keys on audio)`, the TUI Rig Config picker offers `VOX`, `p` while idle explains that the interface keys on audio, and `test-rig --ptt` reports `PTT test: skipped (the interface keys on audio)`. No VOX interface has been tested; VOX hang time and audio level are left to the operator. Verified by unit and integration tests only.
- PAN-614: the station-local audit log now records `HelloGranted` with client key id, scopes and token `jti`, `ControlChanged` on every controller transition (old and new controller when control is taken; the releasing key id and cause on a `releaseControl`, controller disconnect, capability expiry or clear, or control-channel loss), and `Retuned` with the client key id and forwarded frequency. PAN-96 evictions stay log-only. Each kind retains its own bounded rate limit and summary. Verified by unit tests only.
- PAN-648: internal only. The default `dev` profile (`cargo build`) now compiles `pancetta-ft8` without overflow checks or debug assertions. Other workspace crates keep both checks in `dev`. `[profile.test.package.pancetta-ft8]` turns both back on, and `build_profile_checks_tests` fails if that override is removed. On the 13 in-repo FT8 recordings at an unlimited budget on one worker (AMD Ryzen 9 5950X, 7 alternating rounds), the development build used a median 10,383 ms of decode CPU against 10,282 ms for release, a median per-round ratio of 0.994. With both checks on, the ratio was 1.018. Every run delivered the same 73 decodes. PAN-588 measured a 27 % gap. Decoder changes since then had already narrowed it on this commit. A collector built with the default `dev` profile now reports `debug_assertions: false`. PAN-688 tracks the wording of the development-build warning. The Raspberry Pi 5 was not measured. No station config or output change.
- PAN-617: With rig control off (`[rig.interface] enabled = false`, the default) and no developer TX opt-in (`PANCETTA_MOCK_RIG=1`, its case-insensitive `true` alias, or `--test-tx`), the fail-closed `RigControlOff` gate blocks PTT and transmit audio. Before this fix the mock rig accepted PTT and the worker played the audio, which could key a VOX or SignaLink-class interface. Both developer opt-ins bypass the rig-off mute. When the rig-off mute is active, the TUI shows a rig-off status message for `c`, Space when it dispatches `CallStation`, and F4 tune. Manual PTT reports the same reason when rig-off is the first applicable mute cause. The readiness strip includes a `◌ RIG CONTROL OFF` notice. If no higher-priority fault applies, it reads `■ RX ONLY` and `--plain` reports receive-only operation. `pancetta doctor` explains the decode-only mute and names the opt-ins. This amends the PAN-115 decision in `docs/DECISIONS/tx-scheduling.md`. Verified with unit and worker tests.
- PAN-644: a transmission interrupted by a host suspend is now abandoned on wake instead of resuming out of the slot. On Linux and macOS the playback waits ran on a monotonic clock that stops while the host sleeps, so a frame suspended 4 s into its 12.64 s playback kept the rig keyed on wake, replayed the remaining audio at an arbitrary point in the slot and reported the frame as sent; the rig also sat keyed through the whole suspend. The TX worker now samples the suspend-aware-minus-monotonic gap from each key-down (Linux `CLOCK_BOOTTIME`, Apple `CLOCK_MONOTONIC`, read through the remote arm's injected clock) on every 50 ms poll of the Step 6/8 waits, the tune wait and the drive-calibration segment wait, and at each terminal sample; a gap of 250 ms or more means the host slept. On wake the worker unkeys within one 50 ms poll (about 1 s at the rig route), flushes the unplayed audio through the bounded PAN-642 stop flush, and settles every attempt as not sent; a pre-slot suspend settles the frame as unaired with no flush; an interrupted tune takes the existing stop sequence with no frame outcome; an interrupted drive calibration unkeys, flushes once, saves nothing and reports `Drive calibration stopped — host suspended; nothing saved`. A wall-clock step alone moves neither clock and keeps the PAN-483 rule: a playing frame still finishes and reports as sent. A suspend that also expires the remote arm keeps the audited disarm outcome, and a queued superseder stays queued. The 20 base abort-golden cells are unchanged; two new playback cells match their operator twins. No sleep inhibitor is taken, and the detector never fires on Windows (PAN-687). Verified with injected clocks against the simulated rig route and model audio ring only; a real suspend on hardware remains an open check, as does the rig's behaviour during the suspended interval itself.
- PAN-621: internal only. The unused LoTW website client in `pancetta-dx` (login, web upload and report download) is removed, with reqwest's `cookies` and `multipart` features, which only it used. No command or setting used it. `pancetta import-confirmations` and LoTW upload through TQSL (`[network.lotw]`) are unchanged.
- PAN-632: A CQ contact whose RR73 aired now logs as completed when the courtesy-73 wait expires without a later repeated R-report. An unaired RR73 still times out unlogged. Verified by automated tests only.
- PAN-679: internal only. `pancetta-research` scorecards' curated and chrono-replay tiers gain `baseline_cache_schema`, the jt9 baseline cache schema their truths came from. `compare` now prints `BASELINE CACHE SCHEMA MISMATCH:` ahead of every delta, naming each shared tier whose two scorecards were scored on different jt9 baseline cache schemas. A tier with neither `baseline_cache_schema` nor `truths_with_annotations` counts as pre-PAN-607, so a stored pre-PAN-607 card compared with a fresh one is flagged instead of crediting newly matched annotated truths to the decoder. Exit codes and the gate arithmetic are unchanged, and output for two cards on the same schema is identical. Verified by unit and CLI tests only.
- PAN-626: internal only. Unused private code and imports now fail the build in every workspace crate except `pancetta-research`, the `pancetta-tui` library and the `pancetta` library and binary; those last three follow in PAN-676. The cleanup removes four unused FT8 parser helpers and other private leftovers in `pancetta-ft8`, `pancetta-config` and `pancetta-qso`. The stable FT8 API stays the same.
- PAN-600: FT4 a-priori retries now run after ordinary attempts and only while the decode budget lasts. On synthetic busy slots with my call and 20 recent calls, Eco fell from 203–208 ms to 19–28 ms and Standard from 262–273 ms to 252–253 ms per slot on a loaded x86 host at four threads. Eco runs no FT4 AP retries; on busy Standard slots the ordinary sweep can consume the budget before AP retries start. On an AP-dense set, delivered texts at Eco and Standard fell from 13 to 11, while FT4 Deep and Max (800 ms) delivered as many as before. Candidates within 31.25 Hz of the QSO partner are retried first. Unlimited FT4 decodes, including AP decodes, are unchanged. FT8 and FT2 are unchanged. FT4 debug stage reports gain `ap-retry` and `ap-retry-work` rows. Measured on synthetic slots; Raspberry Pi and off-air corpus qualification remain pending.
- PAN-684: Re-sending a late RR73 now keeps the PAN-673 wait for the partner's 73. If the operator re-sends the RR73 with the resend key or Space while the first one is still queued a slot or more late, the wait now runs from the replacement RR73's scheduled slot, and its start does not move. Before, the queued RR73's not-sent report dropped the extension and the replacement's schedule was ignored, so the contact could retire before the 73 arrived. A re-send while pancetta is not waiting for a 73 creates or extends no wait. Verified by unit tests only, not on air.
- PAN-649: When a frame switched at key time to a fresher message for the same contact, the request that produced that message could be consumed while the frame waited for its slot or played. The frame it replaced was then never handed back to the QSO engine. A refused frame (remote arm went stale, disarmed before its slot, audio not queued, operator halt) also left the contact with no outcome or a missing rollback, and a later identical frame was dropped as "already sent via pivot". The worker now settles both: an aired frame rolls back the frame it replaced, and a refused one reports one failure and rolls back both. Verified by unit and worker-harness tests only, not on air.
- PAN-685: documentation only. `docs/decoder-comparison.md` no longer credits the Task W1.4 LLR-whitening change with +56 recovered truths. That figure compared the corrected whitening switched on against switched off. Against the decoder it replaced, the gain on all 200 hard-200 recordings is +7 of 9,094 (95% CI [−3, +18]), which is not distinguishable from zero. Whitening stays off by default. No decoder behavior changed.
- PAN-674: documentation only. `docs/decoder-comparison.md` now gives hard-200 recall against jt9 as 59.8% (5,437 of 9,094), measured 2026-12-30 with jt9 truth for all 200 recordings. The earlier 62.5% covered only 45 of them; on those same 45 the figure is now 62.7%, so recall did not drop. The novel-decode count is corrected from 4,956 to 789. No decoder behavior changed.
- PAN-607: internal only. `pancetta-research`'s `baseline` no longer keeps jt9's annotation tokens in the cached truth text. A jt9 line ending `CQ KB8CR EM79 ... ? a1` is now cached as `CQ KB8CR EM79` with `annotations: ["?", "a1"]`, so `eval` can match it. A `?` counts as an annotation only when an `aN` token follows it, as jt9 writes it, so a free-text message ending in `?` keeps it. The baseline cache schema is now 2: `baseline` and the `baseline_parallel` example rebuild older caches without `--force`, and `eval`'s curated and chrono-replay tiers refuse them. Their scorecards gain `truths_with_annotations` and `annotated_truths_recovered`. The published hard-200 recall (62.5%) was scored before this fix, and `docs/decoder-comparison.md` now says so; its re-measure is PAN-674. Verified by unit tests.
- PAN-675: internal only. `scripts/live_recall.py truth` now keeps a free-text message's trailing `?` in the truth text. jt9's `?` moves into `annotations` only when an `aN` token follows it, as jt9 writes it and as PAN-607's parser does. Before, a jt9 line `WHO IS THAT ?` was imported as `WHO IS THAT` with annotations `["?"]`. The committed live-air manifests do not change, and the published PAN-533 recall is unchanged. Verified by unit tests only.
- PAN-656: FT8 decode DT now uses WSJT-X's scale in Band Activity, in the WSJT-X UDP `Decode` message sent to GridTracker and JTAlert, and in `ALL.TXT`. A station whose signal starts 0.5 s after the slot boundary now shows 0.0, as in WSJT-X; before, it showed about +0.5 s from the native decoder or +0.66 s from ft8_lib, so pancetta's rows and decodes ingested from WSJT-X were on different scales. FT4 and FT2, the remote console, and the DT the decoder and autonomous scoring use are unchanged. Verified with unit tests and synthesized audio only, not on air.
- PAN-663: Bash flag completion now works after `doctor>out` and after `> out.txt doctor`. A redirect inside `--config a>b.toml` also leaves `doctor --j` completing to `--json`.
- PAN-673: A deferred RR73 now gets three live-mode slots from its scheduled slot for the partner's 73; an on-time RR73 keeps the PAN-631 wait. An unanswered deferred RR73 retires up to two slots and a decode margin later (capped at three extra slots). Station logs record `PAN-673: RR73 for QSO <id> scheduled <lead> ms after the R-report decode; the wait for the 73 is extended by <extension> ms` for each extension. Verified by unit tests only, not on air.
- PAN-645: a reply requeued after a bundle frequency conflict now keeps its own slot parity. When a fresher reply for one contact in a multi-stream transmission arrived mid-slot and its offset was too close to another stream to re-encode the bundle, pancetta requeued the reply alone with no parity. Under the default Auto self-parity it then went to the next slot boundary, the other station's window. There the DX-parity check held it, losing a cycle, or, with no recent sighting of that station, it transmitted over the station's reply. The reply now keys in a slot of its own parity. Verified by unit tests only, not on air.

- PAN-651: a spot call no longer retunes the rig behind a key-down that was queued while a PTT-off was in flight. Once the rig acknowledged that PTT-off, pancetta read the rig as not keyed until it handled the queued key-down, up to one CAT round trip, so a spot call in that window sent its retune, which reached the rig after the key-down, while transmitting. The keyed state now holds until the queued key-down is handled, so the spot call waits with `Queued: QSY to <band> <MHz> MHz after this frame, then call <call>` and retunes after the next PTT-off. Band hop, mode retune, remote QSY, the TX badge and the `p` key read the same state, and the PTT safety watchdog's forced unkey follows the same rule. Verified with a mock rig only, not on air.
- PAN-668: If rig control does not accept `p`'s PTT-off, `p` now shows the same warning as `Shift+Q`: `PTT-off was not delivered to rig control. The safety watchdog tries to unkey the rig after 14 s keyed; if it is still transmitting, unkey it at the rig`. The old line promised an unkey within 14 s of key-down. The watchdog only tries after 14 s keyed and retries every second while the rig rejects it. With no rig control running (as in `--replay`), `p` during an autonomous frame still aborts the frame but sends nothing to the rig and shows no warning. Verified with unit tests only, not on air.
- PAN-631: after sending RR73, pancetta now waits three slots of the live mode for the 73 instead of a fixed 30 s: 45 s in FT8, 22.5 s in FT4 and 9.6 s in FT2. The wait counts from the R-report decode. In FT8 the 73 is due about 30 s after that decode, so a 73 decoded a few seconds later in its slot than the R-report could find the contact already timed out, and nothing was logged. The wait is shorter than before in FT4 and FT2. Nothing transmits during the wait. Other states keep their 30 s timeouts. Verified by unit tests only.
- PAN-666: `h`, and `g` landing on Disabled, now unkey a carrier keyed with `p` at once. Before, both only set the TX worker's abort flag and stopped CQ and tune, so a manual key-down, which has no worker frame to abort, stayed on the air until the 14 s PTT safety watchdog forced it off. Now both send PTT-off as soon as the rig reads keyed, as `Shift+Q` does, and the TX badge clears with it; `--plain` `stop` takes the same path. If rig control does not accept the PTT-off, `Shift+Q`'s warning line shows: `PTT-off was not delivered to rig control. The safety watchdog tries to unkey the rig after 14 s keyed; if it is still transmitting, unkey it at the rig`. With nothing keyed, or with no rig control running (as in `--replay`), `h` and `g` send nothing to the rig and show no warning, as before. `g` landing on Respond-only or Full does not unkey. Verified with a mock rig only, not on air.
- PAN-671: Config changes inside a symlinked watched directory now reload when a second directory link or intermediate file link is repointed, a missing target directory is published, or a target is saved repeatedly. Unrelated sibling writes still do not reload. Verified with Linux real-watcher regressions.
- PAN-613: remote `setFrequency` and split-enabling `setSplit` now require positive, whole-hertz dials within the configured rig limits. The split TX dial must also be in band when `edge_warnings` is enabled. The peer receives `setFrequency refused — <reason>` or `setSplit refused — <reason>`. Each peer can send two immediate retunes and one every three seconds after that. Rate refusals include `rate limited, retry in N s`. Verified by unit tests only.
- PAN-601: pancetta now ignores writes to unrelated files beside the config, even when a file shares the symlink target's name. The watcher also watches the config's directory, and any write there started a reload, so a log redirected beside the config fed itself: a headless replay at debug level with its output in the config's directory logged 303 `Configuration reloaded successfully` lines and 2,692,007 `Skipping reload due to debounce` lines in 93 s, and the log reached 259 MB. The same run now logs 0 of each in 95 s, with a 28 KB log and 0.6 s of system time. Saving the config, an editor's remove-then-create save, deleting it, and repointing its symlink still reload as before, including a symlink whose target has a different file name. Repointing a link or publishing a missing target directory also triggers a reload when the changed entry is in a watched directory. Without `--config`, while `pancetta.toml` is absent, creating or saving `config.toml`, `pancetta.json` or `config.json` in that directory still reloads. The merged loader uses the first existing file in each search directory, with `pancetta.toml` first. Verified on Linux with unit tests and a headless replay.
- PAN-650: `Shift+Q` now unkeys a carrier keyed with `p` at once. Before, the emergency stop closed every TX gate and cancelled every QSO but sent no PTT-off, so a manual key-down stayed on the air until the 14 s PTT safety watchdog forced it off. Now `Shift+Q` (and `--plain` `estop`) sends PTT-off as soon as the rig reads keyed, as the SWR trip does, and the TX badge clears with it. If rig control does not accept the PTT-off, a new warning line says so: `PTT-off was not delivered to rig control. The safety watchdog tries to unkey the rig after 14 s keyed; if it is still transmitting, unkey it at the rig`. The watchdog first tries once the rig has been keyed for 14 s and retries every second while the rig rejects it, so the line promises no time and asks the person to unkey at the rig. With nothing keyed, or with no rig control running (as in `--replay`), `Shift+Q` sends nothing to the rig and shows no warning, as before. Verified with a mock rig only, not on air.
- PAN-589: Band Activity marks a never-call station with `⊘`, and the station card shows `⊘ never call` and why Space will not call it. `Shift+E` adds the focused or typed callsign or prefix* to the never-call list at once and appends it to `[never_call] calls` in the config file, so it survives a restart; a failed save is shown as a warning. A multi-frame TX bundle now drops a frame to a station listed after it was queued and still sends the other frames; a listing in the last instant before keying holds the whole bundle for that slot. Automated coverage only; not checked on air.

- PAN-534: Connected consoles now receive a live `qsoEnded` when a contact completes, aborts, fails or times out. The event carries the mapped outcome and the `QsoFailureReason` variant name as `reason`; `qsoLifecycle` is not yet advertised. Automated coverage only; not yet checked against a live cqdx console or relay.
- PAN-605: a station health lost alert sent after the fault clears now reports how long the fault lasted in `down_secs`. This can happen when every health target is paused or the webhook summary list is full. The recovery alert reports the same duration if the condition stays healthy until recovery is reported. For example, a 20 s unconfirmed PTT off reported 200 s after it began now reads `down_secs: 20`. The message still says when the fault began. Payload keys and message texts are unchanged. Verified by unit tests only.

- PAN-604: a crash in the Autonomous task no longer stops pancetta. The supervisor's restart used to panic in the main loop, because the first start had used up the TX-placement waterfall feed. The restarted task now reads the same feed, without rows left over from the downtime, so the TX-placement instrument keeps updating. The 5-restarts-per-10-minutes budget still applies; past it the Autonomous task stays down and the station runs in manual operation only.

- PAN-620: `pancetta completions bash` and `pancetta completions powershell` print tab-completion scripts for operators on the Linux (bash) and Windows 11 (PowerShell) builds; before, only `zsh` was accepted. Like the zsh script, both are generated from the binary's own command tree, so a new subcommand or flag appears with no checked-in script to update. bash completes subcommands, flags and their values; PowerShell also shows each one's first-sentence description as a tooltip. CI sources the bash script and checks that `pancetta do` completes to `doctor`. The PowerShell CI tests check the generated script text. fish is still refused. Setup steps are in the README's Shell completions section.
- PAN-660: bash tab completion now works after an option value that contains `@`, `<` or `>`. Readline splits an unquoted argument at those characters as well as at `:` and `=`, and the PAN-620 script joined only `:` and `=` back, so `pancetta --config backup@old.toml doctor --j` completed nothing and `pancetta --config a@b` wrote a subcommand name over the value. Completing a file name right after an `@` now keeps the `@`. zsh and PowerShell are unchanged. Verified by the CI bash completion test.

- PAN-625: internal only. `pancetta-audio` no longer carries the Week 0 audio-latency proof-of-concept: the auto-discovered `pancetta-audio` binary, `AudioProcessor`, `RealtimeAudioProcessor`, the simplified message-bus stand-in with its private `ComponentId`/`MessageType`, and the sinc/factory/passthrough resampler types are deleted; `latency.rs` keeps only what the station's `AudioManager` and streams use. The station's audio API is unchanged — `AudioManager`, `AudioManagerConfig`, device listing and `OutputMarkState` are untouched — and `pancetta-audio` rejoins the workspace `default-members` now that its helper binary no longer collides with bare `cargo run`. Verified by the workspace all-targets check and the crate's tests only; no audio hardware was exercised.

- PAN-636: internal only. `Ft8Config::ap_llr_magnitude` and `Ft8Config::min_ap_decode_confidence` now take effect. Before this release the decoder ignored both fields and always used 15.0 for the injected a-priori (AP) bit value and 0.55 for the AP decode-confidence floor, so a tuning sweep or A/B that set them measured nothing. Both now reach the four live AP attempt functions (AP1 to AP5, CQ, AP4 full-mask and recent-call injection). The defaults are unchanged, so decoding is unchanged unless a caller sets them; no station config key sets either field. The unused serial AP decode methods `Ft8Decoder::try_ap_decode` and `Ft8Decoder::try_ldpc_with_ap` are deleted, and the comments on the content-AP settings that said nothing reads them now name the function that does. Verified by unit and synthetic-signal tests; `python3 scripts/opt_gate.py run` was not run because this change was built without the recordings it needs.

- PAN-641: internal only. CodeQL no longer runs on merge-queue entries. It still analyses every pull request and, after merge, the commit on `main`. The queue run repeated that analysis on the same commit and uploaded it for the temporary queue ref, which nothing read.

- PAN-574: `pancetta stats` reports QSOs, distinct calls, DXCC entities, four-character grids and US states by band and in total. `--since` filters by UTC QSO date, and `--json` emits machine-readable counts. Confirmation means QSL or LoTW Y/V; an empty log reports `no contacts logged`. Removed the unused `StatisticsCalculator`, `QsoSystem::get_statistics` and `QsoError::Statistics` from the internal QSO crate. Tested with scratch logbooks only; not yet run against a live station's log.

- PAN-576: contacts Pancetta started itself now carry `<APP_PANCETTA_AUTO:4>true` in `qsos.adi`, so operators can tell automatic contacts from manual ones when they report to awards and contests. A contact is marked when autonomous mode called CQ or called the station, or when Pancetta answered a station that called it directly; a contact you started has no field. The field is kept when `qso.db` is rebuilt from the log and written by `pancetta export`. It is not sent to ClubLog, QRZ Logbook, eQSL, LoTW, Wavelog or cqdx.io, and it is not in the WSJT-X `LoggedADIF` packet or the N1MM contactinfo datagram, so those records are unchanged. A record without it means manual or unknown; records already in the log are not changed. See `docs/INTEROP.md`. Verified by automated tests only.

- PAN-578: Offline FT8 decode timing now warns `CLOCK FAST OR AUDIO DELAY` or `CLOCK SLOW` in the readiness strip, with detail in Shift+S. At least 8 stations in 5 minutes must have a median offset beyond 0.6 s; a shown hint clears at 0.5 s. SNTP takes precedence. Band, mode, audio-device and clock-step changes reset the history. Tested with synthetic signals and unit tests; not yet observed on air.

- PAN-577: the station card now shows the short-path beam heading to the focused station in whole degrees, after the distance: `JO31 8301 km 39° · CQ DL1ABC JO31 (-7) 0s`. pancetta measures it from `[station] grid_square` along the same WGS84 path as the distance, so it appears only for a station that has sent a grid; a station with no grid shows none. Headings run from `0°` to `359°`, and one that rounds to 360 shows as `0°`. While `[station] grid_square` is still the shipped placeholder `AA00aa`, the card and Band Activity show no distance and no heading, as the heard-by view already did. Set your grid to see them. Band Activity and DX Hunter show no heading.

- PAN-585: the native decoder's LDPC error corrector now gives up early on attempts it cannot recover. Every belief-propagation attempt could run 100 iterations, and almost all of them went to attempts that never converged. At iterations 10, 15, 20, 25, 30, 40, 50, 60 and 75 the decoder now counts the unsatisfied parity checks and stops an attempt whose fewest unsatisfied checks so far are above a threshold. FT8's thresholds are refit from measured attempt trajectories so that no attempt that converged in that data is cut. FT4 and FT2 are unchanged: the first FT4 thresholds lost one native decode on off-air recordings, and PAN-658 will refit them. A planned 50-iteration ceiling on fallback-sweep trials was dropped because it moved one synthetic decode by 1.25 dB. On the 13 fixture recordings at the station's 162,000-sample window, one worker, x86-64, same build with the rule off and on: the unlimited decode set is unchanged (no lost or gained decode, 0.00 dB), native decode CPU per window fell 23 % (1143 to 885 ms), and iterations spent on failed attempts fell 36 % (2,698,800 to 1,716,325), short of the ticket's target of half. The gate's budgeted loss line (a decode in every rule-off run and in no rule-on run) was empty at both budgets; median delivered decodes stayed at 72 at the 1000 ms budget and moved from 69 to 68 at 250 ms, within that budget's run-to-run spread (67-70 against 68-71). `Ft8Config::bp_early_stop` (default on, not a station setting) turns the rule off. On 40 off-air FT8 windows the unlimited decode set was unchanged (882 decodes), iterations spent on failed attempts fell 37.5 %, and median delivered decodes moved from 881 to 882 at 1000 ms and from 787 to 807 at 250 ms. A Raspberry Pi 5 kept all 854 native decodes on 21.9 % less CPU. The hard-200 scorecard recalled 5,436 of 9,094 against 5,438 before, a drop accepted for this release.

- PAN-586: the layered belief-propagation sweep now inlines its atanh step instead of calling through a function pointer once per edge. The check-node product recompute stays because the bit-identical alternative measured slower. The 13 in-repo FT8 recordings had 0 lost and 0 gained decodes, with 0.00 dB SNR and 0.00 Hz frequency difference at an unlimited budget on one worker. Median CPU per window fell from 1284 ms to 1138 ms (11.3 %) across five runs; a same-build control moved 1.4 %. Raspberry Pi 5, Apple Silicon, the 40-window off-air corpus and FT4 have not been measured here. No config or output change.

- PAN-612: the local gateway now holds a bounded number of connections, so one client can no longer exhaust the station process's file handles. It keeps at most 16 TCP connections at once, authenticated or not; a further connection is closed immediately with no bytes sent. A connection that has not sent a complete request within 5 seconds is closed; before, a client that opened a socket and sent nothing held it forever, and with `allow_network_exposure = true` any host that could reach the port could do this before any token or Origin check. A connection that fails authentication is gone by the end of the 5-second hello window. An authenticated client whose socket has accepted no data for 30 seconds is dropped when the next event for it is due, or when a write already blocked reaches 30 seconds, which frees its slot. On shutdown the gateway again waits for connections still sending their request, as `axum::serve` did before PAN-612; the station's shutdown still stops waiting for the gateway after 1 second. The limits are constants, not configuration keys, and `docs/CONFIG.md` states them. Panino and other compliant clients see no difference, and the wire protocol is unchanged. Verified with loopback tests only; not run on a station.

- PAN-615: internal only. CI runs the coordinator simulation and PTT integration tests (`--features test-harness`) and their clippy pass in a new `Workspace TX Integration` job beside `Workspace Check`, so the required `CI` check no longer waits for them after the rest of `Workspace Check`. The commands are unchanged. A push to `main` skips the heavy lanes only when its merge group also passed the new job.

- PAN-619: `[audio] sample_rate` now accepts only 48000, 96000 and 192000, the rates the receiver can use. Before, validation also accepted 8000, 11025, 16000, 22050, 44100, 88200 and 176400. `pancetta config --validate` and `pancetta doctor` passed, the station started, and then the receive worker stopped with `Audio sample rate 44100 Hz is not evenly divisible by 12000 Hz` and nothing decoded. Now `pancetta config --validate` and startup exit 1, and `pancetta doctor` fails its `audio input device` row, all with one sentence: `[audio] sample_rate = 44100 is not supported. The receiver needs a whole multiple of 12000 Hz: use 48000 (the default), 96000 or 192000.` The receive worker and `--replay` print the same sentence. Configs set to one of the three rates are unchanged. No resampler is added.

- PAN-624: removed the config setting `audio.processing.bandwidth.filter_type`, which never had an effect. Configs generated before this release contain it; they still load and validate, and list it in the one removed-settings warning (PAN-410): `1 setting in your config no longer exists and has no effect. Remove it: audio.processing.bandwidth.filter_type`. Delete the line. Internally, `pancetta-dsp` now holds only the 48 kHz to 12 kHz anti-alias decimator: its unused async pipeline, AGC, IIR and noise filters, ring buffer and sinc resampler are deleted with their dependencies (`rubato`, `biquad`, `realfft`, `num-complex`, `async-trait`, `crossbeam-channel`, `parking_lot`, `tokio`, `thiserror`, `tracing`). Receiving is unchanged: a golden test shows the opt-in FIR decimator's output is bit-identical on a recorded window.

- PAN-635: the title-bar ` TX ` badge now follows whether the rig is keyed, not only the transmit worker's start and stop messages. A manual key-down with `p` lights it at once, and a frame whose start or stop message was lost on a full queue now lights or clears it within one 2 s refresh. `p` now reads whether the rig is keyed instead of remembering its own on/off state. After the 14 s safety watchdog forces a manual key-down back to receive, one press keys again (it used to take two). During an autonomous frame or tune, `p` unkeys the rig and aborts that frame, as `h` does, without cancelling the QSO or stopping CQ. A key-down that rig control's queue refused or dropped no longer flips the next press to PTT-off. A key-down the Hamlib loop accepted and then discarded (data mode not ready, receive-gain transition, restart inhibit) still reads as keyed until the next `p` sends PTT-off. Two new warning lines: `Can't key PTT — rig control did not accept the key-down` and `PTT-off was not delivered to rig control. The safety watchdog tries to unkey the rig after 14 s keyed; if it is still transmitting, unkey it at the rig`. With TX Disabled, `p` now unkeys when the badge is lit; keying is still refused (help text: `Toggle PTT (keying blocked while TX DISABLED)`). The watchdog's forced unkey now also clears the keyed state that spot-call QSY, band hop, remote QSY, mode retune and the receive-gain sweep read, so they no longer wait on a rig that is already in receive. `--plain` prints `transmit started`/`transmit ended` from the same state, so a lost message heals there too. The badge stays lit while a PTT-off is unacknowledged, next to the readiness strip's existing stuck-PTT warning. Tested with a mock rig only, not on air.

- PAN-643: When rig control is on and the rig never confirms a frame's key-down, the frame is now reported as not sent once its audio ends. That covers a rig that answers the PTT command with an error, and pancetta's rig controller discarding the key-down before data mode is ready, during a receive-gain change, during a Hamlib restart, or when the receive-gain guard refuses it. The QSO engine retries the frame instead of counting it toward the keep-calling limit, a closing 73 that never keyed is no longer logged, and the Diagnostics overlay shows a `tx.ptt` warning: `rig never confirmed transmit: '<frame>' not sent` (`multi-TX bundle of <n> items` for a bundle). The audio still plays, and its `tx-log.jsonl` and ALL.TXT lines stay. `--replay` and the built-in mock rig are unchanged. Tested against a mock rig only; not yet checked on a radio.

- PAN-634: after the PTT safety watchdog forces the rig back to receive and the rig acknowledges, the station no longer treats the rig as keyed. Before, a manual key-down cut off at 14 s, or a rejected PTT-off that the watchdog retried, left the key-down reservation set on an idle station. The autonomous band hop then waited with `rig is keyed`, a remote `setFrequency` or `setSplit` got `the rig is transmitting`, a mode switch warned `Rig is transmitting. Check the dial for {mode}.`, a parked spot-call QSY was dropped after 30 s, and the gain sweep skipped every slot as `PTT active or pending`. This lasted until a later transmission ended normally. The watchdog's acknowledged forced-off now clears that reservation, as the command loop's acknowledged PTT-off does. Verified on the real Hamlib command loop and watchdog with a mock rig; not on a rig.

- PAN-610: a station left running for days keeps completing contacts with compound-callsign stations. pancetta used to remember every callsign it ever decoded, and once two of them shared a hash it stopped resolving that hash for good, so after a few thousand heard callsigns a compound station's reply to you showed as `<...>` and never reached the QSO. Your own callsign, your active QSO partners and an engaged DXpedition Fox now always resolve, and other callsigns resolve while they are among the 512 most recently heard; two of those 512 that share a hash still show `<...>`. A callsign heard longer ago than that is no longer remembered. `pancetta-ft8` adds `Ft8Decoder::set_station_callsign`, `Ft8Decoder::set_active_partners` and `message::LEARNED_CALLSIGN_LIMIT`; `learned_callsigns()` now returns at most 512 callsigns, oldest first, and `set_hound_foxes` replaces the engaged Foxes instead of adding to them. Simulated audio and unit tests only; not yet run on air.

- PAN-630: when pancetta has sent RR73 and the other station repeats its R-report because it did not copy the RR73, pancetta now sends RR73 again in its next slot instead of letting the contact time out unlogged. Each repeat restarts the wait for the 73 and keeps the contact's grid and both reports. A contact answers at most 3 repeats, and copies of one decode count once. An R-report from any other station is ignored. Applies to manual and autonomous contacts. Tested on the simulated band only; not yet observed on air.

- PAN-642: stopping a transmission now discards its unplayed audio. Before, after F8 (or another halt) during a frame, or F4 stopping a tune early, the rig unkeyed but the rest of the frame or tone stayed queued for output. It kept draining and aired under the next key-down: a tune started a few seconds after a halt carried the halted frame first, and an FT8 frame keyed after a stopped tune went out behind the leftover 1500 Hz tone, about 4 s late, was cut off at the end of its playback and was still reported as sent. Now the TX worker unkeys first, then sends the same confirmed audio flush a remote disarm uses, and waits at most 250 ms for the audio thread to confirm it, so a halt never waits out the frame. The same flush runs after a multi-stream supersede that falls back to a single frame. If the flush is not confirmed in 250 ms, the log says `audio flush not confirmed by the audio thread within 250 ms`. Verified on the real TX worker on the bus, applying its audio messages to a model of the output ring; not on a rig.

- PAN-588: a development build now says so. Its startup log, in every mode, has a `WARN` line directly after `Data directory:`: `Development build: decode yield is reduced. Run the release build: cargo build --release -p pancetta`. The TUI readiness strip shows the Warning chip `⚠ DEV BUILD: DECODE YIELD REDUCED — cargo build --release`, which `!` acknowledges for the session and which never changes the TX verdict; Shift+S shows the full sentence. `pancetta info` prints a new `Build profile: development` or `Build profile: release` line after `Target:`. A release build logs and paints nothing new, and `--version` is unchanged. The release workflow refuses a shipped binary whose `info` does not report `Build profile: release`. `docs/RUNBOOK.md` gains "Starting a long-running station from the release build": install with `cargo install --path pancetta --locked`, check `pancetta info`, and four steps to move a running station to a new release build. A development build decodes the same set at an unlimited budget but uses about 30 % more decoder CPU, so it completes fewer decode trials within the budget. No Raspberry Pi was measured for this change.

- PAN-533: internal only. New local tool `python3 scripts/live_recall.py` scores the shipped FT8 decode pipeline (ft8_lib and native overlapped, merged, hash twins dropped) against `jt9 -8 -d 3` truth on recorded off-air windows. It prints recall as a percentage at the preset's budget, the unlimited ceiling, recall over the message types pancetta accepts, and how many jt9 decodes each stage missed: merge, time budget, decode or candidate search. Live-air sets are committed, path-free manifests under `research/corpus/live-air/` that carry the jt9 truth inline (`list`, `truth`, `score`, `run`). Two sets ship: the 2026-12-05 23:53Z-23:57Z 20m windows from sophon (jt9 truth pending import on a host with the recordings) and the five in-repo off-air recordings (126 jt9 truths). The `opt_profile` collector example gains `--station-preset eco|standard|deep` and `--candidates`; a unit test in `pancetta` keeps the preset table equal to `apply_effort_overrides`. On the in-repo set, Linux x86_64, the shipped pipeline at Deep recovers 70 of 126 jt9 decodes (55.6%, 68 under heavier host load); most misses are decode-stage. Local-only, never run in CI. No station behaviour changes.

- PAN-564: pancetta can now tell you when the station stops working and when it recovers. Set `on_health = true` under `[alerts.ntfy]` or `[alerts.webhook]` (default `false`, restart required; the target must also be `enabled`). It watches the rig link, receive audio, transmit audio, the clock and PTT-off confirmation. A condition must last 60 s before it alerts, except an unconfirmed PTT off, which alerts at once; a recovery is sent once, after 60 s of health. A second lost alert for one condition waits `[alerts] dedupe_secs` (default 300 s). ntfy gets a fixed title such as `Station alert: receive audio is dead`; the webhook gets a `health_alert` payload (`condition`, `state`, `down_secs`, `title`, `message`) that counts toward `max_per_minute` and keeps its `type` in a held summary. Messages carry no URL, path, error text or callsign. Works with `--headless`, the TUI and `--plain`; `--no-audio` never reports receive audio, a mock or disabled rig never reports the rig link, and `--replay` sends nothing. Alerting only reads station health and never changes a transmit mute. Local mock servers only; not checked against a live ntfy server or on air.

- PAN-584: the native decoder's fallback timing search computes only the tone bins it reads. When a candidate's coarse decode fails, each of the sweep's 21 time/frequency trials used to mix the audio, window it and run a 1920-point FFT per symbol to read 8 bins; it now reads them from a per-frequency table that folds window, mix and the 8 DFT rows together (built once per trial frequency per sweep and shared by all 7 time offsets), as dot products with an AVX2 path picked at run time on x86_64. The +0.5 trial reuses the -0.5 trial's bins where the tone spacing equals the FFT bin (FT8, FT2; not FT4), and nothing is allocated per symbol or per trial. On the 13 fixture recordings at the station's 162,000-sample window, one worker, x86-64: native decode CPU per window at the unlimited budget fell 47 % (1951 to 1029 ms), fallback trials completed at the 1000 ms budget rose 63 % (19,002 to 30,961), and delivered decodes rose from 72 to 74 at 1000 ms and from 69 to 70 at 250 ms. No setting changes; the unlimited decode set is unchanged on the fixture corpus (no lost decode, 0.00 dB). The opt-in per-candidate frequency tracker keeps the FFT path, now without a scratch allocation per symbol. Not yet measured on a Raspberry Pi 5, Apple Silicon or the 40-window off-air corpus.

- PAN-583: An idle station no longer keeps one to two cores busy, with autonomous calling on or off. The autonomous component now waits for a bus message instead of polling its inbox in a loop. On a shared 32-core AMD Ryzen 9 5950X build host, 70 s of `pancetta --headless --replay assets/demo-wav` used 3.39 s of CPU (0.048 of a core), down from 57.33 s (0.82 of a core); `docs/measurements/PAN-583-idle-cpu.md` has the figures and the commands. A watchlist edit made while another part of pancetta held the autonomous engine's lock is no longer lost when a slot poll fires. Decodes are unchanged: paired replays of eight 20 m windows delivered the same count and SNR as the previous build, within the noise of the same build run twice. Not yet measured on a Raspberry Pi.

- PAN-563: alerts can now tell you when a station is calling you and when a contact is logged. Six new keys, `on_called` and `on_logged` on each of `[alerts.bell]`, `[alerts.ntfy]` and `[alerts.webhook]`, all default `false` (restart required), so existing configs send nothing new; a trigger fires only on an enabled target. `on_called` fires when a decode is addressed to `[station].callsign`, including portable and hashed forms, using the same check as the TUI "calling us" highlight: the bell rings, ntfy sends the title "DL1ABC is calling you" with the message "DL1ABC (Fed. Rep. of Germany) called you on 20m at 1500 Hz, SNR -8: K5TEST DL1ABC JO31", and the webhook receives a `called_me_alert` payload. A plain 73 addressed to you does not alert. The same station calling again on the same band within `dedupe_secs` sends nothing more, and a decode that is both a call to you and a pin or tier alert sends only the called-me alert on a target with `on_called`. `on_logged` fires once per contact when it is logged: the bell rings, ntfy sends the title "QSO logged: DL1ABC" with the message "QSO with DL1ABC (Fed. Rep. of Germany) logged on 20m FT8 (RST -12/-10)", and the webhook receives a `qso_logged_alert` payload. Both kinds share the webhook per-minute cap, the three-failure pause and the PAN-361 target guard; held ones lead the `decode_alert_summary` and keep their `type` there. A station on `[never_call]` that calls you still alerts. `--replay` keeps ntfy and webhook off for every alert kind, as before. Local mock servers only; not checked against a live ntfy server or on air.

- PAN-592: on FT8, the decoder's a-priori retries (the extra attempts that assume your call, a recently heard call or your QSO partner's call) now run after the ordinary attempts, and only while the decode budget lasts. Before, the first 50 candidates ran them with no budget check, so once callsigns had been heard the Standard preset's 250 ms native pass ran 580 ms on a Raspberry Pi 5 and 1.2-1.4 s on a Pi 4, and the rest of the candidates were skipped. Candidates within 31.25 Hz of your QSO partner are retried first. With an unlimited budget the decodes are unchanged. Eco no longer runs a-priori retries, because its 1 ms budget is spent before they start. FT4 and FT2 are unchanged. The debug stage report (`primary decode: ... stages=[...]`) gains two rows: `ap-retry` (wall ms, decodes, skipped) and `ap-retry-work` (worker ms, candidates retried, belief-propagation runs). Measured in-process on an x86 container only; not yet qualified on a Raspberry Pi.

- PAN-591: FT4 decoding now keeps to the decode budget. The Eco and Standard presets stop the timing search that follows a failed first attempt when the budget runs out, so Eco is light on FT4 and Standard decodes arrive before the decode deadline. Every FT4 candidate's first attempt now runs before any timing search, and the searches run best-first: candidates away from a decode already found go first, then the strongest sync. Unlimited decoding finds the same FT4 decodes as before, and FT8 is unchanged. On synthetic FT4 slots on a shared x86 host, at 4 and 1 threads, the native pass took 16-80 ms at Eco (from 130-1070 ms) and 251-252 ms at Standard (from 261-851 ms), with no fewer delivered decodes at Standard and Deep; see `research/experiments/2026-12-24-pan591-ft4-budget.md`. The FT4 AP retry is still outside the budget, so Eco costs more once callsigns are known. Not yet measured on a Raspberry Pi or the off-air FT4 corpus.

- PAN-582: internal only. New local decoder cost gate: `python3 scripts/opt_gate.py run` builds two decoder revisions (or two config variants with `--same-build`), decodes the 13 fixture WAVs (or `--corpus <dir>`) through the shipped window path at the unlimited, 1000 ms and 250 ms budgets, and fails (exit 1) when the unlimited reference, native or delivered set loses a decode or a shared decode's SNR moves by more than 0.1 dB (frequency 0.1 Hz), unless `--accept` names the difference. It reports gained/lost decodes, CPU (getrusage), wall time, instructions (Linux perf/macOS `proc_pid_rusage`, or a named "unavailable"), the per-stage budget report, and — behind `--counters` and the new non-default `decode-counters` cargo feature on `pancetta-ft8` — the BP iteration histogram and the fallback-sweep success positions. Adds the `pancetta-ft8/examples/opt_profile` collector example (with a legacy positional form matching the 2026-12-23 profile command) and a `libc` dev-dependency under `cfg(unix)`. Local-only, never run in CI (a guard test keeps it out of the workflows). No station behaviour changes.

- PAN-590: DX Hunter now hides network-only rows by default: stations only cqdx.io (`NET`) or the DX cluster reported, which pancetta and its WSJT-X have not heard. Space on one QSYs and calls a station you may not hear. Set `[ui.dx_hunter] show_network_spots = true` (default `false`, restart required) to show them at start, or press `n` with DX Hunter focused to show or hide them for the session; the status line says `Network spots: on` or `off`. A DX cluster spot no longer replaces a station pancetta hears: the row keeps its band, SNR, offset and slot, and Space still calls at the heard offset. Reporting your own decodes to PSKReporter and cqdx.io is unchanged.

- PAN-567: Pancetta now keeps a decode history in WSJT-X's `ALL.TXT` layout. Every decode it shows you and every frame it transmits is appended to one file per UTC month, `YYYY-MM-ALL.TXT`, in `<data-dir>/history` (`~/.pancetta/history` by default), so you can search past activity and point tools that read WSJT-X's monthly `ALL.TXT` at it. A line reads like `270105_123015    14.074 Rx FT8     -7  0.2 1450 CQ DL1ABC JO31`; FT4 and FT2 lines carry their own mode label. New `[decode_history]` section: `enabled` (default `true`), `directory` (default `"history"`, relative to the data directory) and `retention_months` (default `12`, `0` keeps everything), all restart required. Files older than the retention are deleted at startup and when a new UTC month begins. Tx lines are written when the frame's audio starts, as in WSJT-X and `tx-log.jsonl`, so an aborted frame still has a line; tune carriers are not written. Decodes received from WSJT-X over UDP are not written. `--replay` and `enabled = false` write and delete nothing. A dedicated writer thread does the disk work, so a slow or full disk never delays a decode or a key-down; a failed write logs one warning and later one line saying how many history lines were lost. Works the same with the TUI, `--plain` and `--headless`. Automated coverage only; no third-party reader checked yet.

- PAN-562: cqdx.io live spots now reach DX Hunter. With `[network.cqdx]` enabled and the TUI running, each spot poll adds or refreshes a `NET` row that shows the spot's band in the Band column, and Space on that row takes the existing PAN-287 spot call. A station pancetta already hears keeps its own SNR, audio offset and band. Headless runs are unchanged. The live-spots response shape is still unverified against the live cqdx.io API.

- PAN-571: `pancetta --plain` (also `pancetta run --plain`) runs the station with a line-by-line text interface for screen readers, in place of the full-screen view. It prints one plain ASCII line per event (decodes, transmit start and end, what is being sent, each QSO step, refusals and warnings), never redraws a line, and uses no colour, box drawing or emoji. Typed commands: `help`, `list`, `needed`, `call N`, `cq`, `stop`, `estop`, `band 20m`, `status`, `quiet`, `all` and `quit`. `call N` makes the same decision Space makes in the full-screen view; `stop` is the full-screen `h` and `estop` the `Shift+Q` emergency stop. Station numbers stay fixed until the band or mode changes. By default only stations calling you and needed stations are read, at most four decode lines per period plus a one-line summary; `all` reads every decode. End of input (Ctrl+D, or a closed pipe) and `quit` stop transmitting and exit cleanly. Typed lines count as operator presence exactly like key presses; printed output does not. It sends the same commands through the same command channel as the full-screen view, so every presence, policy and transmit check applies unchanged. `--plain` cannot be combined with `--headless` or `--wav`. The full-screen view is unchanged. Tested with scripted input and captured output only; no screen-reader user trial yet.

- PAN-569: Operators can now see which stations are hearing their signal, to tell a dead band from a transmit problem. `Shift+Y` opens a "Heard by" list of the stations that reported your signal to pskreporter.info in the last 30 minutes on the band the rig is on, farthest first, with SNR, distance and age. The TX strip shows `heard by N, best X km` when it has room, and `PSKReporter unavailable` (keeping the last good reports) when a query fails. Opt-in with `[network.psk_reporter.heard_by] enabled = true` (off by default, restart required): it sends only `[station].callsign`, never under `--replay` or for `N0CALL`, at most once every 5 minutes (the client holds that floor, failed attempts included), and only within 30 minutes of a transmission. Display only: nothing here changes scoring, power, band, offset or autonomous choices. The old unused JSON PSKReporter query client in `pancetta-dx` is replaced by `pskreporter::heard_by`, which reads the XML reply, caps it at 1 MiB and 500 reports, and drops receiver callsigns with anything but `A-Z 0-9 / -`. Local mock server only; not yet checked against pskreporter.info.
- PAN-565: a new `[never_call]` config section lists stations, or prefixes such as `X9*`, that pancetta never calls or answers. An exact call also covers its portable forms (`DL1ABC` covers `DL1ABC/P` and `W1/DL1ABC`). The autonomous pounce skips a listed station and moves to the next candidate, with the Diagnostics line `Skipped CQ from DL1ABC — on never-call list` (and the entry in brackets for a prefix hit). A listed station that calls us gets no automatic answer (`Not answering DL1ABC — on never-call list`), whether or not autonomous mode is on, and never becomes the partner of our CQ. Manual and remote calls (`StartQso`, `RespondToCaller`, station-agent `callStation`/`answerCaller`, WSJT-X UDP `Reply`) are refused with the Warn status `DL1ABC is on the never-call list`, and remote peers get the existing `TxDenied` relay with that text. A queued manual call to a station listed after it was queued is dropped at promotion, and an unanswered call is retired on the next keep-calling pass with the failure `on never-call list`. A contact the station has already answered finishes. Malformed entries fail loading (`Invalid value for field never_call.calls`). A station also pinned in `[watchlist]` keeps its alerts but is never called; `config --validate` prints one `WARNING:` line per such call and `doctor`'s config check warns. The list only removes transmissions. The TX worker drops a single queued frame to an unanswered partner listed after it was queued, at its final pre-PTT check. DX Hunter spot calls to a listed station are refused the same way. An entry added to the config file applies live on reload; a removed entry stays in force until restart, and the reload says so. The TUI `Shift+E` editor, row markers and the multi-frame bundle check before keying are not in this change; they moved to PAN-589. Automated coverage only; not checked on air.

- PAN-566: Band Activity can now be filtered. With Band Activity focused, `n` cycles the preset (all, needed, not worked on this band, CQ only), `Shift+N` opens a prompt on the panel's bottom border that matches part of a call, grid or entity (Enter keeps the text, Esc puts back the old text), and `Esc` clears the filter. The title shows the filter and how many rows remain, for example `Band Activity — needed 4/30`, and a filter that hides every row reads `No match` / `Esc clears filter`. A station calling us is never hidden. The filter is display only and not saved: autonomous mode, alerts, spots, logging and the UDP feed still see every decode, and every launch starts with it off. Not yet checked on a real terminal.

- PAN-561: internal only. `opportunity_poller_backs_off_and_recovers_from_needed_500s` now holds its no-retry checkpoint 60 s after the server served the first 500, instead of 59 s after the test paused Tokio time. The old checkpoint sat short of 60 s by the real time before the pause, so a retry up to about a second early still passed, and a stall of a second or more before the pause failed a correct poller. No behaviour change.

- PAN-572: New opt-in `[autonomous] hold_when_busy` (default `false`, restart required). While it is on, a manual call that has had no answer yet skips its repeat calls while the DX is in a report exchange with another station, and the QSO row reads `waiting, DX busy`. The call resumes in the next transmit slot when the DX sends RR73, RRR, 73, RR or CQ, or 90 s after the last busy decode. A held slot spends no call and never extends the 5-minute call watchdog, and a resumed call still passes the TX policy, rig, remote-arm, parity and stale-frame checks. The opening call and a call already handed to the transmitter still go out. Pressing Space on the station again, or `r`, sends at once and drops the busy evidence for that DX. Hound calls, Fox streams and autonomous calls are unaffected. Works with autonomous mode off. Automated coverage only; not yet checked on air.

- PAN-560: internal only. `opportunity_poller_backs_off_and_recovers_from_needed_500s` no longer fails on a loaded machine: it waits for the poller to process both 500 responses before pausing Tokio time, holds the clock at the 59 s checkpoint until the poller has run a pass there (so the no-retry assertion observes the poller's check instead of outrunning it), paces its paused-clock polling with blocking sleeps, and builds its HTTP client without the 30 s request timeout (a paused clock can auto-advance across a pending timeout timer). Two internal test seams: `CqdxClient::new_without_request_timeout` and the bridge's opportunity-poll pass count. No behaviour change.

- PAN-555: internal only. `managed_rigctld_that_binds_in_the_final_pause_is_found` now starts its listener from a test hook that runs after the first probe fails, instead of on a 45 ms timer. It no longer fails on macOS, where a connect to a bound socket that is not yet listening can stay pending, or on a Linux host that stalls the test thread. No behaviour change.

- PAN-506: internal only. A new `pancetta-qso` test runs a manual QSO through alternating TX slots with the 5 s keep-call poll, for FT8 and FT4. Every decode in a timeline arrives the same time after the DX's slot ends: 0.1 to 1.7 s in 0.2 s steps for FT8, 0.1 to 0.5 s in 0.1 s steps for FT4. In those timelines, after the DX corrects its report, the engine targets the R-report at every one of our TX slots and queues the same requests as when the DX stays silent. The test computes each request's target slot and does not run the TX worker. No behaviour change; not checked on air.

- PAN-531: Bump `pancetta-ft8` to 0.9.8 and check 44 dispensa FT8 decoder vectors in CI. Historical 0.9.6 and 0.9.7 crate tags await the post-merge replay and release.

- PAN-541: A managed rigctld started for `cm108`, `serial_dtr` or `serial_rts` on the CAT port can now key when it starts listening late. Startup keeps probing the live daemon for up to 8 s after its 2 s settle, plus one last probe of up to 250 ms at the deadline, instead of refusing PTT for the whole session after one refused connect. A daemon still alive but not listening at the deadline now reports `PTT: Managed rigctld was still not listening after 8 s at <host>:<port>. TX will not key. Check the rigctld log, then restart pancetta or reselect the rig.` A daemon that exits keeps the existing "failed to start or exited" message. Automated coverage only; hardware qualification pending.
- PAN-542: A failed release of an old serial RTS line no longer stops rigctld for `cat` or PTT on another device. A rigctld that would open that port starts through reconnect once the line is confirmed low, within one 5 s health tick and without a station restart. Other routes start at once, but key-downs remain refused until release. The status line says `TX keys with the new PTT settings once that line is confirmed low.` Tested with a fake line and stand-in rigctld only.

- PAN-476: `rig.ptt.method` accepts two new values, `cm108` and `serial_dtr` (also accepted as `serial-dtr`). `serial_rts` and `serial_dtr` may now use the CAT port as `rig.ptt.device`. For `cm108`, `serial_dtr`, and `serial_rts` on the CAT port (or a link to it), pancetta starts its managed rigctld with `-P CM108`, `-P DTR` or `-P RTS` and `-p <device>`, and keys with `T 1`/`T 0`. A shared port passes the CAT port itself to `-p`. `cm108` keys Hamlib's default pin, GPIO3. `serial_rts` on a separate port still asserts RTS itself, as in PAN-357. When a rigctld that pancetta did not start this way is already listening (another program's, one left by a killed pancetta, or `RIGCTLD_HOST`), TX refuses every key-down and the start reports a rig error such as `PTT: rig.ptt.method = "cm108" keys through a rigctld that pancetta starts with -P CM108 -p /dev/hidraw0, but the rigctld listening on 127.0.0.1:4532 was not started that way by this pancetta.` The same happens, with its own sentence, when the managed rigctld failed to start. Stop the other rigctld and restart pancetta, or set `rig.ptt.method = "cat"` to key through that rigctld's own PTT settings. Unkeys still send `T 0`. Validation sentences changed: unimplemented methods now read `rig.ptt.method = "vox" is not implemented. Use "cat" or "none" to key through rigctld, "serial_rts" or "serial_dtr" with rig.ptt.device to key a serial line, or "cm108" with rig.ptt.device to key a CM108 GPIO.`, and plain `serial` reads `rig.ptt.method = "serial" is not implemented: it does not say which line keys the rig. Use "serial_rts" or "serial_dtr" with rig.ptt.device.` `serial_dtr` and `cm108` fail validation without `rig.ptt.device` or with `polarity = "negative"`, and `cm108` also fails with the CAT port as its device. `serial_rts` with the CAT port as its device now validates. `pancetta test-rig --ptt` accepts `cm108`, `serial_dtr` and `serial_rts` on the CAT port: it prints `PTT device:` or `PTT port:`, keys the running rigctld with `T 1`/`T 0`, and says it cannot check that daemon's `-P`. A `serial_rts` device that links to the CAT port now keys that way instead of being refused. The setup wizard and the TUI rig picker add Serial DTR and CM108, and the wizard accepts the CAT port for Serial RTS and Serial DTR. On Linux `/dev/hidraw*` is usually readable by root only, so rigctld needs a udev rule such as `SUBSYSTEM=="hidraw", ATTRS{idVendor}=="0d8c", MODE="0660", GROUP="plugdev"` (docs/CONFIG.md). Tested with a fake rigctld only; hardware qualification pending.
- PAN-540: with `rig.ptt.method` `cm108`, `serial_dtr`, or `serial_rts` on the CAT port, TX keys again after a CAT redial while the managed rigctld is running, for example after the radio was off at start, a CAT timeout or a gain-read error; before, key-down stayed refused until pancetta restarted. A connection made after the managed rigctld exits still refuses key-down and still unkeys.
- PAN-530: Connected consoles now receive live `qsoLogged` events per upload destination when a contact is queued or its upload state changes. A held upload is retried at the next station start, with no console retry command. Automated coverage only; not yet checked against a live cqdx console or relay.
- PAN-535: internal only. The rig-api conformance tests now use dispensa's v1.5 schema (`875fd00`) and check every `qsoLogged` upload state against it. They also pin the vendored schema's sha256, check `date-time` formats, and list the contract members and properties pancetta does not implement yet.

- PAN-524: Removed 24 more config settings that never had an effect: `audio.noise_reduction.spectral_subtraction.overlap`, `audio.noise_reduction.strength`, `audio.processing.lowpass_cutoff`, `audio.recording.format`, `audio.recording.sample_rate`, `network.dx_cluster.filtering.dxcc_filters`, `rig.interface.termination`, `rig.power_control.protection.max_power_watts`, `rig.power_control.ramping.curve`, `ui.animations.easing.fade`, `ui.colors.primary.contrast`, `ui.colors.primary.dark`, `ui.colors.primary.light`, `ui.colors.secondary.contrast`, `ui.colors.secondary.dark`, `ui.colors.secondary.light`, `ui.colors.status.disconnected`, `ui.colors.text.link`, `ui.colors.text.placeholder`, `ui.panels.docking.sensitivity`, `ui.spectrum.averaging`, `ui.spectrum.waterfall.contrast`, `ui.typography.font_weights.heavy` and `ui.typography.font_weights.light`. An old config that sets them still loads and validates, and lists them in the one removed-settings warning (PAN-410). The serialized-key consumer guard now counts only identifiers in runtime code: words in string literals and doc comments, test-only modules and hand-written Debug `fmt` bodies no longer count as a read. The remote gateway now checks `allow_network_exposure` again at its bind site, through the same `RemoteGatewayConfig::check_bind_exposure` that config validation uses, so a non-loopback `bind_addr` without the opt-in is refused before the socket opens.

- PAN-392: A completion whose closing 73 never airs no longer reopens its QSO onto the opposite TX window. The revert re-runs the half-duplex admission check and retires the QSO as `closing 73 not sent, not logged` on a cross-side conflict; a conflict-free revert reopens as before unless a teardown barred the close (PAN-391). Automated coverage only.

- PAN-391: An emergency stop (Shift+Q), SWR trip, WSJT-X HaltTx or band change no longer lets a QSO whose closing 73 was waiting to air reopen and call again. A Hamlib or audio crash does the same for every QSO, and a station-agent crash for remote-operated QSOs. If that 73 does not air, the QSO ends as `closing 73 not sent, not logged`; if it did air, the contact is still logged. Other crashes are not covered: a QSO-engine crash restarts the engine empty, so a close that was waiting is neither logged nor reopened, and the remaining components do not end QSOs. Automated coverage only.

- PAN-410: Removed 194 config settings that never had an effect. Old configs still load and report one warning listing the removed settings.

- PAN-451: an autonomous band hop no longer tears down a QSO whose partner answered just as the hop started. A reply the QSO engine applies first now holds the hop (`Band hop 20m -> 17m waiting: QSO with K1ABC in progress`), and a reply that arrives during the hop is dropped as an old-band decode. If the QSO engine stays busy for more than a second, the hop shows `Band hop 20m -> 17m waiting: QSO update in progress` and is tried again next slot.

- PAN-451: Cargo Deny no longer fails on RUSTSEC-2026-0620 (curve25519-dalek AVX-512 scalar-multiplication bug, issued 2026-11-29). The 5.x copies reached through ed25519-dalek and x25519-dalek are now curve25519-dalek 5.1.0, the patched release. snow 0.10.0 pins the remaining 4.1.3 copy (`^4.1.3`, no patched 4.x exists), so `deny.toml` ignores the advisory for it with a rationale: pancetta builds on the stable toolchain with no backend cfg and no AVX-512 target features, and the 4.x AVX-512 backend is nightly-only, so it is never selected.

- PAN-523: Cargo Deny now fails when RUSTSEC-2026-0620 flags a curve25519-dalek version, including a prerelease, with any direct dependent other than snow 0.10.0. In the current lockfile, the exception approved in PAN-525 applies to the 4.1.3 copy used by snow 0.10.0.

- PAN-502: QSO-completion QRZ enrichment now caches only a genuine callsign miss (`Not found` reply or an empty record). A failed login, a timeout or a network error is no longer cached for the session: it is logged at WARN (target `dx.qrz`) and the next eligible completed QSO with that station retries QRZ, so grids and states recover in the same session once QRZ does instead of staying hidden until restart. Each eligible completion retries during an outage, which can delay its upload by the existing request timeout, and a failed login is tried again on the next eligible contact; no backoff, so recovery is immediate. Automated coverage only; not yet exercised against the live QRZ service.

- PAN-500: `--replay` no longer starts its feed mid-slot when the operating mode is switched (Shift+M) while it waits for the first slot boundary. Before, switching from FT4 to FT8 at :07 started the feed at :07.5, halfway through an FT8 slot; it now starts at :15. Automated coverage only.

- PAN-497: a DX Hunter row upgraded from WSJT-X `EXT` to pancetta's `RX` now clears a grid heard only by WSJT-X when pancetta's own decode has no grid. The same applies to `EX+N` becoming `RX+N`; a grid from a cqdx.io spot remains. A later native grid decode shows its grid and distance again. Automated coverage only; not yet checked against a real WSJT-X.

- PAN-498: when a DX re-sends its report with a different value, a manual QSO now repeats its R-report on the next TX slot, as it does for an unchanged repeat. Before, the corrected report restamped the last-call time and held the next keep-call request back a full slot from the decode. In the PAN-506 test's timelines the delay did not change which of our TX slots the R-report targeted; it only changed how many repeat requests were queued and when. A late FT4 correction could cost a slot. With the first report decoded 0.1 s and the correction 3.3 s after the DX's slot ended, some watchdog poll phases left one of our TX slots with no R-report queued for it. The QSO simulator now runs the QSO engine on its own virtual slot clock and drives the watchdog itself, so simulator tests no longer depend on the real time they run at; this removes the `a7_dx_corrects_report_we_latch_newest_and_complete` flake. Automated coverage only; not checked on air.

- PAN-449: a needed-activity band hop that waits for a QSO in progress now says so. When cqdx.io shows more needed entities on another band but a partner has answered, the Diagnostics overlay reads `Band hop 20m -> 17m waiting: QSO with K1ABC in progress`, at most once per target band every 5 minutes, and the hop runs on the first slot after the QSO ends. Before, only a held band-plan move wrote this line. A needed hop held by Fox mode still writes none. Automated coverage only.

- PAN-475: Shift+F now sets pancetta's target dial when Enter is pressed. Cross-band moves through Shift+F or the rig's own controls are reflected in the TUI after the rig settles, so Space on a same-dial WSJT-X `EXT` row can call. A cross-band readback not commanded by pancetta is followed with `Rig is on 7.074 MHz (40M)`; for 3 s after a band key, Shift+F or spot QSY, an old-band readback is treated as rig lag. Live decode rows stay visible. Automated coverage only; real rig and WSJT-X qualification pending.

- PAN-452: a band listed twice in an `[[autonomous.band_plan]]` window no longer stops quiet-band rotation from reaching bands listed after it. A window of 40m, 80m, 40m, 20m now rotates through 40m, 80m and 20m in first-occurrence order.

- PAN-453: needed-activity band counts now refresh each band's cqdx.io needed set independently. Failed requests retry after 60 seconds, a failing band no longer stalls later bands or fresh spots, and counts expire after 20 minutes without a successful needed-set load. Automated coverage only.
- PAN-489: the TX check that holds a call while the DX is working someone else on your slot no longer lets the call through after a system clock step. Before, a step of 1 s or more in either direction made the DX's earlier decodes look too new or too old to count, so the call could key on the slot the DX was using. Now, for two slots of the current mode after the step is seen, a call to a station you are in QSO with that the TX worker picks up after the step is held, and the `tx.policy` line reads `holding TX: system clock stepped -10.0 s within the DX-parity window, so the DX's earlier sightings cannot be aged`. A call it picked up before the step is still dropped with `dropping stale TX after a -10.0 s clock jump` (PAN-483). A CQ, or any frame with no QSO partner, is not held. To tolerate small backward steps, the check treats a DX sighting dated up to 1 s into the future as fresh. Automated coverage only; no real clock step has been tested.
- PAN-468: internal only. CI now builds `pancetta-core` and `pancetta-ft8` with Rust 1.88.0, their declared minimum (default, all and no default features), so a newer language feature or a dependency that needs a newer Rust fails CI and names the dependency. Before, only a clippy lint on the crates' own std API use checked it. No behaviour change.
- PAN-478: a failed QRZ login no longer reads as a callsign miss. If QRZ refuses the login with wording such as `not found`, Shift+L now shows `<CALL> lookup failed` and caches nothing, so the next lookup tries again. Before, it showed `<CALL> not found on QRZ` and kept every callsign looked up during the bad login cached as missing until restart. A genuine `Not found` from a QRZ lookup is shown and cached as before. Automated coverage only.
- PAN-477: FT4 and FT2 sessions and system clock steps now agree with the shared slot clock everywhere. A decode is stamped with the parity of the slot its audio came from, so a window received after a clock step (or a long queue wait) is no longer tagged with the next slot's parity; the cross-sequence A7 seed age (default off) counts slots of the active mode; the always-answer caller dedup, the keep-call TX slot and the `--replay` pre-roll follow the active period, and the replay pre-roll can now be interrupted by shutdown. The QSO panel's `RX Period`/`TX Window` row and its countdown gauge now follow the FT4 (7.5 s) or FT2 (3.2 s) slot and switch to `TX Window` at the mode's decode point; FT8 is unchanged. Raw 48 kHz capture and the receive-gain sweep stay FT8-only. Automated coverage only; no real clock step, FT2 build or on-air session has been tested.
- PAN-471: decode-window recordings now appear in the recordings folder only when complete. Each window is written as `ft8_<date>_<time>[_<band>].wav.part` and renamed to its usual name once finished, so the corpus offload can no longer move a half-written file and lose the window. A `ft8_*.wav.part` left by a crash is deleted at the next start, and a window that fails to write leaves no file and logs `WAV recorder: cannot write <name>: <error>`. Finished file names are unchanged. Automated coverage only; not checked against the offload job or on Windows.
- PAN-394: the QSO index (qso.db) now runs on SQLite 3.54.1, bundled through sqlx 0.9.1 and libsqlite3-sys 0.40.0, which fixes RUSTSEC-2026-0459. Cargo Deny no longer ignores that advisory. No change to the database file or its schema.
- PAN-447: an autonomous band hop no longer ends a running Fox CQ without a word. While Fox mode is on (Shift+X) the station stays on its band: a band-plan window, needed-activity or low-activity hop waits, and a held band-plan move writes `Band hop 20m -> 40m waiting: Fox mode is on` to the Diagnostics overlay and runs on the first slot after Fox mode is turned off. A band change that still happens in Fox mode, such as a band key, Shift+F, a spot QSY or turning the rig dial, now ends Fox mode: the FOX chip clears and the status line and Diagnostics overlay read `Fox mode OFF — band changed`. The Fox CQ is not restarted on the new band; press Shift+X there to start it. Before, the chip stayed on with no Fox CQ on the air. Automated coverage only.
- PAN-434: WSJT-X (`EXT`) decodes no longer share state with pancetta's own. A WSJT-X grid no longer fills a pancetta decode that carries no grid (for example an `RR73` after WSJT-X heard the station at another grid), so that row keeps pancetta's grid, km and bearing, and a grid-less WSJT-X decode no longer borrows pancetta's grid. A QSO outcome marks a station's Band Activity lines worked only on the band it was worked on, so WSJT-X lines from another band stay unmarked. A failed WSJT-X decode listener is now reported on its own in Diagnostics, the status line and the readiness strip as `WsjtxDecodeListener WSJT-X decode listener stopped -- no WSJT-X decodes until restart`. Before, it read `WsjtxUdp Component failed`, and a companion failure in the same check went unreported. Automated coverage only; not yet checked against a real WSJT-X.
- PAN-429: Shift+H (Hound) on a DX Hunter row heard only through WSJT-X (`EXT` or `EX+N`) now follows the same rule as Space. Pancetta engages only when WSJT-X heard the Fox within 10 Hz of pancetta's dial and in pancetta's mode. Otherwise it sends nothing and shows the line Space shows when it refuses a row, for example `Can't work N4BP. WSJT-X heard it on 40m FT8. Pancetta is on 20m FT8.` Before, Shift+H engaged at WSJT-X's audio offset on pancetta's own dial. Space on an `EX+N` row with a network spot still retunes to the spot (PAN-287). Automated coverage only; not yet checked against a real WSJT-X.
- PAN-496: the TUI now starts on the band the radio is actually tuned to. Before, it always showed 20m (or the configured starting frequency) until you pressed a band key, even though decoding already used the rig's real dial. The first frequency the rig reports after launch now sets the band and dial, without sending anything to the radio; a band key or spot QSY made before that report still wins.
- PAN-494: "new entity on <band>" now follows cqdx.io's needed list for the operating band, which covers your whole log, instead of pancetta's own `qsos.adi` alone. An entity cqdx shows as confirmed on that band (for example Canada on 15m confirmed through LoTW) is no longer ranked or labelled new there. A QSO logged this session still clears the label before cqdx refreshes, and the local logbook still decides when no cqdx list for that band has loaded.
- PAN-495: "all-time new entity" (`!`, the ATNO tier and ATNO alerts) now needs an entity you have never worked on any band. cqdx.io's per-band list flags an entity that was never confirmed, which included entities worked but unconfirmed; pancetta now also requires the entity on cqdx's all-bands list (never worked) and absent from this session's local log. Such an entity still ranks as needed on the band.
- PAN-484: internal only. The slot-clock invariant test now also bans the TX worker's former PAN-114 clock-step checks and the unused `classify_deadline_jump` helper (deleted), and checks that the TX worker stays on the shared slot clock. No behaviour change.
- PAN-419: focus now stays on a panel the current view shows. Pressing `v` or `V` into a view that does not show the focused panel moves focus to that view's first panel (Waterfall in Monitor, TX Placement in Hunt and Run), so the footer and keys such as Space no longer act on a hidden list. Jump keys `1` to `5` refuse a panel the view does not show, with a status line such as `DX Hunter is not shown in Monitor view`. Starting in a saved Run view now focuses TX Placement instead of the hidden Band Activity. A zoomed panel (`z`) keeps focus in any view, and focus moves when zoom clears. Automated coverage only.
- PAN-473: upload and QRZ error details no longer lose their text to whitespace at the edges of a server response. That whitespace counted against the 200-character limit, so a ClubLog, QRZ Logbook, eQSL or QRZ XML response padded with 200 or more spaces showed only `…`, and a shorter one with trailing spaces could gain a stray `…`. Pancetta now trims the text after redacting credentials and before applying the limit. cqdx.io error text is trimmed the same way.
- PAN-474: a QRZ lookup error whose `not found` wording comes only from an echoed credential (the password, username or session key) now reads `<CALL> lookup failed` and is not cached as a miss. One whose session-expiry wording, such as `session timeout`, comes only from an echoed credential no longer triggers a re-login. A genuine `Not found` or `Session Timeout` from QRZ is handled as before, except a `Not found` whose wording a credential partly spells (a password such as `found`), which also reads `lookup failed`. QRZ login and lookup error text now masks every echoed credential, including one that starts inside another. Automated coverage only.
- PAN-359: new optional `[station] my_sig` and `my_sig_info` keys (for example `"POTA"` and `"K-1234"`, or `"SOTA"` and `"W2/WE-003"`) are written as ADIF `MY_SIG` and `MY_SIG_INFO` on every logged QSO: in `qsos.adi`, the index, the ADIF record sent to ClubLog, QRZ Logbook, eQSL and LoTW, and the WSJT-X LoggedADIF relay. The N1MM datagram and the cqdx.io upload do not carry them. Each key is trimmed and stands on its own; empty or blank writes nothing. `my_sig` allows at most 32 and `my_sig_info` at most 64 printable ASCII characters, without `<` or `>`; anything else fails validation with `station.my_sig_info must be at most 64 printable ASCII characters other than < and >`. With `[network.cqdx]` configured, the live-spot poller also reads cqdx.io's `GET /api/v1/pota` activation feed at most every 120 s. A QSO with a station that feed listed as activating a park or summit within 30 minutes of the QSO's end also gets `SIG` (`POTA` or `SOTA`) and `SIG_INFO`. A 404 or any other feed failure writes nothing and never stops spot polling. A tag already on the QSO is never replaced. Changes require a restart. Automated coverage only; no live cqdx.io or upload-acceptance qualification.
- PAN-358 (first slice): one UTC slot clock in `pancetta-core` now drives the autonomous slot tick, the clock-skew monitor, the QSO watchdog and queued-call expiry. After a system clock step of 1 s or more the autonomous operator forgets decodes gathered before the step and waits for the next slot boundary, in both directions. Queued manual calls expire as soon as a step is seen, not up to 15 s later. A step under 1 s reads `under 1 s, slot timing kept` in the `clock.step` line and changes no slot timing. The QSO watchdog's budget reset after a step now runs from the moment the step was seen. The DSP decode window now reads the same clock: after a step of 1 s or more in either direction, or when it falls more than one slot behind, it drops the audio it has buffered and waits for the next decode point instead of cutting a window that spans the step. Automated coverage only; no real clock step, suspend or Windows host has been tested.
- PAN-483: TX now reads the same slot clock. A frame queued before a system clock step of 1 s or more, in either direction, is dropped instead of keyed, even when its slot is still ahead; the QSO's next attempt goes out in a later slot. The `tx.policy` drop line now prints the real step size (a +60 s step reads `+60.0 s`, not `+50.1 s`). A step under 1 s keeps the frame and its slot. A frame whose audio is already playing finishes. Automated coverage only; no real clock step has been tested.
- PAN-357: `rig.ptt.method = "serial_rts"` (also accepted as `serial-rts`) keys the rig by asserting RTS on `rig.ptt.device`, a serial port separate from the CAT port, for every transmission, and drops it on every unkey and at shutdown. Pancetta never sends CAT `T 1` for that transmission; rigctld still sets frequency and reads meters. With `[rig.interface] enabled = true`, `serial`, `vox`, `parallel`, `usb`, `sound_card` and `network` now fail validation and stop the station from starting, instead of keying by CAT, for example `rig.ptt.method = "vox" is not implemented. Use "cat" or "none" to key through rigctld, or "serial_rts" with rig.ptt.device to key the RTS line of a separate serial port.` Change them to `cat` or `serial_rts`. `none` still keys through rigctld. `serial_rts` also fails validation without `rig.ptt.device`, with the CAT port as its device, or with `polarity = "negative"`. `pancetta test-rig --ptt` opens `rig.ptt.device` for `serial_rts`, prints `PTT port:`, and refuses `serial` as untestable. The setup wizard and the TUI rig picker offer only None, CAT and Serial RTS, and the picker refuses an apply whose PTT settings break a rule with `Rig not applied: <reason>`. DTR, CM108 and RTS on the CAT port were refused here; PAN-476 above keys them through managed rigctld. Tested with a fake serial line only; hardware qualification pending.
- PAN-460: setting any `PANCETTA_*` override variable no longer resets the rest of the config file. Previously one override (for example `PANCETTA_GRID_SQUARE`) reverted sections such as `[autonomous]`, `[logging]` and `[decoder]` to built-in defaults; each variable now changes only its own field. Empty values, zeroes and malformed numbers leave the file value in place.
- PAN-443: Space and Callers replies on a WSJT-X (`EXT`) decode now compare dials instead of bands. A decode WSJT-X heard more than 10 Hz from pancetta's dial (the rig readback when known, else the band-key dial) is refused even on the same band, with a status line naming both dials, for example `Can't work N4BP. WSJT-X heard it on 14.090 MHz FT8. Pancetta is on 14.074 MHz FT8.` Before, pancetta keyed WSJT-X's audio offset on its own dial, where the station was not. A decode on a dial both programs share is no longer refused when pancetta has no band name for it (4m, 630m, 2200m, custom), though the band-plan gate still blocks TX there unless `edge_warnings = false`. Cross-band refusals read as before. Pancetta never retunes to WSJT-X's dial. Automated coverage only; not yet checked against a real WSJT-X.
- PAN-362: SECURITY.md and the configuration docs state that with cqdx.io integration on, cqdx.io decides who may connect to the station agent and use non-TX control (QSY, split, stop CQ, take control); remote TX still needs a device key stored with `pancetta trust-client`. The `remote_tx_enabled` config warning no longer says an empty `tx_allow_list` blocks all remote TX, and the `station_agent.enabled` warning now says that turning on cqdx.io integration lets cqdx.io decide who may connect and use non-TX control.
- PAN-361: an enabled alert webhook must be an https URL on a public host. Plain http, loopback, private, link-local, CGNAT and unspecified addresses (IPv4 inside IPv6 included) and localhost, .local, .home.arpa, .internal and single-label names fail validation unless `alerts.webhook.allow_private_targets = true`. Names are checked again at delivery: the webhook client connects only to public unicast addresses a name resolves to, and ignores proxy variables while the guard is on. Webhook posts are capped at `alerts.webhook.max_per_minute` (default 10) in any 60 s, and alerts over the cap go out as one `decode_alert_summary` post. Webhook and ntfy URL errors no longer print the URL.
- PAN-363: Debug output of the network config now shows `<redacted>` for the cqdx token and for every value in a custom service's headers, parameters, auth parameters and credentials. The LoTW password marker changes from `[REDACTED]` to `<redacted>`. Proxy and client-certificate secrets were already dropped at load since PAN-303. No config or serialized output changes.
- PAN-415: `pancetta-ft8` and `pancetta-research` use sha2 0.11, the line `pancetta-agent` already uses, and the Supply Chain dependency policy now fails if a workspace member declares another sha2 line. SHA-256 identifiers are unchanged: the neural OSD weight provenance hash, research WAV and manifest hashes, and baseline cache file names. sha2 0.10 stays in the build only through snow and sqlx-core.
- PAN-384: `pancetta-ft8` 0.9.7 and `pancetta-core` 0.9.7 are ready for crates.io; neither is published yet. They publish together (`cargo publish -p pancetta-core -p pancetta-ft8`). The `pancetta-ft8` package contains the ft8_lib C sources it compiles, its README, both license files and a notice with the ft8_lib MIT and kissfft BSD-3-Clause texts: 76 files, about 1.1 MB (including the 360 KB off-air WAV the PAN-369 tier probe embeds). A packaged `pancetta-ft8` without the C sources now fails to build instead of building the stub decoder. `pancetta-core` has its own version, starting at 0.9.7. Both need Rust 1.88. CI runs the publish dry-run on every code change.
- PAN-378: capture cqdx `X-QSO-Id` on fresh and duplicate uploads and retain the latest 100 accepted IDs in the upload outbox.
- PAN-370: Max-preset FT8 subtraction reuses Hilbert FFT plans, synthesizes the Gaussian reference from symbol segments, and rotates one complex reference across frequency trials. Median subtraction cost fell from 133 ms to 35 ms per message on the reference 2-CPU host. The 20-decode busy-window test checks that fewer than 10% of messages are skipped under the 2-second budget. No config or public API changes.
- PAN-376: new global `--data-dir <DIR>` flag. With it, a station keeps its config, logbook (`qsos.adi`, `qso.db`, receipts, snapshots), logs, station keys, agent audit log, upload outbox, session and TUI state, TX log, caches and default recordings in `DIR`. Without the flag, the station data directory is still `~/.pancetta`. When audio recording is enabled and no path is configured, WAVs go to the station's `recordings/` subdirectory. With `--data-dir` and no `--config`, pancetta looks for its config only in `DIR`. A live station (no subcommand, or `run`) now locks `<data-dir>/pancetta.lock` and writes its pid to `pancetta.pid`, so a second station on the same data directory exits with status 1 and `another pancetta is running (pid N) with data directory D`. This also refuses two stations that used to share one `HOME`. Subcommands such as `import`, `export` and `doctor`, `--wav` and `--replay` never take the lock. Tested on Linux only; the Windows lock and paths are compile-checked, and the macOS relaunch with `--data-dir` is unverified.
- PAN-438: F7/F8 in the station TUI adjust TX audio drive by 1 dB, bounded by a −20 dB floor and configurable ceiling (0 dB by default). The station saves `audio.levels.output_gain_db`; FT transmissions and Tune use the selected level. ALC diagnostics name F7. Positive ceilings reserve headroom for FT audio (single frames and bundles) so the ceiling peaks at −1 dBFS. Automated tests cover the setting; on-air qualification is pending.
- PAN-382: `[logging] n1mm_udp = "127.0.0.1:12060"` sends one N1MM Logger+ `<contactinfo>` UDP datagram per logged QSO, with call, band, mode, time, reports and grid taken from the `qsos.adi` record. It is off by default and never sends under `--replay`. A QSO whose frequency is outside a known band (for example, with no rig dial) is skipped with a warning. `docs/INTEROP.md` lists GridTracker 2, JTAlert, Log4OM and WaveLogGate on the WSJT-X UDP and N1MM channels; no row is verified yet. Changes require a restart.
- PAN-385: with `[autonomous.band_hopping] enabled = true`, the autonomous operator changes band by a UTC plan (new `[[autonomous.band_plan]]` windows with `utc` and `bands`, acting when a window starts), by needed activity (new `needed_activity`, default on, and `needed_idle_secs`, default 600: after that long with no needed caller heard, it moves to a band where cqdx.io spots more needed FT8/FT4 entities), and by the existing low-activity round-robin, which now starts from the rig's real band. New `grey_line` (default on) prefers bands below 14 MHz on a tie within 30 minutes of local sunrise or sunset. A hop never happens while the rig is keyed or a QSO partner has answered; it waits and retries next slot. Each hop writes one Diagnostics overlay line naming its trigger, such as `Band hop 20m -> 40m: UTC plan window 00:00-06:00 (40m, 80m)`. `hop_threshold = 0`, an out-of-band `dial_frequency` and malformed plan windows now fail validation; a plan with hopping disabled loads with a warning. Changes require restart.
- PAN-381: with `[network.wsjtx_udp] accept_decodes = true`, pancetta listens on `decode_listen` (default `127.0.0.1:2238`, loopback only) for a same-host WSJT-X's Decode and Status datagrams. Live decodes appear in Band Activity (`EXT` before the message) and DX Hunter (`EXT` or `EX+N` in Src) and are scored like pancetta's own; they never start a QSO, an autonomous call, an alert or a PSKReporter report. Space and Callers replies on a WSJT-X decode from a band or mode other than pancetta's live dial and mode are refused with a status line (PAN-435). Restart required.
- PAN-315: use rustls for HTTPS and WSS, remove SQLite TLS and unused dependencies, replace validator with equivalent station bound checks, align WebSocket and system utility versions, declare Rust 1.98, and enforce dependency hygiene in Supply Chain.
- PAN-295: a silent audio-output stall (no callbacks for 2 s, no cpal error) now requests a forced device reopen, retrying every 10 s while the output stays silent, at most three times in a rolling ten minutes. The cap covers only these output-watchdog reopens; input-stale and processing-error recovery keep their own cadence. TX stays muted until output callbacks resume; a reopen result alone never unmutes. When the limit is reached the readiness strip shows `⚠ TX AUDIO AUTO-REOPEN LIMIT: press d`. Automated coverage only; hardware qualification pending.
- PAN-290: a poisoned false-positive filter lock no longer stops FT8 decoding; each window decodes with the filter bypassed and logs a warning, and the autonomous TX-side gate keeps its stored filter.
- PAN-388: the TUI footer shows the keys for the focused panel and names the current view. DX Hunter shows `Space:Call`, `Enter:Details`, `W:Watchlist` and `L:Lookup`; TX Placement no longer shows `Space:Call`. Enter on DX Hunter opens the Why overlay. At 80 columns Band Activity's footer drops `=/-:Band` to fit the view name. The focused Monitor waterfall shows `{/}:Gain` and `b/B:Palette`.
- PAN-389: `[ui.waterfall]` sets the waterfall palette (`classic`, `spectrum`, `thermal`, `viridis`) and a display gain (`gain_db`, -12 to 12 dB, positive brightens). In the Monitor view, Tab focuses the waterfall; `{`/`}` step the gain by 1 dB and `b`/`B` cycle the palette. Live changes persist in `~/.pancetta/session_state.json`, and a later config edit wins at the next start. Config edits need a restart. 16-colour terminals ignore the palette.
- PAN-291: while the rig is keyed, the Shift+S station health panel shows forward power and ALC read over CAT twice a second. Two ALC readings in a row above `[rig.power_control.protection] max_alc` (default 0.5, uncalibrated) raise a sticky warning to reduce audio drive; TX is never blocked. Set `alc_overdrive_warning = false` to turn it off. Changes require restart. Automated coverage only; real-rig qualification pending.
- PAN-293: failed-QSO priority penalties expire after 30 minutes by default. `[autonomous] recent_failure_window_secs` sets the window in seconds; `0` disables it. Changes require restart.
- PAN-298: new contacts no longer carry the cqdx.io/Pancetta attribution in ADIF COMMENT; set `[logging] attribution_comment = true` to keep it.

- PAN-299: `pancetta export` reads `qsos.adi` without an index, accepts `--since`, `--band`, `--mode` and `--logbook`, and writes ADIF to standard output when `--output` is omitted. Removed `--database`.

- PAN-292: autonomous pouncing honours CQ modifiers. It no longer calls a `CQ DX` from a station on our own continent, or a `CQ NA`, `SA`, `EU`, `AS`, `AF` or `OC` aimed at another continent, and the Diagnostics overlay shows `Skipped CQ from W1ABC — CQ DX excludes us`. Continents come from the offline cty.dat entity data and our station callsign. A callsign that does not resolve is answered as before. Other modifiers, manual calls and spot calls are unchanged.

- PAN-302: selected autonomous policy and TX timing settings apply from validated file edits without restart. Receive gain preset edits apply at the next band crossing. File permission preserves operator pauses, and the readiness strip shows `AUTO OFF IN CONFIG`. Hardware bindings and other settings remain restart-required.
- PAN-306: logged and exported ADIF records infer COUNTRY, DXCC, CQZ and ITUZ offline, including prefix and exact-call zone overrides. Stored imported fields take precedence individually; unknown calls gain no inferred fields. Existing logs are not rewritten. Automated coverage only; live qualification pending.

- PAN-310 security: refuse plaintext station-agent relay and pairing URLs outside loopback, including pairing CLI overrides. Loopback plaintext emits an unencrypted-link warning. Supplied endpoints are validated even when the agent is disabled.

- PAN-319: the TUI redraws on changes and a one-second idle tick, handles resize immediately, and wraps complete frames in synchronized output. DX Hunter formats only visible rows and preserves callsign focus. Waterfall updates prune station and state entries older than 24 hours.

- PAN-351: transient TUI feedback now has severity and expiry. Routine updates preserve errors; Info, Warn and Error expire after 5, 15 and 30 seconds.
- PAN-330: `pancetta-core` now owns the shared radio vocabulary. Prefix-portable decodes such as `EA8/K5ARH DL1ABC -10` are marked directed at us by both the TUI and the remote gateway, every frequency classifier uses the core inclusive band edges (5,357,500 Hz is `60m`; at 5,410,000 Hz cqdx and recording classification now return no band; ADIF writes `60M` at 5,405,000 Hz instead of its old `5MHZ` fallback while keeping uppercase labels at the serialization boundary), Maidenhead validity is one core validator (`ZZ99` is rejected wherever semantics matter), committed-exchange payloads and the CQ-modifier and callsign-token policies have single core implementations, and hamlib/config band keys use the core names.
- Restore the terminal after TUI startup failures and fatal panics, exit non-zero on TUI errors, and log shutdown component errors at ERROR (PAN-333).
- PAN-338: `pancetta doctor` reports ON-AIR READY (0), DECODE-ONLY (1), NOT CONFIGURED (2), or NOT READY (3). Missing configuration takes precedence over other failures. Rig limitations and N0CALL prevent on-air readiness; broken receive prerequisites report NOT READY. `doctor --json` emits one document with the verdict, exit code, config path and all seven checks, including fixes. Doctor does not test PTT or transmit audio.

### Upgrading

- PAN-570: an older build cannot read an upload queue (`~/.pancetta/upload_outbox.json`) that holds a `wavelog` entry and quarantines the whole queue. Let the queue drain (no `W~` cells in Recent QSOs) before downgrading. A queue written by an older build opens unchanged.

- PAN-360: pancetta no longer reads `pancetta.toml`, `config.toml`, `pancetta.json` or `config.json` from the current directory, so it behaves the same from every shell location. A `defaults.toml` in the current directory, which replaced the built-in defaults, is ignored too. Without `--config` it searches the directories listed in `docs/CONFIG.md`. If your station relied on a config file in the directory it started from (for example next to `pancetta.exe`, or in a service's working directory), move it to `~/.pancetta/pancetta.toml` (`%USERPROFILE%\.pancetta\pancetta.toml` on Windows) or pass `--config <path>`. If a file already exists there, copy the keys you still need into it rather than replacing it. Run `pancetta config --validate` after upgrading. It lists every file read, and a file it does not list is not used. With no config file the station runs on built-in defaults (callsign `N0CALL`) and will not transmit until a callsign is set. `--config ./pancetta.toml` still works.

### Added

- PAN-570: `[network.wavelog]` uploads each completed contact to the operator's own Wavelog server (API v2, Wavelog 3.1.0 or later) as one ADIF record through the durable upload queue: `POST /index.php/api/v2/qso` with a bearer token and `station_profile_id`. A duplicate (`skipped`, no error message) counts as uploaded; a 401/403, 404/405 or redirect stops Wavelog uploads until restart; 5xx and timeouts retry. The address follows the `[alerts.webhook]` private-target rule (`allow_private_targets`), redirects are never followed, and the token is redacted from Debug output, errors and the queue. `pancetta doctor` gains an eleventh, advisory `wavelog upload` check that verifies the token, its `qso:write` scope and the station profile with a dry run that creates no contact. The TUI shows Wavelog as `W`. Wavelog never appears in the remote `qsoLogged` frame. Tested against a mock server only; a real-server check is pending.

- PAN-377: `pancetta --version` (and `-V`) now prints the commit, build date and target; `pancetta info` and the startup log show the same values. The date honours `SOURCE_DATE_EPOCH`. `pancetta completions zsh` prints a script generated from the binary's command line. Release builds verify that the binary names the checked-out commit and target.

- PAN-386: in FT8, Fox mode (Shift+X) now transmits like a WSJT-X Fox. The CQ and every Hound answer use a 60 Hz slot in 300-900 Hz (300, 360, ..., 900 Hz), held for the whole contact; the CQ takes the lowest free slot (300 Hz on an idle station). When no slot is free, engaging shows `Fox mode ON (CQ start failed: no free Fox slot in 300-900 Hz)` and a calling Hound is not answered. An RR73 to one Hound and a report to another air as one type 0.1 frame (for example `K1ABC RR73; W9XYZ <KH7Z> -08`) at the report's slot. Type 0.1 carries only even reports, so -7 airs as -08; the log keeps the unrounded report. A Hound's R-report is accepted on the Fox's own TX slot, and the contact is logged (ADIF, uploads, WSJT-X QSOLogged) only when the RR73 airs. Two Fox streams may sit 59 Hz apart; any pair with an ordinary stream keeps 75 Hz. New `pancetta_ft8::modulate_multi_tx_with_guard` takes the guard between signals as an argument; the Fox uses 9 Hz and `modulate_multi_tx` keeps 25 Hz (patch-level, outside the stable API). FT4 and FT2 Fox mode and non-Fox QSOs are unchanged. Verified with pancetta's native and ft8_lib decoders only; the manual check against a real WSJT-X Hound and an on-air run are pending. SuperFox is not supported.
- PAN-387: `[ui] theme` now selects the TUI palette: `dark` (default, unchanged), `light` or `high-contrast`; `[ui.accessibility] high_contrast = true` selects high-contrast. Every panel and overlay, including the pickers and modals, follows the theme. An unknown theme warns and uses dark. Restart required.
- PAN-320: `[audio] decimation_antialias_filter` (default `false`, restart required) opts the 48 kHz receive path into a unity-gain 31-tap FIR anti-alias decimator in place of every-fourth-sample subsampling, with its passband pinned flat to 4 kHz by tests and its CPU cost CI-budgeted under 5 ms per 15 s window. The FIR applies only at 48 kHz; other supported rates keep subsampling with a startup warning. The stage resets at every destructive DSP buffer flush (gain change, dial change, mode change, forward clock jump) and its 15-sample group delay is compensated in the decode-window anchor. The shipped default stays `subsample` until the recorded station A/B (quiet, busy, TX-desense; see `docs/measurements/PAN-320-decimation.md`) shows the FIR decoding strictly more merged messages; the local `decimation-ab` research binary runs that comparison once the PAN-393 captures exist.
- PAN-304: Keep rotating, byte-exact startup snapshots of changed `qsos.adi` logbooks. Enabled by default with seven copies; directory and retention are configurable.

- PAN-568: `pancetta support-bundle --output FILE` writes one owner-only (0600 on Unix) `.tar.gz` for a bug report: an offline `doctor --json` report, the effective config with every secret replaced by `<redacted>`, version details, the `pancetta.log` files changed in the last 24 h (at most 20 MiB in all) and a manifest listing each file and every omission. Redaction runs in two passes, by field and by value (raw and JSON- and TOML-escaped, plus the home directory path and name); the webhook URL and the ntfy topic are secrets now, and `Debug` of the alert configs hides them too. A config that cannot be parsed leaves its text and the logs out, the manifest says so, and the command exits 0. It never replaces an existing file, never uploads anything, and opens no network socket, audio device, rig connection or instance lock. Adds `pancetta_core::error_redaction::redact_all` (whole-text redaction without the display trim and clip).

- PAN-575: pancetta can now show which stations are likely to confirm a contact, using the same public ARRL file WSJT-X and GridTracker use. With `[network.lotw_activity] enabled = true` (off by default; restart required; full-screen TUI only — `--plain`, `--headless` and `--replay` never download), pancetta downloads `https://lotw.arrl.org/lotw-user-activity.csv` at most once every seven days, keeps a saved copy at `<data-dir>/lotw-user-activity.csv`, and replaces it only after the whole file validates, through a temporary file and an atomic rename; the request is HTTPS, capped at 16 MiB, and carries no credentials. A failed download keeps the saved copy, keeps any markers it supports, and logs one warning (`LoTW activity refresh failed`); the saved copy loads off the startup path, so a pending download never blocks startup. Band Activity and DX Hunter append ` L` to the callsign cell — after every existing marker, and only when the two cells fit the 12-column budget — and the station card appends `LoTW` to its first line when the whole line fits; the marker is text, so it reads without colour. A station is marked when its newest matching row (exact callsign first, then the base call for `/P` and `/M`) is no older than `max_age_days` (default 365, inclusive). The marker is display only: it never changes scoring, calling or logging, and says the station uploaded recently, not that your contact will be confirmed. Loopback tests with an invented fixture only; the ARRL download has not been run from the merged build.

- PAN-340: `rig.model` now accepts any Hamlib model — a name from the bundled Hamlib 4.5.5 catalog (`"IC-7300"`, `"KX3"`, `"Barrett 950"`), a manufacturer-qualified name, or a numeric Hamlib model ID (`"1045"`), so rigs newer than the bundled catalog still work by number. Case, hyphens and spaces are ignored when matching names; ambiguous names and all-digit model names require the manufacturer-qualified form or the numeric ID. Unknown, malformed or ambiguous values fail config validation with the closest matches and a `rigctl -l` numeric-ID hint, and `pancetta doctor` reports the same message. Selecting more models adds no hardware qualification: only the FTdx10 is radio-qualified. Empty and `Generic` keep their placeholder behavior, and external `rigctld` users with an unknown name must now use its numeric ID.
- PAN-348: `pancetta import-confirmations <file.adi>` merges LoTW confirmations into uniquely matched contacts with a verified backup and restart rebuild marker. `[autonomous] needed_means = "unconfirmed"` keeps worked but unconfirmed entities needed locally. The default remains `"unworked"`; ATNO and duplicate rules are unchanged.
- PAN-345: DX-cluster spots now honour `[network.dx_cluster.filtering]`. `bands` and `modes` allowlists, inclusive Hz limits and `duplicate_window_minutes` (`0` turns it off) apply locally before a spot reaches DX Hunter, and a filtered spot no longer suppresses the next accepted one. With the cluster enabled, an invalid band or mode name, or inverted limits, is now a startup error instead of being ignored. Spots keep their parsed mode (CW stays CW, unknown is `Unknown`, never FT8), and DX Hunter gains a `Band` column for every row. `dxcc_filters` is still not applied. Live-cluster qualification is pending.
- PAN-276: Optional `rig.data_mode` and `rig.data_passband_hz` apply an exact CAT mode at connection and after commanded frequency or split changes. TX waits for confirmation. Omit the settings for manual rig-mode control. Hardware qualification is pending.
- PAN-573: the autonomous `[autonomous] cq_direction` now airs as a directed CQ (`CQ DX <call> <grid>`), and every repeat and offset nudge keeps the modifier. Behavior change for existing configs: before, the direction was rendered and then dropped, so every autonomous CQ went out plain. A modifier is 1 to 4 letters (`DX`, `POTA`) or exactly 3 digits (`123`). An invalid `cq_direction`, or a callsign that cannot carry a modifier on the wire (a four-letter suffix such as `K5TEST`, or a compound call such as `PJ4/K5TEST`), posts one warning per CQ cycle and calls a plain CQ; it never fails config load. A CQ from a remote client is still plain.

- PAN-354: Missing QSO SNR reports show a muted dash; measured reports share one colour scale across panels. Offset controls and held manual placement accept 200–2800 Hz. Placement zoom shows Assigned ownership without a placeholder Quiet column. Callers keeps its hint inside the border, and short QSO panels show complete priority lines.

### Changed

- PAN-318: the FT8 decode coordinator now overlaps the ft8_lib reference pass with the native AP pass instead of running them sequentially. Both passes start together (two-party barrier, in-worker start timestamps), are joined before the reference-first merge, and each keeps its own panic guard — a panic in either pass preserves the other's results. The reference pass runs on its own long-lived decoder instance, rebuilt in lockstep with the native decoder and re-seeded every window with the native learned-callsign snapshot, so merged decode sets are unchanged (asserted on five off-air fixtures under the Standard 250 ms budget). The waterfall is generated after the joined pair rather than before the native call: `pre_native_ms` no longer charges the waterfall FFT or the ft8_lib pass, and per-window `ft8lib_ms`/`waterfall_ms`/`pre_native_ms` are additionally recorded in bounded internal timing histograms (debug distribution line every 32 windows). A successful FT8 window derives its waterfall from the reference pass's own monitor FFT (owned 0–3000 Hz magnitude grid, converted onto the legacy display geometry — same row partition, time labels and bin axis — with no second spectrogram); the legacy waterfall generator remains as the fallback for non-FT8 protocols, a caught reference panic and the FFI stub build, and the TUI/allocator/remote-gateway fan-out is unchanged for both sources.

- PAN-328: `pancetta-dx::DxError` now stores a private `Box<DxErrorInner>`. Construct variants with `DxErrorInner::Variant(...).into()` and inspect them through `error.kind()`. Display text, source conversions and upload classification remain unchanged.

- PAN-661: operators can call a directed CQ by hand. `Shift+J` opens a CQ modifier prompt on the QSO Status panel; type 1 to 4 letters (`DX`, `POTA`) or exactly 3 digits (`123`) and press Enter, and the next `c` sends `CQ POTA <call> <grid>`. Every repeat and an offset nudge keep the modifier. Enter on a blank prompt clears it, Esc keeps it, and an invalid entry keeps the prompt open with the rule on the status line. The modifier lasts for the session only and shows in the panel title (`QSO Status — CQ POTA`). A callsign that cannot carry a modifier on the wire is refused before anything is queued, with a status line that says how to clear the modifier. A CQ from a remote client is still plain.

- `pancetta-ft8` 0.9.7: the encoder and modulator are in every build. A program that uses the crate with default features (manta) now gets the decoder passes the station runs: A7 templates, cross-sequence A7 and the GFSK subtraction reference. Before, turning those flags on did nothing in that build. `transmit` now adds only the audio/PTT transmitter (`Ft8Transmitter` with `cpal`, `serialport` and `tokio`) and turns on the `serde` feature, so a `transmit` build also gets the crate's serde derives. `decode_cycle` output is unchanged (PAN-331).

### Fixed

- PAN-529: Calls to a compound-callsign station now carry our full callsign and grid. Numeric reports and closing acknowledgements can complete the exchange, and resolved partner callsigns reach the QSO engine and logbook. Automated reference-decoder coverage only; live on-air qualification remains pending.

- PAN-399: DX Hunter keeps a station's `!` (all-time new entity) after a cqdx spot refresh when the local logbook says it is all-time new. The `!` now follows the Pri score and Why text the row shows, so a later decode or a worked contact moves them together. Band Activity, the station card and everything sent to cqdx or remote clients are unchanged.

- PAN-305: The next contest serial number is saved with a crash-safe atomic write (synced temporary sibling, atomic rename) instead of a truncating `fs::write` whose errors were ignored, so a crash mid-write can no longer leave the serial file empty and reset numbering to 001. A failed save is now returned to the contest-response caller instead of being silently swallowed. This fixes persistence only; the dormant contest-exchange scaffolding is not activated by it.
- PAN-335: The Linux service waits for pipeline initialization and restarts after missed coordinator health passes. `pancetta doctor` now checks enabled network services, log disk space and microphone permission separately, with a fix for each problem. Real systemd restart and macOS TCC qualification remain pending.
- PAN-355: Replay sessions show a neutral `TX: REPLAY` title-bar chip from the first frame, regardless of the selected TX policy.
- PAN-349: WSJT-X UDP now sends FT4 decodes and active-contact Status fields, including our report, RX offset and accepted TX message. FT8/FT4 periods are populated while idle too. Verified with packet goldens and local sockets; live GridTracker/JTAlert qualification is pending.
- PAN-346: Needed and ATNO now match DXCC entity IDs across alternate prefixes. Exact calls and KG4 length rules correct entity resolution, and local history shares identity across cty subdivisions.
- PAN-350: Band Activity now shows DX Hunter’s needed, ATNO and new-grid markers and need colours. Historical grids only use a new-grid verdict when it matches their locator. Wider Call and Grid columns keep markers visible.
- PAN-282: Rebuilding the QSO index now swaps in a complete temporary database, preserving the old index if interrupted.
- Touching an unchanged ADIF no longer rebuilds the index; changed contacts are detected even with equal file times.
- Legacy QSO migration keeps a backup and refuses unreadable rows instead of writing a partial logbook.
- PAN-277: Shutdown now drains queued PTT-off through Hamlib before stopping it, including the TX worker's cancellation fallback. The independent direct rigctld unkey now allows 3 s per reply within a 6 s budget, so a rig taking 1.5 s to answer can unkey. Previously Hamlib exited before reading the unkey and the direct attempt had only 500 ms. Unresponsive rigs can add about 13 s to shutdown.
- PAN-281: A QSO written to `qsos.adi` now survives a power cut or OS crash right after it is logged. Each record is synced to disk before the write returns, about 1 ms per QSO. Every connection to `qso.db` now syncs its commits too; before, one of its five connections did not.
- PAN-285: PSKReporter uploads keep at most `[network.psk_reporter].max_pending_reports` reports (default 2000) while they cannot be sent. When the queue is full, the oldest report is dropped and the log says how many. A backlog now goes out in datagrams of at most 1400 bytes, and reports leave the queue only after their datagram is sent, so a long outage no longer makes every later upload fail with "Message too long". FT4 decodes are reported as FT4, not FT8, and FT2 decodes are not reported. Each report now carries `informationSource` 1, the receiver descriptor is an options template, and every set is padded to four bytes, as https://pskreporter.info/pskdev.html describes. Whether pskreporter.info accepts these reports is still unchecked.
- PAN-347: Hawaii, Alaska, Puerto Rico and other entities that share letters with your callsign or with calls in your log are no longer treated as already worked, and a German call on a new band is marked new whatever its prefix. `[station] dxcc_entity` no longer affects needed status; pancetta takes your home entity from `callsign`.
- PAN-272: When the radio does not acknowledge a PTT-off, Pancetta now keeps its PTT watchdog running and retries the unkey every second until the rig confirms it or a new transmission takes over with its own unkey and a fresh timer, and the readiness strip shows "⚠ PTT MAY STILL BE KEYED — check radio". Before, the watchdog stopped as soon as the PTT-off was sent, so a rejected unkey left the radio transmitting with every indicator saying it was not.
- PAN-288: A dropped DX-cluster connection now reconnects. Pancetta waits `[network.dx_cluster.connection] reconnect_delay_seconds` (default 30 s), doubles the wait after each failed try up to ten times that delay, and returns to the base delay after a session that lasted a minute. Before, the DX-cluster task used a full CPU core for the rest of the session and never reconnected. A cluster that is down at startup is now retried instead of disabling DX spots. `timeout_seconds` in the same section now sets the connect timeout. `reconnect_attempts` is not a limit: Pancetta keeps retrying. A spot line whose time ends in `Z` but holds non-ASCII text is now ignored instead of stopping the cluster reader.
- PAN-356: In FT4, the autonomous operator now acts on every other 7.5 s slot, matching its configured parity. Before, it acted on two slots in a row and then skipped two.
- PAN-334: `--audio-device`, `--no-audio`, `--wav`, `--replay` and `--test-tx` given to a subcommand other than `run` now exit 2 with "applies only to the receiving service" instead of being ignored, and `--test-tx-offset` now requires `--test-tx`. `benchmark-decode --format` accepts only `text` and `json`, so a typo exits 2 instead of printing text. `test-rig --ptt` with CAT PTT now says the serial test does not key CAT PTT.
- PAN-279: A frame that arrives too late to replace the one on air now goes out in its own next slot instead of being lost. Replacing an autonomous CQ with a newer frame for the same QSO no longer undoes the CQ. A multi-TX stream left out of a bundle now gives back its call count.
- PAN-280: A QSO is logged (ADIF, uploads, WSJT-X `QSOLogged`) only after its closing 73 has aired. A 73 the transmitter drops or refuses leaves the QSO open in its pre-73 state for 45 s, with no timeout, and says `73 to <call> was not sent; QSO not logged, still open`; a QSO opened directly at 73 is marked `closing 73 not sent, not logged`. A 73 with no transmit outcome is treated as not sent after six slots (FT8 90 s, FT4 45 s, FT2 30 s). A dropped auto-73 resend no longer uses up one of the three auto-73 resends. A remote client's brand-new QSO opened at 73 or RR73 now checks the client's TX permission, retires any older same-call QSO and creates the new QSO under one lock; a disarm or arm expiry after that check is caught when the 73 would key, and the QSO is then not logged.
- PAN-275: When a station repeats RR73 more than 45 s after a manual QSO completed, but inside the 3-minute auto-73 window, Pancetta re-sends 73 for the existing QSO. It no longer logs a second contact in `qsos.adi`, the QSO database, logbook uploads or the WSJT-X relay, and the limit of three automatic 73 re-sends holds. Automatic caller answering no longer opens a new QSO for such an RR73 either.
- PAN-289: A manual call queued for the other window now expires after 10 minutes of real time, including time the computer spent asleep. Before, a call queued just before a sleep could be keyed right after wake. An expired call is also discarded when a QSO finishes, not only by the 15-second check.
- PAN-278: When Hamlib's command queue drops the key-down, the frame is now reported as not sent and its audio is not played, so the QSO engine retries it instead of counting it as aired. A tune in that state is abandoned. `--replay` and builds without `pancetta-hamlib` are unchanged.
- PAN-273: The transmitter now retries its PTT-off at the end of every transmission (normal, multi-stream, tune, clock-step guard and supersede) when Hamlib's queue is momentarily full, and keeps its fallback unkey armed until one is queued. The transmitter's next transmission waits for that fallback unkey first, so it cannot cut the new transmission short. Before, a dropped PTT-off was treated as sent and the rig stayed keyed until Hamlib's 14 s watchdog.
- A QSO that completes while pancetta is shutting down is now written to `qsos.adi` (PAN-274). Before, quitting during a QSO's final exchange queued its ClubLog, QRZ Logbook, eQSL and cqdx.io uploads but left the QSO out of the logbook. If the logbook writer falls behind the QSO event stream, the log now reports it as an error. A call deferred until another QSO's 73 clears is no longer started once shutdown has begun.
- PAN-284: The DX Hunter no longer looks up every row's DXCC entity on every frame. Each row resolves its entity once, and the lookup itself is an index instead of a scan of 7,173 prefixes. Entity names are unchanged.
- PAN-271: Pancetta now starts `rigctld` with the correct Hamlib model for seven configured rig names. Each previously used another radio's backend: `FT-991`/`FT-991A` 1036 to 1035, `FT-891` 1038 to 1036, `FT-710` 1046 to 1049, `FTdx101MP` 1040 to 1044, `TS-590`/`TS-590S` 2026 to 2031, `TS-590SG` 2026 to 2037, `TS-890`/`TS-890S` 2029 to 2041. Every name accepted before is still accepted. If the installed Hamlib is too old to know a rig's model, `rigctld` now exits at startup and Pancetta reports a CAT connection failure, instead of running another radio's backend; the log line `Spawning rigctld` names the Hamlib model, and `rigctl -l` shows whether your Hamlib has it.
- PAN-264: On macOS, pancetta started over ssh, in a tmux session started over ssh, or by the LaunchAgent now asks for its own microphone approval and hears the rig after you approve once at the Mac. Until then the station waits and says how to approve, instead of running on silence. Each new pancetta binary needs approving once. `PANCETTA_MACOS_RELAUNCH=0` restores the old behavior.
- PAN-267: The shipped macOS LaunchAgent keeps supervisor logs across a reboot: `StandardOutPath`/`StandardErrorPath` now point at `~/.pancetta/logs/launchd.out.log` and `~/.pancetta/logs/launchd.err.log` (persistent home-directory paths) instead of `/tmp` (cleared at boot). The install steps now create the directory and customize both paths before loading. Existing installations must unload, re-copy and re-customize the plist to pick up the new paths (see `docs/RUNBOOK.md`); these two files are not rotated.
- PAN-260: Preserve autonomous duplicate protection across restarts and audio-offset changes. Load dated worked history for every band so band switches show and rank prior contacts correctly. Refuse automatic calls when required history is unavailable.
- Hound mode now follows the WSJT-X Fox/Hound convention (PAN-259). The Hound calls at 1000-2700 Hz, sends its R-report at the Fox's own offset when the Fox reports it, and logs on the Fox's RR73 without sending 73. The `[hound]` defaults are now `call` 1000-2700 Hz and `response` 300-900 Hz; configs that set the old inverted values explicitly must update them (see `docs/CONFIG.md`).
- `pancetta-ft8` decodes DXpedition (type 0.1) frames in the WSJT-X layout: two Hound calls, the Fox's 10-bit call hash and a 5-bit report. `K1ABC RR73; W9XYZ <KH1/KH7Z> -08` now yields RR73 to K1ABC and -08 to W9XYZ from the Fox; an unknown or collided Fox hash yields no QSO action. The new `Ft8Encoder::encode_dxpedition_contacts` replaces `encode_dxpedition`, which is deprecated and now returns an error (PAN-259).
- PAN-287: A manual call parked for the other TX window on the old band is now dropped on a band change, with `Queued call to <call> dropped — band changed`. Before, it could promote and transmit on the new band.
- Remote clients can no longer retune the rig while it transmits, or move a local or autonomous QSO; the client receives an error saying why (PAN-252).

### Changed

- PAN-287: Space on a DX Hunter cluster or cqdx spot (a row never heard locally) now QSYs the rig to the spot's standard FT8/FT4 dial and calls at the spot's audio offset (`spot RF − dial`). A spot with no usable offset (outside 200-2900 Hz, such as a dial-only `14074.0` spot) calls at the frequency allocator's offset. While a frame is airing, the QSY and the call wait for PTT-off, for at most 30 s. Space refuses, with a status line, a spot off the active mode's sub-band, FT2 mode, a band not in your band list, a QSY across a QSO whose partner has answered, and a QSY with no rig control. With `rig.data_mode` set, the rig's data mode is reapplied after the QSY (PAN-276); otherwise the mode is left as is. Any dial change pancetta commands (band keys, Shift+F, spot QSY) now clears the allocator's old-band spectral data, so TX Placement is empty until the new dial's first snapshot.


### Removed

- The `pancetta-hamlib` Cargo feature of the `pancetta` crate. Rig control is always built in, and `cargo build -p pancetta --no-default-features` compiles again (it failed with 77 errors, GitHub #270). Release builds are unchanged (PAN-331).
- PAN-334: `--metrics` and `--metrics-port` are gone. They never served metrics: the Prometheus exporter sat behind the off-by-default `prometheus` feature, and nothing recorded a metric. A service unit or script that passes either flag now fails at startup with exit 2, so remove the flag (under `Restart=always` a unit would restart until its start limit). The `metrics`, `prometheus` and `tracing-json` cargo features are gone too.
- PAN-334: `pancetta benchmark` is gone. It printed "not yet implemented" and exited 1, so use `pancetta benchmark-decode` or `cargo bench`. `run --callsign`, `--frequency` and `--power` are gone. They were ignored, so set the station in the config file or pass `--config`. `test-audio --device` and `--duration` are gone. `pancetta test-audio` now lists devices with or without `--list`, and `pancetta doctor` checks the input level.
- Removed the unused `[audio.agc]` configuration and TUI `auto_gain` field
  (PAN-247). Legacy sections still load with one warning that the setting
  no longer exists and has no effect. Manual `audio.levels.input_gain_db`
  remains available.

### Added

- Show slot progress, current parity and station TX parity in the title bar, including the narrow-terminal resize screen (PAN-352).

- PAN-393: `[audio.recording] raw_capture_minutes` records one raw 48 kHz WAV per FT8 slot for that many minutes after start, into `raw48/` inside the recording directory, so decimation changes can be tested on real captures. It is off by default (0) and needs `auto_record = true` and a 48 kHz capture device. Files are named with the UTC slot time and band, `_tx` marks a slot our transmission overlapped, and `raw48/` stops at its own 2 GB cap while decode-window recording continues.
- PAN-380: `pancetta-ft8/README.md` lists the crate's stable API (the cycle API manta calls and the window API from dispensa Q-0085) and its compatibility policy. `pancetta-ft8/tests/stable_api_guard.rs` fails to compile, naming the item, when a change breaks one of those signatures, fields or trait bounds. The README's configuration example and parameter table no longer use the nonexistent `time_range` field.
- PAN-347: Without cqdx.io, or while it is unreachable, pancetta derives needed and all-time-new entities from `qsos.adi` and says so (`local logbook`). DX Hunter shows `new mode FT4` when an entity was never logged in the current mode, and the station card shows `worked-unconfirmed` or `confirmed` from the QSL and LoTW fields in your log.
- PAN-334: `--log-format json` now works. Each log line in `~/.pancetta/logs/pancetta.log.*` and, with `--headless`, on stderr is one JSON object: `timestamp`, `level`, `target`, `threadId`, `fields` (the message and the event's other fields) and, inside a span, `span` and `spans`. Headless text logs stay on stdout and are unchanged. The daily file keeps its name, so the day you switch formats holds both.
- PAN-271: `docs/SUPPORTED_RIGS.md` lists every rig Pancetta starts `rigctld` for, with its `rig.model` names, Hamlib model and CAT, audio and TX test status. It is generated from the rig table in `pancetta-hamlib/src/models.rs` and drift-tested. The Yaesu FTdx10 is the only rig with a recorded hardware test. `pancetta doctor` points an unknown `rig.model` at the page.
- PAN-261: optional `autonomous.pounce_min_tier` admits pounce targets by DX tier and uses the weighted score within each tier. Opt-in bell, ntfy and webhook decode alerts have independent tier thresholds. `Shift+W` edits persistent watchlist pins, which alert when heard and disappear when removed or worked. Auto watchlist expiry is configurable.
- PAN-50: opt-in contest-period scoring, multiplier and duplicate tracking for Kansas FT4/FT8 and SC fixed digital, with durable ADIF identity and a TUI score strip. Missing SC county evidence stays pending.

- `pancetta-ft8`: standalone decoder contract for other programs (PAN-176).
  A new cycle-level API — `decode_cycle(samples, protocol)` and the
  reusable `CycleDecoder` — accepts one full 15 s FT8 (180 000 samples) or
  7.5 s FT4 (90 000 samples) 12 kHz mono cycle, sample 0 at the slot
  boundary, and returns the same decode set the station gets for that
  audio: the ft8_lib C reference pass merged with the native AP pass under
  a neutral `ApContext` and an unlimited budget (`merge_ft8lib_first`).
  Message texts and frequencies match the station exactly; SNR within
  1.0 dB and DT within 0.15 s, with DT slot-boundary-relative. A CI gate
  (`tests/standalone_deps_test.rs`) now fails the build if any
  audio-device, rig-control or network crate (cpal, alsa, serialport,
  rppal, hamlib, tokio, reqwest, …) enters the default dependency tree,
  and `examples/decode_cycle.rs` is the runnable usage doc. The crate
  carries its own explicit version (0.9.6) decoupled from the workspace,
  pinnable via the `pancetta-ft8-v<version>` git tag documented in
  `pancetta-ft8/README.md` and `docs/decoder-crate.md`.
- Per-band preamp and attenuator presets apply on Pancetta-commanded band changes. Press `G` to save the current rig gain for this band (PAN-245).

- Pending-upload queue for ClubLog, QRZ Logbook, eQSL and cqdx.io uploads
  (PAN-57). Each completed QSO's uploads are saved to
  `~/.pancetta/upload_outbox.json` before the first attempt and leave it only
  when the service accepts them, so an outage, a rate limit or a restart no
  longer loses an upload. Transient failures (5xx, 429, timeouts, refused
  connections) are retried with capped exponential backoff and then every 5
  minutes, and the queue is sent again at every start. A rejected login or
  record now shows as an acknowledgeable readiness-strip warning
  (`⚠ QRZ LOGBOOK LOGIN REJECTED`, `⚠ CLUBLOG REJECTED 1 QSO`,
  `⚠ EQSL UPLOAD RETRYING · 4 QUEUED`, `⚠ UPLOAD QUEUE FULL`) with details in
  Shift+S and one Shift+D row per change; upload warnings never hold TX.
  LoTW keeps its single tqsl attempt.

- Local TX log (PAN-122): every transmitted frame is appended to
  `~/.pancetta/tx-log.jsonl` as one JSON line (`v`, `utc`, `mode`, `dial_hz`,
  `offset_hz`, `text`, `origin`, `qso_id`), headless or with the TUI. The TX
  worker writes each record itself (never through the message bus) with one
  `write_all` plus `sync_data` once the frame's audio is handed to the audio
  output, so the record survives a burst of decodes or a crash right after.
  Each bundle item gets its own line. The file rotates at 8 MiB and keeps 7
  archives (`tx-log.jsonl.1` … `.7`, at most 64 MiB). `--replay` writes
  nothing. A write failure never stops TX: it shows as an `ERROR` line that
  carries the frame text, and a disk slower than 250 ms shows as a `WARN`
  while the record is still written when the disk responds.

- DX Hunter explains its ranking (PAN-94): a `Why:` line on the Station card,
  a `Why` column on wide DX Hunter panels, and `w` for the full score breakdown.
  A `/P`-style suffix now reads `maybe POTA/SOTA (/P suffix)`; it is a callsign
  guess, not a confirmed activation.

- `pancetta import <FILE> [--dry-run]` (PAN-127): bring an existing ADIF
  log from WSJT-X, N1MM, LoTW, QRZ or another logger into Pancetta. New
  contacts are appended to `~/.pancetta/qsos.adi` with every field kept as
  written and indexed into `qso.db`, so `pancetta export` and the next
  start's worked-station history include them. A contact already in your
  logbook (same callsign, band and mode, starting within 30 minutes) or
  repeated in the file is skipped, so re-running an import adds nothing.
  Records that cannot be read are listed by position and callsign, and the
  rest still import. The logbook is copied to `qsos.adi.bak` (or the next
  free `.bak.N`) and the copy checked before anything is written; the output
  names it. Each import that adds contacts saves a receipt in
  `~/.pancetta/imports/`, and `pancetta import --undo <RECEIPT>` removes
  exactly the contacts that import added, keeping everything logged before
  or since, even while Pancetta runs (PAN-214). `--dry-run` shows the result
  and changes nothing. Imported contacts are never uploaded.

- Config hot-reload is now real for remote-access settings (PAN-103): saving
  `pancetta.toml` while pancetta runs applies remote-access revocations to the
  running station — `[network.station_agent].remote_tx_enabled = false`,
  removing a `tx_allow_list` entry, `[network.station_agent].enabled = false`,
  and the WSJT-X UDP channel's consent. Every save shows a `Config reloaded`
  line (or the load error) in the TUI diagnostics, and grant-direction or
  other edits say a restart is required. Deleting the default
  `~/.pancetta/pancetta.toml` revokes what only it granted; deleting a
  `--config` file keeps the previous config and says so. `docs/CONFIG.md` now lists exactly
  which settings apply live and which need a restart, and `docs/RUNBOOK.md`
  has a procedure for revoking a remote client.

- Readiness strip (PAN-89): row 1 of every view now answers "can I transmit,
  and what's blocking it?" with a TX verdict chip (`✓ TX READY`, `✗ TX HELD`,
  `■ RX ONLY`, `◌ TX WAIT`, `⚠ TX OPEN`) and one chip per active condition.
  Red blockers (PTT may still be keyed, rig control restarting, rig CAT link
  lost, TX audio output dead, audio input dead) stay until resolved; yellow
  warnings (clock skewed or unverified, decoder stub, TX audio on the system
  default, RX fallback, silent input, RF but no decodes, degraded components,
  errors) stay until resolved or acknowledged with the new `!` key. Decodes
  can no longer erase them. A failed Hamlib teardown that could not force PTT
  off now shows `⚠ PTT MAY STILL BE KEYED — check radio` until the rig
  confirms PTT off, and an unreachable pool.ntp.org shows `⚠ CLOCK
  UNVERIFIED`. Shift+S gains a readiness section listing every item,
  acknowledged ones included, plus RX-input and clock rows.

- In-session clock-skew monitor (PAN-114): a live session (TUI or
  `--headless`; never `--replay`/`--wav`) sends one SNTP query to
  pool.ntp.org 30 s after start and then every 30 minutes, plus one re-check
  after a detected clock step (never sooner than 30 minutes after the last
  query, per the NTP pool's SNTP client terms). When the system clock is
  0.3 s or more off UTC — FT8's decode margin — the title bar shows
  `⚠ CLOCK 0.42s SLOW` (or `FAST`) in the alarm slot, after `AUDIO DEAD` and
  `DECODER STUB`, and Diagnostics (Shift+D) plus the headless console log a
  `clock.skew` Warn with the per-OS NTP fix. Sleep/wake and NTP steps log a
  `clock.step` entry and clear the chip until the next reading.
  `pancetta doctor` now reports WARN (exit code unchanged) for offsets from
  0.3 s to under 1.0 s, which it used to PASS.

- Adaptive TX-offset switching (PAN-72): in `AUTO` TX-frequency mode, an
  in-progress QSO that goes `[autonomous] qso_stall_switch_after` of its own
  transmit slots (default 4) without the DX advancing — **silence now
  counts, not just a repeated frame** — moves to a fresh offset picked by
  the smart frequency allocator. If
  it stalls again on that new offset it reverts to the last offset the QSO was
  known to work on, ping-ponging rather than wandering. New `u` keystroke forces
  the same move on demand without leaving `AUTO`: it nudges the active QSO, or
  the CQ-hunting offset when no QSO is running. In `HOLD` the nudge reports a
  no-op instead of breaking your pinned offset. Replaces the old blind
  identical-repeat `+300 Hz` hop, which never noticed silence and ignored both
  the spectrum and our other active streams. `[autonomous]
  cq_no_response_switch_after` default lowered 5 → 4 to match.
  Safeguards on the switch decision: concurrent QSOs resolved in the same
  slot are reserved against each other so two streams can never collapse onto
  one offset; a queued action is discarded if you switch to `HOLD`, if the QSO
  finished, or if the DX answered before it could be committed; a Hound's
  procedure-mandated QSY becomes the offset a later revert returns to (never
  one it moves away from); a caller answering an unanswered CQ counts as
  progress, so the CQ's stall streak does not carry into the exchange; a `u`
  nudge pressed before enough decode history has accumulated is retried rather
  than dropped; and an applied move refreshes the QSO banner immediately
  instead of waiting for the next state change.
  Further safeguards: a Hound's switch stays inside the Hound region it is
  currently pinned to (the low calling region before the QSY, the response
  region after), never wandering somewhere the Fox is not listening; a revert
  whose known-good offset another QSO has since taken allocates a fresh offset
  instead of stacking two streams; every switch is decided against the current
  slot's own waterfall and decodes rather than the previous slot's; `u` only
  reports "nudging active QSO" for a QSO the engine still has running, not one
  inside its trailing-73 grace window; and while TX is `DISABLED` the stall
  counter no longer advances, so a muted station never drifts off a working
  offset it never transmitted on.
  Final safeguards: a switching QSO now hard-avoids every other live QSO's
  offset — not only the ones relocating in the same slot — instead of relying
  on a scoring penalty that a crowded band can outvote; a Hound's region is
  re-checked at the instant the move is applied, so a Fox answering mid-decision
  can no longer have its mandatory QSY undone; and the offset a QSO just left
  keeps accepting replies (and stays the offset credited as "known good") for
  two slots, so the caller who answers the very transmission that triggered the
  move is no longer rejected — or answered with a duplicate QSO.
  Last pass: a frame already queued for transmission now follows the QSO to its
  new offset instead of going out on the one it just left, and an answer that
  arrives after a move credits whichever offset it actually came back on — so a
  hand-forced `u` nudge that immediately works is no longer "reverted" away
  moments later.
  Final pass: the DX's first signal report now counts as forward progress (it
  could previously be mistaken for a stall and the QSO moved away just as the DX
  answered), an operator-forced nudge on a split QSO credits the offset it moved
  TO rather than the one it left, a Hound response region above 2800 Hz is now
  actually searched instead of silently refusing every move, and a switch is
  scored against the slot the QSO really transmits in rather than slot-blind.
  Last hardening pass: after moving an unanswered CQ the receiver is now
  re-centred on the new frequency — it previously stayed listening on the
  abandoned one, so an answer to the CQ could never be heard and nothing ever
  corrected it. Alongside that: repeated `u` presses in one slot no longer
  corrupt the record of where a reply is expected, switching to Hold mid-move
  now stops the move, a recovery attempt that finds no free slot keeps its
  evidence instead of waiting out another full threshold, silence caused by an
  expired remote-TX arm no longer counts against the DX, and FT4/FT2 count
  stalls on their own (shorter) slot instead of FT8's 15 seconds.

- Saved rig-config bookmarks (PAN-61): the `i` rig picker can now save the current model/port/baud/PTT as a named bookmark (`F3`) and load one back into the form later (`F2`), without retyping. Builds on PAN-59's live rig-config switch.


### Fixed

- A remote client's Stop CQ now stops the station calling CQ. It previously
  did nothing (PAN-250).

- SWR protection now works (PAN-251). `[rig.power_control.protection]
  swr_protection` (on by default) and `max_swr` (default 3.0) were read by
  nothing. A reading above the limit while transmitting now halts all TX
  like Shift+Q and shows `⚠ High SWR …` on the readiness strip. A rig that
  cannot report SWR shows `⚠ SWR protection is unavailable on this rig`. A
  `max_swr` that is not a number above 1.0 now fails config validation
  while protection is on.

- The `ft8.desense` warning excludes our own transmit windows, uses a fresh
  same-band baseline, and requires healthy reception before TX (PAN-212).
  It no longer doubles as an unintended transmission heartbeat.

- `pancetta import` fixes from the PAN-127 review (PAN-214). Tag-shaped
  text inside a value counted in characters (`<NOTES:9>€€€<X:1>z`) now stays
  in the value instead of becoming a field: the reader decides once per file
  whether lengths count bytes or characters, and reads bytes, Pancetta's own
  convention, when nothing in the file decides it. A length that runs past
  its record (`<COMMENT:999>`) no longer swallows the contacts after it; that
  record is listed as `Field length does not match its value: COMMENT:999`
  and the next one imports; a value that is itself a whole tag (`<NOTES:5><EOR>`)
  still reads when ignored text follows it. `pancetta export` keeps an imported field's type
  indicator (`<APP_LOGGER_SCORE:2:N>42`, which it wrote as
  `<APP_LOGGER_SCORE:2>42`). An import and Pancetta's own logging now take
  turns at `qsos.adi` through the lock file `qsos.adi.lock`: an import that
  finds Pancetta writing prints `Waiting for Pancetta to finish writing to …`
  and refuses, changing nothing, if the logbook is still busy after 30
  seconds; a QSO completed during an import is written after the imported
  contacts (after 60 seconds it is written anyway, never dropped). Undo removes only the imported contacts,
  so a contact logged while the import ran, or since, is kept; the old undo
  restored the pre-import backup and lost it.

- A QSO that completes while pancetta is shutting down keeps its ClubLog,
  QRZ Logbook, eQSL and cqdx.io uploads (PAN-232). Shutdown now cancels a
  QRZ XML lookup still in flight and queues the uploads without the
  looked-up grid or state, instead of losing them when the lookup outlasted
  the 2-second shutdown window; they are sent at the next start. Shutdown
  with uploads enabled no longer waits out that window when nothing is in
  flight. An unreadable upload queue file is now renamed to
  `upload_outbox.json.corrupt-<seconds>-<random id>`, so a second one in the
  same second no longer replaces the first.
- DX Hunter rows scored from a cqdx spot now include the spot's reporter
  count, best SNR and age (PAN-227). The `w` breakdown shows them instead of
  `network reports: none` and `1.00` freshness, and stale spots or spots with
  a single weak reporter rank lower.
- The stall detector behind adaptive TX-offset switching could count one
  transmission twice when a keep-call re-send reached the TX worker just
  after the current slot's acceptance window, and so fire the TX-offset
  switch one unanswered transmission early. It now records the slot the TX
  worker actually scheduled each frame into, not the slot predicted when the
  re-send was emitted (PAN-223).

- TUI device, rig and bookmark saves now go to the file a `--config` symlink
  points to when you save, so after a dotfiles manager repoints the link they
  land in the same file reloads and the next restart read (PAN-200). Before,
  they kept writing to the file the link pointed to at startup. When that file
  already has bookmarks, a bookmark save or delete edits its list instead of
  replacing it with the list the TUI was showing. A save through a symlink
  whose target is missing is refused, and the link is left in place.

- An autonomous CQ whose opening transmission is rejected by a full TX
  queue now clears its pending association and restores its speculative
  offset and unanswered-CQ count, even if the CQ stops before another
  transmission reaches the worker. Later rejected resends leave the
  accepted opening's outcome with the TX worker (PAN-238).

- Band Activity's own-TX rows and `tx-log.jsonl`'s `utc` now record when the
  audio output started playing each frame, including a mid-frame re-key,
  instead of when the TX worker queued its audio (PAN-71). When pancetta
  cannot confirm the start within 100 ms it keeps the old value and logs a
  warning.

- Stale-band decodes are now rejected by the QSO, autonomous, and WSJT-X
  relay receive paths (PAN-69, from the PAN-67/PR #336 review): a decode
  whose audio window closed before a band switch completed its CPU-bound
  decode work after the switch, and could then make the QSO path answer a
  station on the rig's new band via `maybe_answer_caller`, feed the
  autonomous decision cycle's `slot_messages`, or reach
  GridTracker/JTAlert tagged to a wrong-band Status dial. All three
  consumers now drop such decodes through one shared band-edge predicate
  (the same `is_band_change` comparison the C9 band-change teardown uses,
  fail-open on unknown dials — a CAT-less station behaves exactly as
  before). Unifying the relay also fixes a false positive: intra-band
  multi-MHz retunes (e.g. 28.5 → 29.5 MHz, both 10m) no longer drop
  valid WSJT-X-relay decodes.

- Retuning within a band no longer reports stations heard before the retune at
  the new dial's frequency (PAN-70). The decoder used to keep audio buffered
  on the old dial across an intra-band retune and label the whole window with
  the new dial, so a station was shown and uploaded off by the retune delta.
  Any change between two known dial readings, even 1 Hz, now discards the
  in-flight audio as a band change already did, so retuning can skip a decode
  window while the receiver refills.

- A frame that never airs now gives back its call, stall count and `Sent`
  timeline entry even when the QSO engine is briefly backed up (PAN-185).
  Before, that correction could be lost and the frame stayed counted. An
  autonomous CQ whose frame was swapped for a fresher one and then refused no
  longer counts as a failed CQ before the replacement airs; it now settles
  once, on what actually aired.

- Autonomous cqdx.io spot reports now carry the frequency of the band the
  decode was actually heard on when the station changes bands between a decode
  and its slot-tick report (PAN-68) — the same captured-dial fix PAN-67 applied
  to the TUI and PSKReporter. Each accumulated decode remembers the dial its
  own audio window was captured on, so a band switch (by the operator or the
  autonomous band-hopper) between the decode and the report no longer
  publishes the spot under the new band's frequency.

- The TX band-plan gate now sees split enabled at the radio's front panel or by
  another CAT client (PAN-206). The Hamlib poll loop reads split every 500 ms
  and refuses QSO TX and manual PTT outside the configured band plan. Rigs
  that cannot report split keep the previous behavior and log once per outage.

- DX Hunter no longer marks stations needed when cqdx.io's needed list never
  loaded. A failed cqdx.io start used to give every station outside your home
  and logged prefixes a `+` and the reason "needed entity (cqdx list)", and an
  empty answer from cqdx.io ("nothing needed") did the same. Now `+` appears
  only for entities on a loaded list, and an empty answer means nothing is
  needed. While the list is not loaded, the Why text reads "maybe needed
  entity (cqdx list not loaded)", and a row scored before the list changed
  reads "maybe needed entity (cqdx list changed)". While a configured cqdx.io
  has not delivered its list, the readiness strip shows `⚠ CQDX NEEDS UNKNOWN`
  (or `⚠ CQDX GRID NEEDS UNKNOWN` for the needed-grid list). After a failed
  start pancetta now retries in the background instead of leaving cqdx.io off
  until restart; a token problem still needs a fix and a restart. A
  needed-grids 404 is recorded as not offered, not as "no grids needed".
  Autonomous ranking during an outage is unchanged, and remote clients see
  `needed` as false while the list is unknown (PAN-93).

- Contest QSOs no longer stamp ADIF's `CONTEST_ID` field with pancetta's
  internal profile slug (PAN-52). `CONTEST_ID` is now written from the engaged
  contest profile's `adif_contest_id`, which must be a value from the ADIF
  3.1.5 Contest_ID enumeration (e.g. `KS-QSO-PARTY`, `WFD`, `NAQP-CW`). The
  built-in `us-state-qso-party` profile models the whole family of US state
  QSO parties, for which no single valid ADIF id exists, so those QSOs log
  with no `CONTEST_ID` at all — an absent field is legal, unambiguous ADIF,
  unlike a slug no logbook service can interpret. Third-party ADIF imports
  still re-export their original `CONTEST_ID` verbatim. Nothing calls
  `engage_contest_profile` in production yet, so no previously exported ADIF
  file is affected.

- A keep-call frame that never airs now gives back its own call, stall count
  and `Sent` timeline entry even when you resent the same message for that QSO
  after it was queued (PAN-183). The TX worker used to hand back the newest
  frame with the same text, so it reversed your resend instead and left the
  failed frame's stall count, which could move the QSO to a new TX offset one
  cycle early. Each queued frame now carries the ID of the call it accounts
  for, and a frame that does not air reports that ID. The same fix covers
  multi-TX bundle items abandoned when another operator takes control.

- A manual call to a station you heard a few seconds earlier on another band
  or in another mode is no longer held for a cycle (PAN-146). The check before
  key-up that holds a call when the station was just heard transmitting on your
  slot (PAN-141) now counts only sightings from the band you are on and the
  mode you are keying in.

- `--replay` no longer starts feeding audio while pancetta is still loading
  your logbook history. With a large `~/.pancetta/qsos.adi`, decodes from the
  first slots could sit unprocessed behind that load, or be lost when the
  replay ended, so the results of a replay depended on how big your logbook
  was. The replay now waits until the QSO engine has its history and is
  listening, then starts at the next slot boundary (PAN-42).

- TX no longer keys late while another component is registering on the
  internal message bus (PAN-202). The key-down used to wait for that
  registration after every pre-PTT check had already passed, so a frame
  cleared as in time could key past the `tx_late_max_ms` cap. Every PTT-on
  (scheduled TX, multi-TX bundles, tune and manual PTT) now reaches the rig's
  command queue without waiting.

- Decode effort `Max` no longer delays a busy window's decodes by seconds on
  slower computers. Before an extra decode pass, pancetta now checks that the
  pass fits in the time left before the next slot, and skips it when it would
  not (PAN-165).

- A remote client that disarmed or lost control while pancetta was busy could
  still use up its manual-call budget. Repeating a call on an existing QSO
  charged the resend, and could advance or complete the QSO, after the
  permission check had already passed. The check, the rebind and the charge
  now happen under one lock. An automatic 73 resend that emits no frame
  because the client lost permission or the engine refused it no longer
  uses one of the three automatic resends (PAN-138).

- When another remote client took control, the previous controller's QSOs
  could hold the TX window and a QSO slot until the manual-call watchdog
  ended them, by default five minutes after they started. They now end with
  the reason "remote control passed to another client". The previous client's
  queued calls are dropped, so a waiting call from the new controller or
  local operator can start as soon as the window is free. This applies to
  `takeControl` and the first control action after the previous controller
  leaves. Disarming, a heartbeat timeout, releasing control or disconnecting
  without a new controller still leaves that client's QSO to resume (PAN-137).

- Pressing `u` just before the DX moved the QSO on (or before a caller
  answered an autonomous CQ) could record a new TX offset that nothing was
  ever sent on. The nudge is now dropped and the QSO stays on the offset it
  is really using (PAN-131).

- Pressing `u` to move an established QSO that had no TX/RX split could be
  undone automatically. The DX's next reply recorded the offset you had just
  left as the one that works, so if the QSO later went quiet it moved straight
  back there. The reply now credits the offset you moved to, and a later stall
  looks for a new offset instead (PAN-132).

- Pressing `u` while our frame was on the air could record the new TX offset as
  the one that works, even though the DX's next reply answered the frame sent
  before the move and nothing had gone out on the new offset yet; two `u`
  presses in consecutive slots did the same. After a move, the reply now
  credits the offset of the frame it actually answered, the one that aired in
  our slot just before it, so if the new offset later goes quiet the QSO moves
  back to the offset the DX heard. When no aired frame settles it, the previous
  rule applies (PAN-83).

- Pressing `u` on a Hound QSO right after the Fox's report moved it off its
  calling offset now moves the QSO at least `min_separation_hz` from its real
  TX offset, instead of leaving it in place or shifting it by only a few Hz
  (PAN-130).

- A DX that kept repeating its report to a manual QSO held back our
  keep-call R-report by a full slot after every decode. On FT2 that skipped
  re-sends and delayed the adaptive TX-offset switch to as late as the 11th
  repeat. A repeated report now leaves keep-calling to run exactly as it does
  while the DX is silent (PAN-129).

- The stall detector behind adaptive TX-offset switching counted every
  keep-call re-send, so it ran at twice the rate of real transmissions and
  moved a silent QSO after about two unanswered transmissions instead of
  `qso_stall_switch_after`. It now counts each of the QSO's own transmit
  slots once (PAN-128), attributing an emission to the slot the TX
  scheduler actually targets — the current slot while inside its
  queue-time acceptance window (`tx_late_max_ms` less the coalesce
  overhead, 1.7 s for FT8 by default), otherwise the next own-parity slot —
  so a re-arm pair aimed at one real TX opportunity can never count twice
  and trip the switch a transmission early (PR-review follow-up).

- The remote-access audit log (`~/.pancetta/agent-audit.log`) now stays
  within 4 MiB: it rotates at 1 MiB into `.1`–`.3` archives, caps long
  fields, and writes a `Summary` record for events it skipped because of the
  rate limit or a failed write (PAN-104). A failed audit write now shows
  `⚠ DEGRADED: Remote audit unavailable; events may be missing` in the
  readiness strip and logs an ERROR, and the warning clears itself once
  writes work again. Disarm and PTT-off never wait on the log. A pre-existing
  log over 1 MiB is reset on first use, so copy it elsewhere first if you
  need it.

- With concurrent QSOs, a request the transmitter set aside while another QSO was on the air can no longer be overtaken by a newer one, or lost when its queue was full (PAN-73). Before, the older request could key while the fresher one was discarded.

- The `i` rig picker now lists serial ports that appeared after pancetta started, so you can plug in a different rig and pick it without restarting (PAN-60). Opening the picker re-scans the ports without delaying TX, PTT or Shift+Q. A scan that finishes after you start editing keeps your edits. Reopening the picker after a rig change shows the configuration pancetta is actually using.

- A split change that never reaches the rig no longer changes the TX
  band-plan check (PAN-209). Remote and local split changes, and the split
  clear on a band change, are recorded only once Hamlib's queue accepts them.
  If the queue rejects every attempt, the check keeps the split the rig is
  still on, the SPLIT chip shows that split, and the Diagnostics overlay says
  the change was not delivered.

- Startup no longer wipes a legacy `qso.db` that has no `qsos.adi` beside
  it: it moves those contacts into `qsos.adi` as intended (PAN-127). A
  `qso.db` that is missing while `qsos.adi` exists is now rebuilt from it,
  so deleting `qso.db` really does rebuild the index at the next start.

- The ADIF reader no longer drops or merges records in headerless files or
  files with several records on one line, accepts `HHMM` times, and no
  longer loses the field after a non-ASCII value (PAN-127). One malformed
  record no longer hides the others when importing.

- The TX band-plan gate now refuses a frame that straddles the gap between
  two ranges of a `custom_bands` entry (PAN-208). The whole occupied signal
  must fit inside ONE allowed range; before, the low and high edges were
  checked separately, each landed in some range, and the frame keyed across
  the excluded gap. Built-in band plans behave as before.

- TX now refuses a stale frame when a TX-offset switch relocates its QSO while
  the worker waits for the PTT synchronization gate (PAN-145). A per-QSO
  relocation counter detects the change even before the coordinator updates
  its intent mirror. Single frames and summed bundles are dropped before PTT,
  with unaired-frame accounting and duplicate-suppression cleanup so a fresh
  request can retry. Other offset moves, such as the drift relatch and the
  Hound QSY, do not use the counter and behave as before.

- QSO log index and backups: when startup rebuilt `~/.pancetta/qso.db` from
  a newer `qsos.adi`, the SQLite logger had already opened the old file, so
  QSOs it logged that session never reached the live index and its startup
  backup failed (`database disk image is malformed` / `file is not a
  database`). The logger now opens the index after the rebuild, the first
  automatic backup waits 5 minutes after start, a failed backup no longer
  leaves a 0-byte `qso_backup_*.db` behind, and backups go to
  `~/.pancetta/backups` instead of `backups/` under whatever directory
  pancetta was started from.

- Autonomous collision listening no longer reports our own callsign as an
  interferer (`Collision detected with: ["W5AU"]`) when our own transmission
  is decoded back at our TX offset; portable/compound forms of our call are
  excluded too.

- A remote client's transmission stopped by a disarm (explicit, dead-man,
  heartbeat loss, TTL expiry or local kill) no longer depends on one
  best-effort message to unkey (PAN-135). PTT-off is retried, and the
  transmitter keeps its PTT fallback armed until the unkey is queued to the
  rig controller. Before the TX worker resumes pending work, it waits for the
  audio thread to confirm it discarded the revoked client's remaining audio,
  or, if no confirmation can come, until that audio would have finished
  playing.

- `max_concurrent_qsos` now also limits QSOs you open by hand (PAN-78). With
  the default of 1, calling a second station while a QSO is waiting for a
  reply used to open it anyway and transmit it alongside the first. Now the
  call, caller reply, Hound engage or CQ is refused with a status line such as
  `Not calling K2BBB — 1/1 QSOs active (max_concurrent_qsos); finish or abort
  one first`, a Warn Diagnostics entry, and an `error` event for remote
  clients. Re-calling a station you are already working (including Shift+H
  again on a Fox you are already calling), sending 73, and RR73 to a station
  you just completed are still allowed. Calls queued for the
  other window now start only as slots free up, oldest first, instead of all
  at once. To work several QSOs at the same time, raise `max_concurrent_qsos`.

- Shift+S station health (PAN-89): the TX-audio row was inverted — routing TX
  to the system default showed green. It is now red `SYSTEM DEFAULT — check
  device`. Errors and startup config warnings are no longer erased by the next
  decode; they stay on the readiness strip until acknowledged. When the
  readiness list outgrows the panel (80×24), Shift+S scrolls (↑/↓, PgUp/PgDn,
  Home/End).

- A crash in the transmit worker no longer keeps the station off the air for
  the rest of the session: the supervisor restarts it after a short backoff,
  within the same 5-restarts-per-10-minutes budget as the other restartable
  components. Past that budget TX stays disabled until pancetta is
  restarted, as before (PAN-119).

- Turning Fox mode off (Shift+X) no longer cuts the Hound contacts already in
  progress down to one transmitted stream; they keep transmitting until they
  finish, while new QSOs wait for the normal `max_concurrent_qsos` limit
  (PAN-76).

- Narrow terminals keep the station state that matters (PAN-88). At 80×24
  and 100×30 the title bar now always shows the UTC clock, callsign and TX
  policy, and drops lower-priority chips in a documented order instead of
  pushing the clock off the right edge. DX Hunter and Callers hide
  lower-priority columns instead of cutting headings to single letters
  (`G S R R L P`). The footer key hints fit at 80 columns, and `?` help
  scrolls (↑/↓, PgUp/PgDn, Home/End) and always names `Shift+Q`. Nothing
  changes at sizes where everything already fit.

- A QSO whose frame the TX worker drops before it reaches the air (concurrent-QSO cap, F8 abort, supersede, arm or mute refusal) no longer spends a call from its keep-calling budget, advances the stall detector toward a TX-offset switch, or shows the unsent frame as sent (PAN-75).

- Ctrl/Alt chords no longer trigger transmit keys at the main view (PAN-112).
  Ctrl+C previously started a CQ because crossterm reports it as `c` with a
  separate modifier. The same guard now covers PTT, autonomous mode, TX policy,
  re-send, the `u` offset nudge (which re-keys the current frame in Auto
  TX-frequency mode), Space-to-call, tune, Fox and Hound, plus Enter-to-reply
  on Callers where the terminal reports the modifier (legacy Unix terminals
  send Ctrl+Enter as a plain Enter). Bare and Shift bindings still work.

- Slot timing stays on UTC across clock steps and sleep/wake (PAN-114). After
  a backward clock step (e.g. NTP correcting a fast RTC), the autonomous
  scheduler and the decoder re-anchor to the UTC slot grid within one slot
  instead of stalling for the size of the step (a 10-minute step meant 10
  minutes with no decisions and no decodes). A frame waiting for PTT across a
  clock jump is dropped with a `tx.policy` "dropping stale TX after a … clock
  jump" entry instead of being keyed seconds late, holding PTT for the length
  of the step, or being skipped as an "internal scheduling error"; PTT is
  never held more than `ptt_lead_ms` + 1 s before the slot boundary. After
  sleep/wake, decodes and audio from before the sleep are discarded rather
  than answered or spotted.

- Autonomous and manual TX no longer key the rig while the rig's CAT link is
  lost or the audio output device has stopped delivering samples (PAN-115).
  The TX gate reports `rig is disconnected` (after 5 s of failed rig polls) or
  `audio output device is dead` (on an output stream error or 2 s without an
  output callback), and TX resumes on its own once the link or device
  recovers. The rig poll loop now redials rigctld itself (2 s backing off to
  30 s), so the RIG badge also recovers without a transmission. New `rig.cat`
  and `audio.health` diagnostics mark each loss and recovery.

- The station now refuses to transmit outside the configured amateur band
  plan instead of only displaying it (PAN-118). Every path that asserts PTT —
  single `TransmitRequest`, multi-TX bundles (per item), `TuneRequest` (F4),
  and manual PTT (Shift+T), any origin — is refused before PTT whenever the
  absolute TX RF it would key on (effective split-aware dial + the request's
  audio offset) falls outside the plan (region table or `custom_bands`
  override), with a `TX blocked (TX frequency … Hz is outside the configured
  amateur band plan)` diagnostic and the same failed-completion reporting
  every other hard-mute refusal uses. A multi-TX bundle drops only its
  out-of-privilege items; in-privilege siblings still key (a whole bundle is
  refused only once the summed waveform makes per-item extraction impossible,
  mirroring the existing stale-item semantics). The check is skipped while the
  dial is not yet known (the 0 sentinel — mock-rig and `--no-audio --test-tx`
  dev modes), and `[rig.frequency.band_plan] edge_warnings = false` disables
  both the hard refusal and the TUI edge warning (the operator's escape
  hatch), documented for the first time in `docs/CONFIG.md`. Band-plan edits
  apply on restart, as all config does.

- Every documented minimal config block now parses on its own (PAN-90): the
  README's `[autonomous] enabled = true`, both GUIDE.md GridTracker
  `[network.wsjtx_udp]` recipes, and CONFIG.md's minimum viable config used
  to fail with `missing field …`. Every config table now accepts a partial
  table; omitted keys keep their documented defaults.
- A broken config file no longer silently runs the station on all-default
  settings (callsign N0CALL): `pancetta config --validate` exits non-zero on a
  file that fails to load, prints which file(s) it read, and never opens the
  first-run wizard.
- Load warnings for an explicit `--config` file now reach the console and the
  TUI diagnostics list.
- The TUI rig picker no longer writes a config file that fails to load on the
  next start (`missing field 'data_bits'`).
- Shift+Q emergency stop now works while a dialog or overlay is open
  (PAN-113). Every modal's key handler swallowed keys it didn't use, so the
  stop did nothing while quit-confirm, the out-of-band warning, help,
  Diagnostics, Station Health, Recent QSOs, the audio or rig picker, the
  frequency or TX-offset entry, or the composer was up. The stop is now
  checked before any modal and leaves the open dialog as it was. In the
  composer and the rig picker's text fields, Shift+Q (or Caps Lock + q) now
  stops the station instead of typing a capital Q; lowercase `q` still types
  Q in the composer.

### Changed

- The rigctld client no longer reports SWR 1.0:1 for an unreadable meter,
  and reads SWR once per poll instead of retrying three times.

- The live station's FT8 decodes now down-weight the soft bits of any
  symbol whose total tone power jumps above 6 times the candidate's median,
  as a lightning-static crash does (hb-256's impulse-robust LLR knee,
  `impulse_robust_llr = 6.0`), at every decode-effort preset. On a synthetic plant with frequent noise
  bursts this moved the decode threshold +0.465 dB (95% CI +0.308 to
  +0.653) at no cost on plain Gaussian noise, and it decoded one more signal
  on the 60 vendored off-air recordings. On the production gate it changed
  nothing measurable: 285 of 550 synthetic weak signals recovered either
  way, 5 → 5 false decodes on 1000 noise files, elapsed −4.5%
  (synthetic) and +14.0% (noise). FT4 and FT2 decode as before, and so
  does `--wav` file playback, which builds its decoder from the library
  default. Synthetic, vendored off-air and single-host evidence only
  (PAN-162, PAN-241).

- The Eco decode-effort preset, and Auto on hosts the hardware probe rates
  Slow, now retries an FT8 candidate whose first decode attempt fails at a
  refined timing and frequency estimate (Task W3.3's fine sync) while the
  published budget is Eco's 1 ms. On a regenerated synthetic weak-signal
  corpus, scored on the merged ft8_lib + native output, this recovered
  25 more of 550 signals (296 → 321, 95% CI +16 to +35), with no new false decodes there or on 1000 noise files.
  Standard, Deep, Max, Auto on Moderate or Fast hosts, FT4, and any window
  whose published budget is not 1 ms decode as before. So an explicit
  `budget_ms` other than 1 turns the retry off for Eco and Auto on Slow
  hosts until a live `e` effort cycle publishes the preset's own budget,
  and an explicit `budget_ms = 1` leaves it on. Synthetic and single-host
  evidence only (PAN-158).

- Before the first waterfall lands, adaptive TX-offset relocation (stall
  switches, occupied-target reverts, `u` nudges) now searches the same 25 Hz
  candidate grid as the spectral path, with the same window, `avoid` and batch
  exclusions, instead of its own 75 Hz grid. A narrow `[hound]` region that held
  no 75 Hz point (1130–1155 Hz, say) is no longer refused before the waterfall
  and honored after it. Picks made with a waterfall are unchanged, and so is
  the first CQ pick after a start (200 Hz) (PAN-80).

- Published decode-sensitivity figures (FEATURES.md, README.md,
  `pancetta-ft8` docs) now come from the shipped pipeline — ft8_lib plus the
  native decoder, merged, under the receipt-anchored per-window budget —
  measured by `eval --merge-ft8lib` and committed as
  `research/scorecards/pan110-*.json`. The unmeasured ">95% at -20 dB" claim
  is gone, native-only curves are labelled as such, and `Max` is described
  as the receipt-anchored per-slot ceiling rather than unlimited (PAN-110).

- `[network.reliability.retry]` now controls per-QSO upload retries
  (PAN-57) and is validated: `max_attempts` must be at least 1,
  `backoff_multiplier` finite and at least 1.0, `jitter_factor` finite and
  between 0.0 and 1.0, and `base_delay_ms` not above `max_delay_ms`. The
  defaults are unchanged.

- DX Hunter scores follow the latest decode and cqdx spot, so a station drops
  after you work it or a QSO with it fails.

- `pancetta --help` no longer claims general config hot-reload or unmeasured
  decoder, latency and memory figures; it says which settings apply live and
  points to the new Capability status table in README.md (PAN-124). That
  table rates each capability experimental, implemented, integration-tested
  or radio-qualified, with the environment it was proven in. CONTRIBUTING.md
  and SECURITY.md now describe the real build commands, review process,
  stored credentials and `unsafe` sites.

- TUI status surfaces (PAN-89): the `AUDIO DEAD` / `DECODER STUB` / `CLOCK`
  alarm chips move from the title bar to the readiness strip, where several can
  show at once (the title bar's alarm slot showed one and was cut off at 80
  columns). Clock skew is now a yellow, acknowledgeable warning. Decodes no
  longer echo on the status line, and the supervisor's degraded summary moves
  from a 5 s overwriting status-line update to the strip.

- A config file that exists but fails to load now stops startup with an error
  naming the file, instead of being skipped with a warning. Run
  `pancetta config --validate` to find the broken line.
- Unknown config keys are now warned about at any depth (e.g. `enable` in
  `[network.wsjtx_udp]`), not only unknown top-level sections.
- The config search path is deduplicated (`~/.config/pancetta` was read twice
  on Linux) and documented in docs/CONFIG.md.
- `pancetta setup` and the first-run wizard now write only the keys you
  changed, merged into your existing file with its comments kept, instead of
  replacing it with the full ~960-line schema. A file that does not load, or
  that the startup recovery prompt rewrites from defaults, is kept as
  `pancetta.toml.bak` (or the next free `pancetta.toml.bak.N`) before a fresh
  one is written. The TUI device
  and rig pickers also keep comments and section order.
- `pancetta config --generate` writes the same header-annotated schema as
  `pancetta-config/defaults.toml`, without a random `[metadata]` block.
- WAV recording of decode windows is now off by default (PAN-125). Pancetta
  used to write every 15-second window to `~/.pancetta/recordings` (about
  1.7 GB a day, up to 10 GB) on every install, ignoring `[audio.recording]`.
  It now records only with `[audio.recording] auto_record = true`, into
  `audio.recording.directory` (a leading `~` is expanded), and `--replay`
  and `--no-audio` runs never record (closes #265). The once-per-start
  `raw_48khz_diagnostic.wav` follows the same switch. The startup log says
  whether recording is on and where. To keep recording into the old
  location, set `auto_record = true` and
  `directory = "~/.pancetta/recordings"` before upgrading. Existing
  recordings are left in place.

### Removed

- `pancetta-config/examples/config.toml`: unreferenced, did not parse, and
  duplicated the generated, drift-tested `pancetta-config/defaults.toml`.

### Security

- Local gateway: clients must now authenticate with the configured `[network.remote_gateway].auth_token` (sent as `hello.gatewayToken`) before receiving any station data; browser origins must be listed in `allowed_origins`, and a non-loopback `bind_addr` requires `allow_network_exposure = true`. Enabling the gateway now requires `auth_token` (PAN-99).
- Station agent: a remote client must now prove its device identity inside the encrypted handshake, and it receives station data only after a valid `hello`; clients must be updated to connect (PAN-95).
- Station agent: remote clients' authority is now re-checked on every use, and an authorization refresh applies to already-connected clients immediately (PAN-96).
- Station agent: `takeControl` now requires a currently-valid `qsy` or `tx` capability. A status-only viewer's request is refused and the current controller keeps control and stays armed (PAN-253).
- Station agent: `txArm`, `setFrequency`, `setSplit` and TX requests (`callStation`, `answerCaller`, `startCq`) now require a currently-valid `qsy` or `tx` hello capability before they can take control. A client without one is refused, and the controller and other clients' QSOs are left alone (PAN-283).
- Remote-TX consent is now tracked per channel: `[network.station_agent].remote_tx_enabled` alone governs arming, TX requests and transmission over the station agent, and `[network.wsjtx_udp].allow_tx_initiation` governs only WSJT-X UDP Reply-initiated TX. With `remote_tx_enabled = false` nothing can arm, so Reply-initiated QSOs no longer transmit; set `remote_tx_enabled = true` to allow remote TX (PAN-98).
- Network errors from the QRZ XML lookup and LoTW clients no longer carry account credentials or session keys into log lines or error messages (PAN-100).
- Responses from cqdx.io, QRZ, the online logbooks, the DX cluster and the station-agent relay are now read within fixed size limits (PAN-101).
- Station agent: a relay connection that stops responding or stops accepting data is now closed within seconds, remote TX is disarmed, and the agent reconnects (PAN-102).
- Release workflow: every GitHub Action is pinned to a full commit SHA, and only the job that creates the draft release can write to the repository (PAN-106).
- Station agent: when a remote client takes over one QSO of a multi-QSO transmission while it waits for its slot, the transmission is now checked against that client's arm before it keys, and a frame bound to a different remote client than the rest of the transmission is held for the next slot (PAN-136).
- Semgrep workflow: a run without `SEMGREP_APP_TOKEN` (fork PRs, Dependabot) no longer reports the same success as a completed scan — the platform check now shows as skipped and a separate secret-free scan of a vendored, pinned ruleset runs instead (PAN-107).

## [0.9.6] - 2026-09-02

### Added

- Operator-visible QSO security diagnostics: sender-mismatch/impostor rejections
  and self-call refusals now appear as retained yellow `qso.security` Warn rows
  in the Shift+D Diagnostics overlay, while preserving existing rejection,
  logging, and status-line behavior.
- Release workflow: the `v*`-tag-triggered binary build now also ships a
  Linux aarch64 (Raspberry Pi 4/5 and other 64-bit ARM boards) target,
  gated on an actual fixture decode (not just linkage) in addition to the
  existing non-stub-decoder check — v0.9.6 is the first tagged release to
  include it. (The macOS/Linux-x86_64/Windows release workflow itself,
  and `pancetta info`'s decoder-engine line, shipped in v0.9.5.)
- Station agent: concurrent multi-client relay sessions (up to 8, the relay's
  own client cap), each with an independent Noise session over the one relay
  websocket. One-controller-at-a-time semantics — `takeControl` free-grabs
  control (disarming a displaced controller's live arm), `releaseControl`
  gives it up, and a single legacy client that never sends either still arms
  exactly as before (implicit grab). `Disarm` and `Heartbeat` remain accepted
  from any connected peer regardless of controller state (fail-safe TX-OFF).
  Connected clients also now get a live read stream (decodes/QSO
  progress/status) over the relay, sharing the same translation pump the
  localhost remote gateway uses.
- DX watchlist: a short-lived (~2.5 min TTL) per-callsign memory of
  recently heard high-tier CQs (per-band-DXCC-new or ATNO), intended to
  give a station missed while busy, at TX capacity, or having lost that
  cycle's single-pounce-slot competition a fair shot the next time it's
  actively CQing. The `◇` marker it puts on DX Hunter rows isn't cleared
  when a station is pounced on or worked, so it can persist through and
  after a completed QSO until the TTL lapses. Never transmits on its own;
  a watchlisted station is only ever worked the ordinary way, by being
  freshly re-decoded as a CQ.
- Recent-QSOs panel (`Shift+R`): a scrollable, color-coded outcome log
  ("KJ5NJF — Failed: Timeout ...") for the last 50 completed/failed QSOs,
  mirroring the existing Diagnostics panel's conventions. A new
  `[database].persist_qso_timeline` config flag (default off) additionally
  persists full per-QSO state-history timelines to the database — data
  capture only, no in-app viewer yet.
- IARU-region-aware band-plan TX warning: the soft, once-per-session
  out-of-band TX warning now checks against the operator's actual IARU
  region (Region 1/2/3) instead of a US-shaped global table for the 5
  bands with real documented divergence (40m/60m/80m/2m/70cm) — e.g.
  Region 1's 40m stops at 7.2 MHz where the old table extended to
  7.3 MHz. Configurable via the pre-existing but previously-unwired
  `[rig.frequency.band_plan]` region/custom_bands/edge_warnings settings.
  Still never a hard TX block.
- Autonomous Auto-mode TX-frequency switching: after `cq_no_response_switch_after`
  (default 5) consecutive self-CQs with zero decoded responses, the
  autonomous operator switches to a different TX frequency instead of
  retransmitting into a possibly-dead spot indefinitely, choosing a new
  frequency that explicitly avoids the abandoned one via
  `SmartFrequencyAllocator`. If occupancy data isn't fresh enough to pick
  a good alternative, it skips a TX window and listens instead of
  guessing blind. `TxFreqMode::Hold` is unaffected.
- DX Hunter 5-tier priority scoring: replaces the flat weighted-sum
  formula with a strict lexicographic ranking (ATNO > per-band-DXCC-new >
  special-station > per-band-grid-new > everything else), so a needed
  entity always outranks ordinary rarity variation instead of the two
  blending into one continuous score. Special-station detection covers
  US 1x1, UK GB-prefix, and a curated international list. The two
  previously-divergent DX Hunter scorers (live decodes vs. network spots)
  are now unified onto one formula.
- `pancetta pair <CODE>`: a CLI to enroll the station agent against a
  live cqdx pairing endpoint (enroll → sign challenge → complete),
  persisting `paired.json` so `station_agent` picks it up on next start.
  `--force` to overwrite an existing pairing; `--pairing-api-url`/`--name`/
  `--platform` overrides.
- QSO Status panel and the title bar now show DXCC entity — the partner's
  entity next to the Call line in QSO Status, and the station's own
  entity next to the grid square in the title bar (resolved once at
  startup). Omitted entirely, not shown as a placeholder, when
  unresolvable.
- Band Activity now logs the station's own TX attempts (not just received
  decodes) — every frame the TX pipeline sends to PTT, including bare CQ
  calls — interleaved chronologically with the RX side of the exchange,
  marked with a `» TX` Call-column marker and `TX` in the SNR column. The
  row is logged when the frame is queued for transmission, not gated on
  the PTT bus send actually succeeding, so a failed PTT dispatch (e.g.
  Hamlib unreachable) can still show as a `» TX` row despite the radio
  never keying.

### Changed

- `k` (abort the selected QSO) now fires from any TUI panel — DX Hunter,
  Band Activity, Callers, wherever focus currently is — instead of only
  when the QSO Status panel is focused (PAN-21). The abort target is
  whatever is pinned/highlighted in the QSO Status panel (independent of
  which panel has focus), and that highlight is already visible regardless
  of focus, so the operator can always see what `k` would hit before
  pressing it. `r` (re-send) is unchanged and still gated to the QSO
  Status panel. To make `k` safe to use globally, the `j`/`k` vim-scroll
  aliases were removed from the Diagnostics (Shift+D) and Recent-QSOs
  (Shift+R) overlays — Up/Down arrows are now the only way to scroll
  them — since those were the only two places `j`/`k` collided with
  anything. `k` still aborts the selected QSO even while one of those
  overlays is open (plus the Shift+S station-health panel, a third
  read-only overlay with the same shape), since they're read-only
  informational views rather than modals the operator is editing — their
  titles now say so instead of advertising the removed `jk` scroll keys.
  The always-visible active-QSO banner (`ui::active_qsos`, shown in every
  view and while zoomed, including Monitor view and zoom on a panel other
  than QSO Status) now marks the pinned/selected QSO with `▶` whenever
  more than one QSO is active, so the abort target stays visible in the
  views that don't render the QSO Status table at all — and that QSO is
  now guaranteed a slot in the banner's visible slice even on a narrow
  terminal or a large pileup, rather than only being marked if it
  happened to fit before the row's width budget ran out. `k` also now
  requires a bare, unmodified keypress: Ctrl+K/Alt+K (e.g. an operator's
  readline "kill line" muscle memory) report the same `KeyCode::Char('k')`
  as a bare press in crossterm, and no longer abort the QSO.

### Fixed

- `--replay` now actually decodes. The replay feeder emitted bare mono samples
  while the DSP stage de-interleaves every incoming buffer against `[audio]
  input_channels` (default 2) — so it discarded every second real sample and
  treated the survivors as covering the same wall-clock span, halving the
  effective sample rate and making an FT8 decode impossible regardless of
  timing, decode effort, or content. The feeder now interleaves each sample
  across `input_channels`, mimicking a real capture stream. A `--replay` run
  over `assets/demo-wav` goes from 0 decodes to 26, and the README demo GIF
  and screenshots were re-rendered accordingly (the DX Hunter priority table
  is populated for the first time).
- `--replay` combined with `--no-audio`, `--test-tx`, or `--wav` is now
  rejected at CLI parse time. `--no-audio` hung forever (the `no_audio`
  short-circuit in `start_audio_pipeline` precedes the replay branch, so no
  feeder was spawned and nothing ever triggered the shutdown signal);
  `--test-tx` truncated any corpus longer than 35s before its final decodes;
  and `--wav` silently won an undocumented precedence race in
  `ApplicationCoordinator::run`, running single-file decode-and-exit playback
  while ignoring the requested replay pipeline.
- `--replay` fails fast instead of reporting a success that decoded nothing.
  A configured `[audio] sample_rate` that the DSP stage cannot decimate to
  12 kHz (44100 and 22050 are valid config values) made the DSP worker exit
  on startup while the feeder paced the whole corpus into a dead channel and
  exited 0; and a corpus of well-formed but zero-frame `.wav` files passed
  the existing empty-directory check and fed nothing. Both now bail before
  the feed loop starts, naming the cause.
- A truncated or corrupt `.wav` is now a hard, path-naming error in both
  `--wav` and `--replay` instead of a silently shortened success. WAV samples
  that `hound` failed to read were filtered out and the read continued, so a
  corrupt file decoded as if it were merely shorter — and under `--replay` the
  next corpus file was concatenated straight onto the gap, collapsing archive
  time and shifting the alignment of every FT8 frame after the corruption while
  the run still exited 0.
- `--replay` seeds its 14.074 MHz default dial frequency in builds without
  the optional `pancetta-hamlib` feature too. The seed was inside the
  feature's `cfg` block, so exactly the build that starts no rig at all was
  the one left reporting 0 Hz (BAND 0MHZ in remote snapshots, near-zero RF
  frequency in QSO metadata).
- `--replay` no longer publishes to the outside world (read-only traffic —
  cqdx.io's rarity/needed-entity lookups, DX cluster login — still happens,
  so the demo keeps real scoring data). A demo run against an
  already-configured station could otherwise key the real transmitter in
  response to replayed (historical) traffic, and publish those replayed
  decodes — re-stamped with the current clock — as if they were live. Every
  outbound *write* now consults one shared predicate
  (`ApplicationCoordinator::replay_mode`): Hamlib is not started at all (no
  PTT capability); PSKReporter is forced onto its uploads-disabled (noop
  drain) path; cqdx.io spot reporting is suppressed; the WSJT-X UDP companion
  protocol takes its drain-only path, so GridTracker/JTAlert never see a
  replayed decode as a live reception; and the per-QSO logbook upload
  subscriber (ClubLog/QRZ/LoTW/eQSL/cqdx.io) is not spawned, so a QSO
  "completed" off replayed traffic can't be automatically uploaded as a real
  contact. The same predicate now also suppresses the **local** write: under
  `--replay` neither the `~/.pancetta/qsos.adi` ADIF appender nor the
  `~/.pancetta/qso.db` SQLite QSO logger is started at all, so a replayed
  contact leaves no record in the operator's own log either (the startup
  duplicate-history seed still *reads* those files, as it must to make the
  demo behave like a real station). Tagging such a record instead of
  dropping it isn't possible — ADIF has no standard "not a real contact"
  field, only `APP_<PROGRAMID>_*` application-defined fields that are
  private by convention to the originating program and that no other logger,
  TQSL, or upload tool would recognise or honour. The two
  remote-operation consumers of the shared display feed are gated at the same
  predicate: the read-only remote-view gateway never gets a feed and never
  binds its WebSocket listener, and the station agent takes its inert
  drain-only path before loading keys or dialing the relay — so replayed
  decodes/spectrum/QSO state are never broadcast to relay peers, and no remote
  peer can send control frames (QSY/QSO actions) into a demo process. Shutdown
  is covered too: its direct `rigctld` PTT-off — a deliberately independent TCP
  connection that exists so a broken in-process rig state can't leave a real
  transmitter keyed — is skipped under `--replay`, which never started rig
  control, so it can no longer unkey a session belonging to some *other* owner
  of that endpoint. Live behavior is unchanged.
- Compound-callsign QSOs (e.g. `YS/WE9G`, `8G81PA`, `3E40CDW`) now actually
  complete instead of queuing and silently re-arming every slot for the full
  5-minute watchdog window (PAN-17). The FT8 encoder gained an i3=4
  nonstandard-callsign path (58-bit exact pack + 12-bit hash, mirroring the
  decoder's existing i3=4 support) alongside the standard/free-text paths; a
  grid square can't fit alongside a compound callsign (only 2 report bits —
  blank/RRR/RR73/73), so it's dropped rather than failing the whole message,
  while a numeric report/ack — which would otherwise silently become a
  DIFFERENT, misleading message — now fails loudly instead. A
  compound-callsign operator can call CQ with their own grid too. The
  decode side now recognizes and routes a reply FROM a compound-callsign
  station (previously TX-only: the message would key the radio but a reply
  could never be decoded back into the QSO engine) — the decoder seeds its
  i3=4 hash table both from our own callsign and from every standard-format
  callsign it decodes (not just our own), so a compound-call DX's reply, or
  a standard-callsign caller replying to a compound-callsign operator's own
  CQ, resolves instead of rendering as the unrecoverable `<...>` placeholder;
  a resolved hash render (`<CALL>`) is normalized to the plain callsign
  before it flows into QSO state, so it can't self-sabotage the very
  watchdog that checks callsign representability. A QSO that reaches a
  report-bearing stage (a genuine numeric SignalReport/ReportAck, never
  just RRR/RR73/73) against a still-compound partner now also retires
  immediately instead of re-arming a doomed encode — the same PAN-17
  symptom relocated to the report stage. Separately, a QSO whose DX or
  configured OWN callsign can never be represented in any FT8 format
  (invalid characters or >11 chars — e.g. the decoder's own `<...>`
  hash-miss placeholder leaking into the partner field) is retired
  immediately with a distinct "cannot transmit this message" reason instead
  of being indistinguishable from a plain DX-never-answered timeout. This
  also covers a compound-callsign station's caller whose plaintext
  callsign we've never otherwise heard: their hash genuinely cannot
  resolve (an inherent i3=4 protocol limitation, matching WSJT-X — not a
  pancetta gap; see `docs/DECISIONS/qso-engine.md`'s "Round 4" note), and
  now retires cleanly on the next watchdog pass instead of hanging.

- A station calling our CQ while it already has a separate, established active QSO with us (e.g. we just called their CQ and are awaiting their report) no longer opens a second, parallel QSO object for that same station. Message routing previously let a `CallingCq` QSO's "any station" relevance arms accept a frame that also belonged to the other QSO, producing two independently-cadenced active QSOs for one real station — each keying its own TX, which could put two frames on the air for the same station in one TX window (PAN-14). Two follow-on gaps in the same routing path, found in code review, are closed alongside it: (1) two still-unpartnered `CallingCq` QSOs (from repeated `c` presses, or Fox mode engaging while a CQ is already live) could both claim the same reply — now only the earliest-created CQ advances; (2) a station whose QSO with us just completed could be immediately re-claimed by an unrelated `CallingCq` QSO on a stray/duplicate frame — now reserved for `COMPLETED_QSO_REWORK_GRACE` (45 s), mirroring the existing active-or-recently-completed pattern used elsewhere.
- FT8's unresolved-hashed-callsign placeholder `"<...>"` (an i3=4 nonstandard-callsign
  frame whose 12-bit hash has no local hash-table entry) no longer appears as a
  DX-Hunter/Callers entry, and `is_needed_dxcc` no longer scores that exact literal
  placeholder as a needed DXCC entity — it previously fell through to the scorer's
  largest weight and consistently outranked real, workable stations. The guard is
  scoped to the literal placeholder only, so a real callsign whose prefix is simply
  absent from the bundled offline BigCTY table (e.g. newer than the table, but
  confirmed needed by cqdx) still scores normally; the resolved hash form
  `<CALLSIGN>` is likewise unaffected and keeps listing/scoring normally. (PAN-16)
- Manual split-TX QSOs whose offset was held, collision-nudged, or passband-clamped now recover after two consistent DX replies at a new frequency without moving the station's chosen TX offset ([#245](https://github.com/HagaleTechnologies/pancetta/issues/245)). Genuine Hound/Fox behavior is unchanged.
- PAN-12 follow-up (PAN-15): `engage_hound` now clears any `pending_freq_drift`
  candidate that could accumulate in the window between QSO construction and
  the `metadata.hound` stamp, so it can no longer get permanently stuck for a
  Hound QSO's life; a confirmed split-TX `partner_freq` relatch that lands
  within `MIN_TX_SEPARATION_HZ` of our own TX offset now logs a warn instead
  of silently keying on top of the station we're trying to hear; the
  frequency-gate tolerance constants used by `is_message_relevant`,
  `classify_relevance`, and `maybe_confirm_frequency_drift_at` are now a
  single shared definition instead of three independently-hardcoded copies.

- Decode-pipeline crashes now recover automatically: the coordinator restarts DSP and FT8 decoder
  tasks under the existing bounded supervisor policy, keeps adjacent stages alive during backoff,
  and records stranded in-flight QSOs as `SupervisorRestart` failures.

- Station agent: the relay's `CAPACITY` terminal code (sent on a 9th-client
  connection attempt) is now handled like the other 11 relay.v1 terminal
  codes instead of being silently unrecognized.

- Bogus/unworkable decodes (the FT8 AP-hash placeholder `<...>`, a grid
  square mistaken for a callsign, and the operator's own callsign in
  compound/hash-render form) no longer surface at high priority in the DX
  Hunter list. `pancetta-core` gained shape-only `is_grid_shape`/
  `is_plausible_callsign` checks; a new bottom `PriorityTier::Suspect`
  clamps any decode failing that check to the floor regardless of
  `WorkedStationLookup` state; a `callsign_continuity.rs` leak that let a
  bare grid square earn false "observed" trust is closed; and the
  autonomous CQ-candidate loop now uses the same compound/hash-render-aware
  `callsigns_match` the rest of the file already had, instead of plain
  string equality, so a self-decode rendered as `<CALL>` or `CALL/P` no
  longer gets treated as workable third-party DX (PAN-54).

## [0.9.5] - 2026-06-24

### Added

- Per-band cqdx needs: the cqdx bridge now re-fetches the needed-DXCC set
  for the operating band whenever the dial moves to a new band, and
  tracks an ATNO ("all-time new one") subset. The priority scorer applies
  a configurable `atno_bonus` (default 0.15) on top of `needed_dxcc` for
  ATNO entities. All inert when cqdx is unconfigured.
- DX Hunter need markers: a callsign-prefix `!` (ATNO) / `+` (needed
  DXCC) marker, sourced from the same `CachedStationLookup` the scorer
  uses, rendered alongside the existing `★` notable marker.
- `LICENSE-APACHE` (project is now dual-licensed MIT OR Apache-2.0; the
  former `LICENSE` file is now `LICENSE-MIT`).
- `SECURITY.md` describing the vulnerability-reporting process and known
  trade-offs (plaintext credentials, rigctld network surface, `unsafe`
  blocks).
- TUI status bar now shows the actual outcome of Space-to-call (e.g.
  "Calling K1ABC — TX queued (1500 Hz)" or "Call K1ABC failed: duplicate
  QSO ..."), instead of the previous optimistic "Calling X..." text that
  hid silent rejections from the QSO state machine.
- Density-glyph fallback for the waterfall on 16-color terminals
  (commonly seen over SSH+tmux). Intensity is now encoded by the glyph
  (`░ ▒ ▓ █`) so the panel remains readable when the terminal collapses
  256-color escapes to plain black.

### Changed

- Bumped all crate versions to `0.9.5`.
- PSKReporter reports the real build version instead of a hard-coded
  `0.1.0`.
- Removed three unused `MessageBus` methods (`broadcast_message`,
  `remove_channel`, `ComponentMessage::new_high_priority`) ahead of the
  public release.
- Hardened credential redaction, SSRF host-parsing (cqdx base-URL via
  `reqwest::Url`), LoTW temp-file creation (`O_EXCL`, mode 0600), and log
  retention (cap 14 files).
- Crate metadata centralized in `[workspace.package]`. All eleven crates
  now inherit `version`, `edition`, `authors`, `license`, and
  `repository`. Repository URL standardized to
  `https://github.com/HagaleTechnologies/pancetta` (previous values were
  inconsistent and pointed at non-existent repos).
- `pancetta-config::network`: renamed `password_encrypted` and
  `key_password_encrypted` fields to `password` / `key_password` across
  QrzConfig, LotwConfig, LotwCertificateConfig, EqslConfig, ClublogConfig,
  ProxyAuth, and ClientCertConfig. The previous name implied encryption
  that was never implemented.
- `pancetta/examples/tx_test.rs` and `pancetta --test-tx` example default
  callsign changed from a real operator callsign to `N0CALL`.
- `CONTRIBUTING.md` moved from `docs/` to repository root for GitHub
  auto-detection.

### Fixed

- **Bus error on launch**: the audio device-selection modal underflowed
  its height arithmetic (`area.height - 2`) when the terminal reported a
  tiny or 0×0 size (common over a remote/Jump Desktop session at launch).
  In release this wrapped to a huge `usize` → out-of-bounds render →
  SIGBUS. Now uses saturating arithmetic, skips the overlay when the area
  is too small, and `overflow-checks` is enabled for the (non-hot-path)
  TUI crate so any future underflow is a catchable unwind rather than a
  hard crash.
- TUI Space-to-call previously passed the dial frequency (e.g.
  14,074,000 Hz) where the modulator expected an audio offset (200–2500
  Hz), causing the modulator to silently reject the request. The TUI now
  passes a clamped audio offset; the DX Hunter path defaults to 1500 Hz
  (FT8 calling convention) since spots only carry a dial frequency.

## Project History (pre-`0.1.0`)

The pre-public commit history is preserved on the `main` branch. Major
milestones, in chronological order:

- **Phase 1** — Loopback QSO: end-to-end CQ-to-73 exchange through the
  full encode → modulate → decode pipeline, with state-machine tests.
- **Phase 2** — Autonomous operator + priority engine: configurable
  weighted scoring, POTA/SOTA detection.
- **Phase 3** — Multi-stream TX: SmartFrequencyAllocator selects TX
  audio frequencies; up to N parallel QSOs in one 15-second slot.
- **Phase 4** — Hardware integration: hamlib CAT control via rigctld
  short-form commands; first real-rig TX validated on a Yaesu FTdx10
  with clean ALC and tail-end PSKReporter spots across NA + EU
  (2026-04-26).

The ongoing `End-to-End QSO` initiative (`docs/superpowers/specs/`) is
moving toward Phase 5: a full autonomous CQ → grid → report → RR73
exchange on real hardware.

[Unreleased]: https://github.com/HagaleTechnologies/pancetta/compare/v0.9.6...HEAD
[0.9.6]: https://github.com/HagaleTechnologies/pancetta/compare/v0.9.5...v0.9.6
[0.9.5]: https://github.com/HagaleTechnologies/pancetta/releases/tag/v0.9.5
