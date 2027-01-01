# Key invariants

The full statement of every rule listed one line each in [AGENTS.md § Key Invariants](../AGENTS.md#key-invariants): the exceptions, timings, budgets and named code paths the one-line form leaves out. Each rule keeps its number: a new rule takes the next unused number, and a retired rule's number is never reused. When this file and the code disagree, the code wins.

<a id="i1"></a>
### I1. macOS responsibility relaunch (PAN-264)

macOS responsibility relaunch (PAN-264): only commands that open the microphone relaunch, and only when the responsible process is neither an `.app` nor pancetta itself. The thin parent never initialises logging, config, audio or rig; it forwards SIGTERM/SIGHUP, ignores SIGINT/SIGQUIT, and exits with the child's status. A missing private symbol, lookup failure, missing usage description, failed spawn, or `PANCETTA_MACOS_RELAUNCH=0` falls back to in-process; no other OS ever relaunches. Implementation is unreleased and not yet verified on a Mac.

<a id="i2"></a>
### I2. Same TX parity for concurrent QSOs

Every concurrent active QSO transmits on the same parity; never TX in sequential windows.

<a id="i3"></a>
### I3. Single scorer

Single-scorer: the TX-placement display and autonomous decisions share one allocator path.

<a id="i4"></a>
### I4. Additive-only remote gateway

Remote gateway bus sends are additive-only; `pancetta-tui` behavior stays byte-identical.

<a id="i5"></a>
### I5. Armed-TX gate fails closed

The armed-TX gate fails CLOSED (poisoned lock ⇒ no remote TX) and ANDs under `TxPolicy`; no remote QSO frame is ever emitted as `TxOrigin::Local`.

<a id="i6"></a>
### I6. Remote peer identity

Remote peers are identified only by the keyId proven in their Noise msg1 (relay `src` is routing metadata), and nothing is sent to a peer until it holds a currently-valid `status`+ capability from a verified `hello`.

<a id="i7"></a>
### I7. Remote authority re-checked (PAN-96)

A remote peer's authority (admission, token expiry, revoked jti, scope) is re-checked on every action and every outbound frame; an authorization refresh that drops a peer evicts its live session, deny-lists its hello token, and disarms it if it held control (PAN-96).

<a id="i8"></a>
### I8. Local gateway hello, Origin and bind (PAN-99)

The local gateway sends nothing before a `hello` whose `gatewayToken` matches `[network.remote_gateway].auth_token`; it refuses browser Origins not in `allowed_origins` and binds a non-loopback address only with `allow_network_exposure = true` (PAN-99).

<a id="i9"></a>
### I9. Drop-stale-TX (PAN-117)

Drop-stale-TX: the worker re-checks QSO liveness and slot-timing headroom (`tx_late_max_ms` elapsed in the target slot) at the last instant before PTT; an over-cap frame is dropped, never keyed (PAN-117).

<a id="i10"></a>
### I10. Key-down never waits on the bus channel table (PAN-202)

Key-down never waits on the bus channel table: every PTT-on (single TX, bundle, tune, manual PTT) goes through `tx::send_ptt_command` → `MessageBus::send_rig_command_if`, which is synchronous and lock-free on the route `create_channel(Hamlib)` publishes, so nothing can suspend between the last pre-PTT gate and the enqueue (PAN-202).

<a id="i11"></a>
### I11. Dropped or unconfirmed PTT-on never reports as aired (PAN-278, PAN-643)

A TX-worker frame, bundle or tune whose PTT-on `send_ptt_command` returns `Dropped` while Hamlib's route is registered is never played or reported as aired. It unwinds like a pre-PTT refusal; a frame or bundle item reports through `report_unaired_frame`, and a tune is abandoned (PAN-278).

A TX-worker frame or bundle whose audio played while Hamlib's route is registered, but whose `TxDriveAttempt` the Hamlib command loop never confirmed (its `set_ptt(On)` did not return `Ok`), settles every frame as not sent through `report_unconfirmed_frame` or `report_unconfirmed_bundle` and raises one `tx.ptt` warning. Its PTT-off still goes through Step 9's `PttGuard::release` (PAN-643).

Under the audio route (`PttRoute::AudioOnly`, `rig.ptt.method = "vox"`, PAN-618), the Hamlib adapter handles `set_ptt(On)` as a logical TX reservation. The worker requires a live, confirmed reservation before it queues a frame, bundle, tune or calibration waveform. It waits up to 250 ms for that confirmation, and for a frame or bundle never past the late cap. Hamlib teardown, the exit of a ready Hamlib loop or its children, or the PTT watchdog's forced unkey invalidates that playback generation. The output callback discards samples from the invalidated generation before reading the next buffer.

<a id="i12"></a>
### I12. PttGuard release (PAN-273)

Every TX-worker unkey after a key-down (Step 9, multi-TX, tune completion and tune stop, an operator halt during playback, clock-step hold guard, supersede, a host-suspend abort) goes through `PttGuard::release` (the last three named sites since PAN-642/PAN-644); the guard stands down only on `PttRelease::Delivered` (or `NoRig`, no Hamlib channel), never after a best-effort `send_message`, and `disarm()` is only for frames whose PTT-on was never enqueued; the next `PttGuard::new` waits for an armed guard's outstanding `Drop` fallback PTT-off before keying (PAN-273).

Under the audio route (PAN-618) the guard still releases the internal reservation through `PttGuard::release`; there is no rig unkey to confirm. The stand-down is the audio itself: a halt bumps the station halt generation and the VOX output ring discards its samples at the next callback; the worker also aborts the play and flushes the output ring, and the callback services that flush before it reads another sample.

<a id="i13"></a>
### I13. Shutdown unkey drain (PAN-277)

Shutdown unkeys through the Hamlib loop (PAN-277): the shutdown flag starts an unkey-only drain. It discards key-downs and other commands without CAT I/O, and exits when empty after `hamlib_drain_stop`, with a 30 s ceiling otherwise. Shutdown queues PTT-off, stops the TX worker and settles its fallback before setting the drain stop. Hamlib gets a 10 s join budget; the independent direct rigctld unkey runs concurrently with a 6 s budget and 3000 ms command timeout.

The direct rigctld unkey is for hardware routes only: under the audio route (PAN-618), once the installed Hamlib generation keys on audio, shutdown sends no `T 0` and relies on the drain and the audio flush. Before any generation is installed, or while a previous hardware generation (or its retained serial line) is still in place, the direct unkey and that cleanup stay.

<a id="i14"></a>
### I14. PTT watchdog clears on acknowledged unkey (PAN-272)

The Hamlib command loop clears the PTT watchdog tracker only after the rig acknowledges a PTT-off. A failed unkey keeps the original key-down time, latches `ptt_off_unconfirmed`, and makes the watchdog retry every tick; a later key-down starts a fresh timer (PAN-272). The command loop's acknowledged PTT-off and the watchdog's acknowledged forced-off clear bit 1 of `gain_tx_gate`, and only that bit, unless an admitted key-down has not yet been taken by the command loop (`GainSafety::key_down_pending`) or one is still mid-enqueue (PAN-651). The watchdog also skips the clear when a key-down was enqueued while its PTT-off was in flight, or when it belongs to an older Hamlib generation (PAN-634, PAN-635). The checks run inside the clear's compare-and-swap; the bit is re-set at once only for an enqueue that runs start to finish inside the swap. The watchdog counts keyed time on both the monotonic and the suspend-aware clock (`ArmTime`) from the same key-down sample and forces PTT off when either passes 14 s; it never reads wall time, so a wall-clock step cannot trip it (PAN-686).

The watchdog and the `ptt_off_unconfirmed` latch guard hardware keying, including an old serial line retained across a switch to VOX. Under the audio route (PAN-618) the adapter acknowledges the reservation release locally, so no rig unkey acknowledgement is needed, and `get_ptt` reports the reservation, not RF.

<a id="i15"></a>
### I15. PTT method (PAN-357, PAN-476, PAN-540, PAN-542)

PTT method (PAN-357, PAN-476): `ptt_line::ptt_route` is the only mapping from `rig.ptt` to a keying path. While `rig.interface.enabled` is true, validation refuses every `rig.ptt.method` with no keying path, and `ptt_route` returns `Refused` for any setting that check rejects, even when validation was skipped. Under `serial_rts` on a separate port, the Hamlib component's rig is `ptt_line::LineKeyedRig`, which keys only the RTS line of `rig.ptt.device` (never CAT `T 1`), reports On from `get_ptt` while the line may be asserted, and forwards every other `RigControl` method. Under `cm108`, `serial_dtr`, and `serial_rts` whose device is or resolves to the CAT port, the rig is a plain `RigctldClient` and the managed rigctld is spawned with `-P CM108|DTR|RTS -p <device>` (the CAT port string when shared); the client allows a key-down only on a connection for which the coordinator's authority answered, after that socket opened, that the managed child checked at start for endpoint and PTT arguments is still running; every redial asks again (PAN-540), and every connection can send `T 0`. The coordinator's single `PttLine` is opened once, and shutdown lowers and latches it alongside the drain. A Hamlib start validates the CAT path before reconciling `PttLine`. While release of an old line is unconfirmed, it skips the managed spawn only when `ptt_line::rigctld_opens_device` matches that line's device to rigctld's `-r` or `-p` (same string or same canonical path), and the first health tick after that line is confirmed low, with PTT off, retries the start once through the reconnect path (PAN-542). Otherwise the spawn goes ahead, and `LineKeyedRig` refuses key-downs until the old line is confirmed low.

`rig.ptt.method = "vox"` resolves to `PttRoute::AudioOnly` whether or not rig control is enabled (PAN-618). The Hamlib component wraps its rig (rigctld or the mock rig) in an audio-keyed adapter that answers `set_ptt` locally and forwards every other `RigControl` method, and a VOX `RigctldClient` verifies PTT is off on connect instead of sending `T 0`. A retained old RTS line still refuses key-downs until it is confirmed low, then hands over to the adapter. `with_ptt_refusal` is never used for VOX, since it would mark aired frames unconfirmed under I11.

<a id="i16"></a>
### I16. Relocation epoch recheck (PAN-145)

The TX worker revalidates its snapshotted relocation epoch after acquiring `ptt_sync_gate` and refuses, never keys, a frame whose QSO `apply_tx_offset_switch` moved between that snapshot and the gate (PAN-145).

<a id="i17"></a>
### I17. TX requeue, never self-send (PAN-73)

The TX worker never sends into its own `Ft8Transmitter` bus channel: messages it took off the channel and has not handled go back on the front of its coordinator-owned `TxRequeue`, which it reads before the channel, so no concurrent producer can overtake them and a full channel cannot drop them (PAN-73).

<a id="i18"></a>
### I18. TX hard mute on lost CAT or audio, or rig control off (PAN-115, PAN-617)

The TX hard mute (`tx_hard_mute_reason`) also refuses while the rig CAT link is `PollingFailed` or the audio output has stopped calling back (PAN-115). Both clear on their own when the link/device recovers, and the Hamlib poll loop must keep redialling rigctld while disconnected. It also refuses whenever rig control is off with no developer opt-in (`PANCETTA_MOCK_RIG=1`, `--test-tx`): the `RigControlOff` cause ("rig control is off"), read from a `RigControlOffMute` flag that is fail-closed from construction and re-derived at every Hamlib start, so a decode-only station never plays transmit audio into a VOX-keyed interface (PAN-617). Test fixtures that need mock-rig TX set the test-only `test_mock_rig_tx` seam, never the production default.

An explicit `rig.ptt.method = "vox"` is the operator's opt-in to transmit with rig control off and is exempt from the `RigControlOff` cause (PAN-618), except under `--replay`. A CAT-off station with any other method still mutes. Every other cause, including CAT health while CAT is enabled, audio health, TX policy, the band plan and remote authority, still applies.

<a id="i19"></a>
### I19. Band-plan gate (PAN-118, PAN-206)

Band-plan gate (PAN-118): every PTT-on path — single TX, bundle item, tune, manual PTT, any origin — also refuses, before PTT, when the absolute TX RF (effective split-aware dial + audio offset) falls outside the configured band plan (`edge_warnings` is the master switch; skipped while the dial is the unknown-0 sentinel); bundles drop only the offending items wherever items are still separable, and hold the whole bundle once the waveform is summed. The split input is reconciled from rigs that support readback every poll interval (PAN-206), so front-panel or third-party-CAT split cannot bypass the gate after reconciliation.

The audio route keeps this gate (PAN-618): with CAT off the effective dial is the one the operator entered with Shift+F, published by the mock rig, and a VOX frame whose dial plus audio offset is out of band is refused before playback.

<a id="i20"></a>
### I20. SWR protection (PAN-251)

SWR protection (PAN-251): with `swr_protection` on, the Hamlib poll loop reads SWR every tick while keyed (`ptt_active` or `ptt_on_since`, so manual PTT counts). Keyed time with valid readings (finite, at least 1.0) above `max_swr` accumulates across transmissions; when it reaches `swr_trip_delay_ms` (default 5000 ms; `0` trips on the first high reading) the shared `tx_halt` stop runs (abort, PTT-off, autonomous off, `TxPolicy::Disabled`, `CancelAllQsos`) and reports why. A reading at or below `max_swr` resets the accumulator, as does more than two minutes without a high reading; unkeyed time never counts. A rig that cannot report SWR is warned about, never blocked, and `get_swr` never invents a reading.

<a id="i21"></a>
### I21. One TX-offset candidate source (PAN-80)

TX-offset candidates have one source, `frequency::admissible_candidates`: both `allocate_smart_frequency_in_range` paths (spectral and no-snapshot) filter it by one `TxOffsetConstraints` and share one exhaustion tail (`avoid_hz` returned unchanged), and the placement instrument ranks its unconstrained grid; a new constraint kind goes into `TxOffsetConstraints`, never into one path (PAN-80).

<a id="i22"></a>
### I22. FT8 stays byte-identical

`mode=FT8` paths must remain byte-identical when FT4/FT2 features are untouched.

<a id="i23"></a>
### I23. Stable decoder API (PAN-380)

Stable decoder API (PAN-380): the items listed in `pancetta-ft8/README.md` § Stable API and compatibility policy are pinned at compile time by `pancetta-ft8/tests/stable_api_guard.rs`. Changing one needs a minor crate-version bump while below 1.0, the README list, the guard and `CHANGELOG.md` in one PR, proposed in dispensa first.

<a id="i24"></a>
### I24. Registry packaging (PAN-384)

Registry packaging (PAN-384): `pancetta-core` and `pancetta-ft8` are the only publishable crates (`[workspace.package] publish` stays `false`), and they publish together. Each ships through an `include` whitelist. `scripts/ci/check-publish-package.sh` keeps `cargo publish --dry-run -p pancetta-core -p pancetta-ft8` green and each `.crate` under 10 MB, and a packaged `pancetta-ft8` without the ft8_lib sources fails its build instead of shipping the stub.

<a id="i25"></a>
### I25. External WSJT-X decodes (PAN-381)

External WSJT-X decodes (PAN-381) enter only through `ft8_to_tui_tx`: the decode listener never puts a decode on the message bus and never sends a datagram, so the QSO engine, Autonomous, alerts, PSKReporter, the remote gateway and the WSJT-X re-emit never see them; it binds loopback only and drops decodes until that WSJT-X has sent a Status with a dial. Space, directed replies and Shift+H (Hound engage) on an `EXT` decode or `EXT`/`EX+N` row are refused with a status line unless its WSJT-X dial is within 10 Hz (`pancetta_core::types::band::same_dial`) of pancetta's dial (the rig readback when known, else the operating frequency), its mode is pancetta's, and the readback is not a band change (`is_band_change`) from the operating frequency, which follows a readback on another band only when no band key, Shift+F or spot QSY dial pancetta commanded within `FREQ_COMMAND_SETTLE_MS` is a band away from that readback, and never clears the live lists when it does (PAN-475); an `EX+N` row with a network spot dial keeps the PAN-287 spot call on Space (PAN-435, PAN-443, PAN-429).

<a id="i26"></a>
### I26. Stale-band decodes dropped (PAN-69)

Every acting consumer of `MessageType::DecodedMessage` (QSO, autonomous, WSJT-X relay) drops a decode whose `captured_dial_hz` maps to a different band than the live dial (fail-open on unknown dials) — a decode captured before a band switch is never acted on after it (PAN-69).

<a id="i27"></a>
### I27. Config merge carries every field (PAN-371)

`merge_with` must carry every config field, and each field merges by replacement unless its type's rule table in `pancetta-config/src/lib/tests/merge_rules_tests.rs` lists another rule (PAN-371; `docs/DECISIONS/config-and-platform.md`).

<a id="i28"></a>
### I28. Unaired frame settlement (PAN-279)

A TX frame that will not air as itself settles through `coordinator::tx_outcome::settle_unaired_frame`: the QSO engine always gets `TxFrameNotSent` with the frame's attempt id, and Autonomous gets a failed `TransmitComplete` only when no same-QSO successor (re-key, requeue, carried bundle item, pivot) will report. A not-viable superseder is requeued, never dropped (PAN-279). A Step 6/8 wait that drops a pivot's producing request clears its tombstone; the pivoted frame then settles as itself, Autonomous told, and the worker rolls back the frame the pivot replaced at the start of its next pass (PAN-649).

<a id="i29"></a>
### I29. Freshest MessageToSend at key-time

Every transmitted frame (single or multi-TX bundle item) reflects the freshest `MessageToSend` the QSO engine emitted, and the bus accepted, for that qso_id at key-time, or at the moment of an operator-triggered mid-TX abort+re-key, whichever is later.

<a id="i30"></a>
### I30. Durable TX outcome reports (PAN-185)

TX outcome reports — `TransmitComplete` (→ Autonomous), `TxFrameScheduled`/`TxFrameNotSent`/`TxFrameSent` (→ Qso) — go through `MessageBus::send_message_durable`, and those components read through a `DurableInbox`; a full channel parks them, never drops them (PAN-185).

<a id="i31"></a>
### I31. One QSO per (callsign, band)

At most one QSO object exists per (callsign, band) among active-or-recently-completed QSOs; repeated manual actions resolve to it, never spawn a sibling.

<a id="i32"></a>
### I32. Close logs only when its 73 airs (PAN-280, PAN-391, PAN-392)

A completion that queues a closing frame emits `QsoCompleted` (ADIF, uploads, WSJT-X `QSOLogged`) only when that frame's `TxFrameSent` arrives; a `TxFrameNotSent` for its last pending attempt, or expiry, reverts it to its pre-73 state (exempt from timeouts for one `COMPLETED_QSO_REWORK_GRACE`) only while its latched TX parity is admitted against the side other active QSOs use; otherwise it retires as `Failed{CloseNotAired}` unlogged, as an open-at-close always does (PAN-280, PAN-392). A halt (`CancelAllQsos`) or `BandChanged` bars every pending close before its active-QSO walk; a supervisor QSO drop bars in-scope pending closes and fails in-scope active QSOs under one `qsos` write guard. A barred close whose 73 does not air retires as `Failed{CloseNotAired}` instead of reopening; an aired 73 still logs. This holds for the Hamlib and audio drops and, for remote-origin QSOs, the station-agent drop. After a QSO-engine crash the restarted engine's fresh manager never sees the old close's TX report, so that close neither logs nor reopens (PAN-391). For an ordinary CQ report exchange, expiry of the existing confirmation wait completes once only if an exact RR73 `TxFrameSent` was consumed in that uninterrupted wait by the deadline and no valid partner R-report followed the latest airing; otherwise it fails unlogged (PAN-632).

<a id="i33"></a>
### I33. ADIF file lock (PAN-214)

Every write to `qsos.adi` (live append, import, import undo) holds the `qsos.adi.lock` file lock (PAN-214); the live writer waits at most 60 s and then writes anyway rather than drop a QSO, and undo rewrites in place, never by rename.

<a id="i34"></a>
### I34. Readiness strip (PAN-89)

Readiness strip: blockers and warnings render from typed state every frame. No status-line write can erase them, decodes never write the status line, and the strip's TX verdict comes from `tx_mute_causes`, which is parity-tested against `tx_hard_mute_reason` (PAN-89).

<a id="i35"></a>
### I35. Supervisor restarts

The coordinator supervisor auto-restarts a crashed Autonomous/DxCluster/PskReporter/RemoteGateway/Qso/Dsp/Ft8Decoder/Hamlib/StationAgent/Ft8Transmitter task (5 restarts/10min, capped-exponential backoff). Restart teardown guarantees PTT release for Hamlib and definitive disarm for StationAgent; TX stays inhibited throughout a Hamlib restart window. Audio deliberately remains `DegradeOnly`. QSO-engine loss surfaces as `SupervisorRestart`; dependency loss as `ComponentCrash` with component-specific QSO scope.

<a id="i36"></a>
### I36. TUI keys (PAN-327)

TUI keys (PAN-327): every bound key in every dialog and the main view resolves through `keymap::resolve` into exactly one `Action`; a new key is a chord on its documented `KEYBINDINGS` row (or `MODAL_BINDINGS` for dialog-internal keys) plus an `Action` variant and a `match action` arm in `handle_key_event`, Main-scope chords for `Action::starts_tx()` refuse Ctrl/Alt, Shift+Q resolves in Global scope before any dialog chord or text-entry rule, and any change to what a key does must re-bless `pancetta-tui/tests/fixtures/key_effects.golden` (`PANCETTA_BLESS_KEY_EFFECTS=1`).

<a id="i37"></a>
### I37. TUI colours (PAN-387)

TUI colours (PAN-387): only `pancetta-tui/src/theme.rs` names a colour (`pancetta-tui/tests/theme_invariant.rs`); renderers read semantic tokens from `app.theme` or a `&Theme`. A new meaning gets a token with Dark, Light and HighContrast values; any change to what a theme paints must re-bless `pancetta-tui/tests/fixtures/theme_snapshots/` (`PANCETTA_BLESS_THEME_SNAPSHOTS=1`).

<a id="i38"></a>
### I38. Spot-call QSY (PAN-287)

Spot-call QSY (PAN-287): Space on a DX Hunter network spot changes the dial only through `coordinator::spot_call`, never while the rig is keyed (the `rig_is_keyed` recheck and the `SetFrequency` enqueue run under `ptt_sync_gate`, which every key-down passes before its PTT-on enqueue; the autonomous operator is never locked under that gate), never across a QSO the admission snapshot shows as answered, and never without a Hamlib route. A call parked for PTT-off is dropped after 30 s, on any operator frequency change or operating-mode switch, by a newer spot call, or when TX policy no longer allows initiation.

<a id="i39"></a>
### I39. Autonomous band hop (PAN-385, PAN-447, PAN-451)

Every autonomous band hop goes through `coordinator::band_hop::execute_band_hop`: never while the rig is keyed (the `rig_is_keyed` recheck and every send run under `ptt_sync_gate`, with the operator unlocked) and never across an exchange in progress; the exchange read and the retune run under `qso_transition_gate`, which the QSO task holds across each decode's stale-band check and transitions, so a partner reply is either seen by the hop or dropped as an old-band decode (PAN-451); a hop that waits is re-evaluated next slot (PAN-385). It also never happens while Fox mode is on (the scheduler gate and the executor both refuse); a `BandChanged` that still arrives in Fox mode ends Fox mode with `FoxModeStatus { on: false }` and a status line (PAN-447).

<a id="i40"></a>
### I40. Fox streams (PAN-386)

Fox streams (PAN-386): in FT8 Fox mode every Fox-role QSO (`metadata.fox`: the Fox CQ and each Hound answer) transmits on a 60 Hz slot in 300-900 Hz from `pancetta_qso::fox_slot_offset`, pinned for its life; a type 0.1 frame is formed only inside `encode_and_modulate_multi_tx_with_fox` from one RR73 and one report item of Fox-admitted QSOs, at the report item's slot, and each item keeps its own attempt id and outcome; a Fox-role R-report completes through the PAN-280 hold.

<a id="i41"></a>
### I41. Station-agent retune refused while keyed (PAN-252)

A station-agent `setFrequency`/`setSplit` is refused, with an `error` frame to that peer, while the rig is keyed or while any active QSO has no `remote_client_key_id`; the Hamlib loop also drops a `StationAgent`-sourced `SetFrequency` while keyed (PAN-252).

<a id="i42"></a>
### I42. Data directory and instance lock (PAN-376)

Data directory and instance lock (PAN-376): every default path resolves through `pancetta_core::data_dir`, set only by `main()` from `--data-dir`; a live station (no subcommand or `run`, not `--wav`/`--replay`) holds `<data-dir>/pancetta.lock` from before logging until exit and refuses to start when another process holds it, naming the pid in `pancetta.pid`; subcommands never take it, and `qsos.adi.lock` stays the per-write lock (PAN-214).

<a id="i43"></a>
### I43. Slot clock (PAN-358)

Slot clock (PAN-358): the autonomous slot tick, DSP decode-window cutter, QSO watchdog, queued-call TTL, clock-skew monitor and TX worker read time only through the coordinator's one `pancetta_core::SlotClock`, their only wall-clock step detector (wall against monotonic, 250 ms). A step of 1 s or more is a resync: the autonomous `SlotTimer` re-anchors to the first boundary after the step without firing a pre-step deadline and drops the decodes gathered before it, and the DSP cutter's `SlotTimer` re-anchors the same way and flushes its buffer (also on a lag of more than one slot with no step). The TX worker (PAN-483) drops a frame scheduled under an older resync epoch in the pre-PTT wait, at Step 4d before PTT-on, and before and after the Step 6 hold, where it releases PTT first. The TX DX-parity gate reads its time from the same clock, and for one freshness window after a resync it holds a frame to a resolved partner scheduled after the step, stating the step (PAN-489). `pancetta/tests/slot_clock_invariant.rs` keeps the deleted per-site detectors out, including the TX worker's PAN-114 checks and direct wall-clock reads in its slot-timing files (PAN-484). Decode parity and the A7 seed age come from the slot the DSP cut the window from; the always-answer caller key, keep-call TX slot, replay pre-roll and TUI QSO timing row follow the active period; raw capture and the gain sweep stay FT8-only by decision (PAN-477).

<a id="i44"></a>
### I44. QSO index rebuild (PAN-282)

The startup index rebuild builds `qso.db.new`, checkpoints the old index, keeps it as `qso.db.pre-rebuild[.N]` when it holds contacts ADIF lacks or cannot be read, then renames over. Staleness compares contacts, never mtimes. Legacy migration copies `qso.db` to `qso.db.pre-migration` first, refuses unreadable rows, and keeps the ADIF writer closed on refusal (PAN-282).

<a id="i45"></a>
### I45. TX-worker aborts (PAN-322)

TX-worker aborts (PAN-322): every Step 6/8 `SleepOutcome` goes through `on_sleep_outcome` and every Step 4 `PttWait` through `on_ptt_wait`; any change to what an abort unkeys, settles or reports must re-bless `pancetta/tests/fixtures/tx_abort_transcripts.golden` (`PANCETTA_BLESS_TX_ABORT=1`) from the base commit. The matrix covers shutdown, operator, disarm and supersede for each shape and phase, plus the PAN-644 host-suspend playback cells, whose transcripts match the corresponding operator cells (the shared handler body).

<a id="i46"></a>
### I46. Plain front end (PAN-571)

Plain front end (PAN-571): `--plain` replaces only the TUI runner at the `start_tui_pipeline` spawn site; it drives the station only through `TuiCommand` values on the TUI's command channel and the shared presence atomic, stamps presence only from typed input lines, never sends `RequestStatus`, halts (`StopTx` then `Quit`) on end of input, `quit` or an output failure, and writes only printable-ASCII lines to stdout (the `AlertBell` BEL stays in `TuiRunner`).

<a id="i47"></a>
### I47. Decode history (PAN-567)

Decode history (PAN-567): lines are recorded only from the native decode loop's `relay_native_decode` (after the decode reaches the TUI channel) and the two TX-log append sites in the TX worker, through the non-blocking `DecodeHistory::record`, which only calls `try_send` on a bounded queue and counts what does not fit. Nothing on the decode or TX path waits on the history writer or its disk. External WSJT-X UDP decodes never reach it. `--replay` and `[decode_history] enabled = false` start no writer, write no line and delete no file. `producer_guard_tests.rs` and the WSJT-X ingest source guard (`ingest_source_names_no_bus_or_tx_path`) enforce the producer list.

<a id="i48"></a>
### I48. Never-call list (PAN-565)

Never-call (PAN-565): every named-partner open (`respond_to_cq_with_outcome` for autonomous, manual and Hound calls, `respond_to_caller_with_outcome`), the `CallingCq` latch, the coordinator's automatic answer, `StartQso`/`RespondToCaller` admission, queued-call promotion, the keep-calling rearm pass and the TX worker's final pre-PTT checks, each resolved before the trim and read synchronously: Step 4d for a single frame (`never_call_gate_denial`), and for each bundle member (`never_call_member_mask`, PAN-589) Step 4b, which drops only the listed members and re-encodes the rest, and Step 4d, which aborts the whole bundle, refuse a station that `pancetta_core::never_call` matches. Only a QSO whose partner has answered (`QsoProgress::partner_has_answered`, a `MessageReceived` transition) finishes. The check reads one coordinator-owned `SharedNeverCallList`; a poisoned lock fails closed and refuses every call. The list only removes transmissions and never relaxes another gate; an empty list leaves every path unchanged.

<a id="i49"></a>
### I49. PSKReporter heard-by (PAN-569)

The heard-by query runs only with `[network.psk_reporter.heard_by] enabled`, never under `--replay` or for `N0CALL`, and only within 30 min of a key-down (`last_ptt_on_ms`). It sends the station callsign and no other station data. `HeardByClient` refuses any attempt within 300 s of the previous one, failed attempts included. Its reports reach only the TUI relay snapshot (`TuiMessage::HeardBy`), never the message bus, scoring, power or autonomous decisions.

<a id="i50"></a>
### I50. Station health alerts (PAN-564)

Station health alerts only observe. `HealthSources::read` loads five values (`rig_conn_state`, the coordinator's `health_audio_alive`, `audio_output_alive`, `ClockSkewShared::status` and `ptt_off_unconfirmed`) and nothing else. The alert path never stores to a TX-gate input, never takes a lock shared with the Hamlib loop or the TX worker, and never clears, delays or changes a transmit mute. Every health alert goes through `AlertDispatcher::on_health`, so the three-failure pause and `alerts.webhook.max_per_minute` apply, and its text comes only from the fixed per-condition table in `coordinator/alerts/health.rs`.

<a id="i51"></a>
### I51. Decode clock hint (PAN-578)

The decode clock hint only observes live FT8 decodes after the false-positive filter. It writes only its own table, never `ClockSkewShared`, a TX-gate input, the slot clock or TX timing. `ReadinessSources::snapshot` carries it only while SNTP status is `NotMonitored` or `Unreachable`. It is a Warning, never a Blocker or a health-alert input. `display_only_guard_tests.rs`, `replay_gate_tests.rs` and `sntp_result_wins_over_the_decode_hint` enforce this.

<a id="i52"></a>
### I52. Support bundle (PAN-568)

`pancetta support-bundle` returns in `main()` before logging starts, so it appends nothing to the logs it collects, and it never opens a network socket, rigctld connection, audio device, instance lock or the macOS relaunch. It writes only its `--output` file, created exclusive (`create_new`) with mode `0600` on Unix; an existing entry at the path, a dangling symlink included, is refused, and a file the command created is removed on any write failure while a pre-existing file never is. Every member passes the two redaction passes (the one field list in `pancetta-config`, then every loaded secret value raw and JSON- and TOML-escaped, plus the home directory path and name). An unparsed config leaves out the config text and the logs, with the reason in the manifest, and still exits 0. `offline_checks_tests.rs`, `support_bundle` unit tests and `support_bundle_cli.rs` enforce this.

<a id="i53"></a>
### I53. Station-agent retune bounds and rate (PAN-613)

After the PAN-283 capability check, a station-agent `setFrequency` or split-enabling `setSplit` requires a positive whole number of hertz inside `rig.frequency.limits`. When `rig.frequency.band_plan.edge_warnings` is enabled, the split TX dial must also be inside the configured band plan. I41 runs next. Each peer may then send two retunes back to back and one more every three seconds, shared across both commands. The controller gate runs last. A dial, activity or rate refusal sends one error to that peer, takes no control, reaches neither Hamlib nor the split atomic, and spends no allowance. A controller refusal also leaves the rig unchanged. `retune_guard_tests.rs` enforces the new guards.
