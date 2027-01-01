# AGENTS.md

## Cross-repo Contracts

Clone `dispensa` as a sibling directory, `git pull --rebase` it, and scan its `questions/` and `contracts/` before any cross-cutting work; propose interface changes with other repos there first.

## Project Overview

Pancetta is an autonomous FT8 ham radio station written in Rust. The goal is a fully operational on-air system: decode, call, complete QSOs, and log, with priority-based station selection, multi-stream TX, and integration with cqdx.io.

- **Workspace**: 14 crates; roles and layering in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) § Crate Dependency Graph. `pancetta` (coordinator, message bus, runtime) is the integration point; `pancetta-research` is local-only.
- **Capability state**: what each capability has been proven to do, including unreleased work awaiting qualification, is README.md § [Capability status](README.md#capability-status); record status there, not here.
- **Ham radio / FT8**: 15-second slots, 8-GFSK, LDPC+CRC, structured exchange (CQ → grid → report → RR73).
- **Hardware target**: Yaesu FTdx10 via USB on a Windows 11 MiniPC; Mac for development.
- **cqdx.io**: first-party service (owned by the developer) for rarity scoring, needed DXCC/grid lookups and live spots; pancetta can get custom endpoints. Requirements: `docs/cqdx-api-requirements.md`.

## Building and Testing

```bash
cargo build                                              # full workspace
cargo test --workspace --features transmit               # all workspace tests
cargo test -p pancetta-ft8                               # standalone (manta) build incl. encoder; skips `transmit`-gated files
cargo test --features transmit -p pancetta-ft8           # all FT8 tests (`transmit` adds the audio/PTT transmitter and `serde`)
cargo test -p pancetta --test loopback_qso               # end-to-end QSO: encode → modulate → decode
cargo test -p pancetta-hamlib --lib -- --test-threads=1  # per-test current_thread runtime; deterministic mock-rig tests
cargo sweep --installed && cargo sweep --maxsize 10GB    # Build hygiene: target/ reaches 40-50 GB; run periodically
python3 scripts/opt_gate.py run                          # local decoder cost gate (PAN-582): unlimited set must not lose a decode; never in CI
python3 scripts/live_recall.py run --manifest research/corpus/live-air/<set>.manifest.json   # shipped-pipeline recall vs jt9, misses by stage (PAN-533); never in CI
```

New unit tests go in the same crate, `src/<module>/tests/<behaviour>_tests.rs`, declared with `#[cfg(test)] #[path = "..."] mod <behaviour>_tests;` (CONTRIBUTING.md § Unit Tests); renaming a test module renames its tests.

## Key Invariants

One line per rule; `In` links to its full statement, with exceptions and timings, in [docs/invariants.md](docs/invariants.md). Read the full statement before changing code a rule covers. A new invariant gets the next number there and one line here.

- macOS responsibility relaunch (PAN-264): only microphone-opening commands relaunch, the thin parent never initialises logging, config, audio or rig, any failure falls back to in-process, and no other OS relaunches. [I1](docs/invariants.md#i1)
- Every concurrent active QSO transmits on the same parity; never TX in sequential windows. [I2](docs/invariants.md#i2)
- Single-scorer: the TX-placement display and autonomous decisions share one allocator path. [I3](docs/invariants.md#i3)
- Remote gateway bus sends are additive-only; `pancetta-tui` behavior stays byte-identical. [I4](docs/invariants.md#i4)
- The armed-TX gate fails CLOSED (poisoned lock ⇒ no remote TX) and ANDs under `TxPolicy`; no remote QSO frame is ever emitted as `TxOrigin::Local`. [I5](docs/invariants.md#i5)
- Remote peers are identified only by the keyId proven in their Noise msg1, and get nothing until a verified `hello` grants a currently-valid `status`+ capability. [I6](docs/invariants.md#i6)
- A remote peer's authority is re-checked on every action and outbound frame; a refresh that drops a peer evicts, deny-lists and disarms it (PAN-96). [I7](docs/invariants.md#i7)
- The local gateway sends nothing before a `hello` with the matching `gatewayToken`, refuses unlisted browser Origins, and binds non-loopback only with `allow_network_exposure` (PAN-99). [I8](docs/invariants.md#i8)
- Drop-stale-TX (PAN-117): the worker re-checks QSO liveness and `tx_late_max_ms` headroom at the last instant before PTT; an over-cap frame is dropped, never keyed. [I9](docs/invariants.md#i9)
- Key-down never waits on the bus channel table: every PTT-on goes through the synchronous, lock-free `tx::send_ptt_command` (PAN-202). [I10](docs/invariants.md#i10)
- A frame, bundle or tune whose PTT-on returns `Dropped` while Hamlib's route is registered is never played or reported as aired (PAN-278); a played frame whose key-down Hamlib never confirmed reports as not sent (PAN-643). [I11](docs/invariants.md#i11)
- Every TX-worker unkey after a key-down goes through `PttGuard::release`, which stands down only on `PttRelease::Delivered` (or `NoRig`) (PAN-273). [I12](docs/invariants.md#i12)
- Shutdown unkeys through the Hamlib loop (PAN-277): an unkey-only drain discards key-downs, alongside a concurrent direct rigctld unkey on hardware routes. [I13](docs/invariants.md#i13)
- The Hamlib loop clears the PTT watchdog only after the rig acknowledges PTT-off; a failed unkey latches `ptt_off_unconfirmed` and retries every tick (PAN-272); keyed time counts on the monotonic and suspend-aware clocks (PAN-686). [I14](docs/invariants.md#i14)
- PTT method (PAN-357, PAN-476, PAN-540, PAN-542): `ptt_line::ptt_route` is the only mapping from `rig.ptt` to a keying path; a method with none is refused, and line or managed-rigctld key-downs need a confirmed line or child. [I15](docs/invariants.md#i15)
- The TX worker refuses, never keys, a frame whose QSO's relocation epoch moved before it acquired `ptt_sync_gate` (PAN-145). [I16](docs/invariants.md#i16)
- The TX worker never sends into its own `Ft8Transmitter` channel; messages it took and has not handled go back on the front of `TxRequeue` (PAN-73). [I17](docs/invariants.md#i17)
- The TX hard mute also refuses while rig CAT is `PollingFailed` or audio output has stopped calling back, and clears on recovery (PAN-115); and refuses whenever rig control is off with no opt-in (`PANCETTA_MOCK_RIG=1`, `--test-tx`, or `rig.ptt.method = "vox"` outside replay, PAN-618): the `RigControlOff` cause, fail-closed from construction (PAN-617). [I18](docs/invariants.md#i18)
- Band-plan gate (PAN-118, PAN-206): every PTT-on path refuses before PTT when the split-aware TX RF falls outside the configured band plan. [I19](docs/invariants.md#i19)
- SWR protection (PAN-251): keyed time above `max_swr` that reaches `swr_trip_delay_ms` runs the shared `tx_halt`; a rig without SWR readings is warned about, never blocked. [I20](docs/invariants.md#i20)
- TX-offset candidates have one source, `frequency::admissible_candidates`; a new constraint kind goes into `TxOffsetConstraints`, never into one path (PAN-80). [I21](docs/invariants.md#i21)
- `mode=FT8` paths must remain byte-identical when FT4/FT2 features are untouched. [I22](docs/invariants.md#i22)
- Stable decoder API (PAN-380): an item pinned by `pancetta-ft8/tests/stable_api_guard.rs` changes only with a minor bump, README list, guard and `CHANGELOG.md` in one PR, proposed in dispensa first. [I23](docs/invariants.md#i23)
- Registry packaging (PAN-384): only `pancetta-core` and `pancetta-ft8` publish, together, through `include` whitelists that `scripts/ci/check-publish-package.sh` keeps green. [I24](docs/invariants.md#i24)
- External WSJT-X decodes (PAN-381) reach only `ft8_to_tui_tx`, never the bus; acting on one needs its WSJT-X dial, mode and band to match pancetta's (PAN-475, PAN-435, PAN-443, PAN-429, PAN-287). [I25](docs/invariants.md#i25)
- Every acting consumer of `MessageType::DecodedMessage` drops a decode captured on a different band than the live dial, failing open on unknown dials (PAN-69). [I26](docs/invariants.md#i26)
- `merge_with` must carry every config field, merging by replacement unless `merge_rules_tests.rs` lists another rule (PAN-371). [I27](docs/invariants.md#i27)
- A TX frame that will not air as itself settles through `coordinator::tx_outcome::settle_unaired_frame`; a not-viable superseder is requeued, never dropped (PAN-279). [I28](docs/invariants.md#i28)
- Every transmitted frame reflects the freshest `MessageToSend` the QSO engine emitted and the bus accepted for that qso_id at key-time, or at a mid-TX abort+re-key. [I29](docs/invariants.md#i29)
- TX outcome reports go through `MessageBus::send_message_durable` into a `DurableInbox`; a full channel parks them, never drops them (PAN-185). [I30](docs/invariants.md#i30)
- At most one QSO object exists per (callsign, band) among active-or-recently-completed QSOs; repeated manual actions resolve to it, never spawn a sibling. [I31](docs/invariants.md#i31)
- A completion that queues a closing frame logs (`QsoCompleted`) only when that frame's `TxFrameSent` arrives; an unaired close reverts or retires unlogged (PAN-280, PAN-392, PAN-391). [I32](docs/invariants.md#i32)
- Every write to `qsos.adi` holds the `qsos.adi.lock` file lock; the live writer waits at most 60 s, then writes rather than drop a QSO (PAN-214). [I33](docs/invariants.md#i33)
- Readiness strip: blockers and warnings render from typed state every frame, and its TX verdict comes from `tx_mute_causes`, parity-tested against `tx_hard_mute_reason` (PAN-89). [I34](docs/invariants.md#i34)
- The coordinator supervisor auto-restarts crashed tasks (5 restarts/10min); teardown releases PTT, and TX stays inhibited throughout a Hamlib restart window. [I35](docs/invariants.md#i35)
- TUI keys (PAN-327): every bound key resolves through `keymap::resolve` into exactly one `Action`; any change to what a key does re-blesses `key_effects.golden` (`PANCETTA_BLESS_KEY_EFFECTS=1`). [I36](docs/invariants.md#i36)
- TUI colours (PAN-387): only `pancetta-tui/src/theme.rs` names a colour; any change to what a theme paints re-blesses `theme_snapshots/` (`PANCETTA_BLESS_THEME_SNAPSHOTS=1`). [I37](docs/invariants.md#i37)
- Spot-call QSY (PAN-287): Space on a network spot retunes only through `coordinator::spot_call`, never while keyed, across an answered QSO, or without a Hamlib route. [I38](docs/invariants.md#i38)
- Every autonomous band hop goes through `coordinator::band_hop::execute_band_hop`, never while keyed, across an exchange in progress, or in Fox mode (PAN-451, PAN-385, PAN-447). [I39](docs/invariants.md#i39)
- Fox streams (PAN-386): each Fox-role QSO transmits on a pinned 60 Hz slot in 300-900 Hz; type 0.1 frames form only in `encode_and_modulate_multi_tx_with_fox` (PAN-280). [I40](docs/invariants.md#i40)
- A station-agent `setFrequency`/`setSplit` is refused while the rig is keyed or any active QSO has no `remote_client_key_id` (PAN-252). [I41](docs/invariants.md#i41)
- Data directory and instance lock (PAN-376): every default path resolves through `pancetta_core::data_dir`; a live station holds `<data-dir>/pancetta.lock` until exit (PAN-214). [I42](docs/invariants.md#i42)
- Slot clock (PAN-358): slot timing reads time only through the coordinator's one `SlotClock`; a step of 1 s or more resyncs its timers and the TX worker drops older-epoch frames (PAN-483, PAN-489, PAN-484, PAN-114, PAN-477). [I43](docs/invariants.md#i43)
- The startup index rebuild keeps an old `qso.db` holding contacts ADIF lacks before renaming over; staleness compares contacts, never mtimes (PAN-282). [I44](docs/invariants.md#i44)
- TX-worker aborts (PAN-322): Step 6/8 sleeps go through `on_sleep_outcome`, Step 4 waits through `on_ptt_wait`; an abort change re-blesses `tx_abort_transcripts.golden` (`PANCETTA_BLESS_TX_ABORT=1`) from the base commit. [I45](docs/invariants.md#i45)
- Plain front end (PAN-571): `--plain` swaps only the TUI runner, acts only through `TuiCommand` and the presence atomic, stamps presence only from typed lines, halts on end of input, and prints only ASCII lines. [I46](docs/invariants.md#i46)
- Decode history (PAN-567): ALL.TXT lines come only from `relay_native_decode` and the two TX-log append sites via the non-blocking `DecodeHistory::record`; `--replay` and `enabled = false` write and delete nothing. [I47](docs/invariants.md#i47)
- Never-call (PAN-565): every named-partner open, latch, automatic answer, promotion, rearm and final pre-PTT gate for single frames and bundle members refuses a `pancetta_core::never_call` match; only a QSO whose partner has answered finishes; a poisoned list fails closed. [I48](docs/invariants.md#i48)
- PSKReporter heard-by (PAN-569): opt-in, callsign-only, within 30 min of a key-down, a 300 s floor held by HeardByClient across failures; reports reach only the TUI relay snapshot, never the bus. [I49](docs/invariants.md#i49)
- Station health alerts (PAN-564) only load five health inputs and send through `AlertDispatcher::on_health`; they never write a TX-gate input or clear, delay or change a transmit mute. [I50](docs/invariants.md#i50)
- Decode clock hint (PAN-578): display only; it writes only its own table, never `ClockSkewShared`, a TX-gate input, the slot clock or TX timing, and shows only while SNTP status is `NotMonitored` or `Unreachable`. [I51](docs/invariants.md#i51)
- Support bundle (PAN-568): `support-bundle` returns before logging, writes only its exclusive-create `0600` `--output` file, opens no network socket, rigctld connection, audio device or instance lock, redacts every member by field and by value plus the home directory, and an unparsed config leaves out the config text and the logs. [I52](docs/invariants.md#i52)
- Station-agent retune bounds (PAN-613): remote dials must be positive whole hertz inside `rig.frequency.limits`. Split TX must also be in band when `edge_warnings` is enabled. After PAN-283, dial validation and I41, each peer gets two retunes then one per three seconds, before control. [I53](docs/invariants.md#i53)

## Where Things Live

- `docs/DECISIONS/`: decision digests by subsystem; known gaps/TODOs in `2026-07-development-phases-and-gaps.md`
- `docs/ARCHITECTURE.md` (crates, data flows), `docs/CONFIG.md` (configuration), `docs/fcc-part97-compliance.md` (TX safety), `docs/superpowers/specs/` (design specs), `CHANGELOG.md`
- `wiki/INDEX.md`: accumulated gotchas; read it before deep exploration and distill new ones into it (or `docs/` if normative) after substantive work. The wiki is descriptive; code and `docs/` win any conflict.
- PR review convergence (round-based, per reviewer): the `resolve-review-feedback` and `land-pr` skills (credenza, symlinked into `~/.claude/skills/`); canonical text in `docs/DECISIONS/2026-08-07-pr-review-convergence-policy.md`, synced from `credenza/claude/skills/resolve-review-feedback/references/convergence-policy.md` (edit that, not the copy).

**Documentation policy:** this file is the standing brief, kept to about 100 lines. Decision narratives, feature history and gap tracking go to `docs/DECISIONS/`, capability status to README.md, invariant detail to `docs/invariants.md`. When sources conflict: code > curated docs > `docs/DECISIONS/` > `docs/superpowers/specs/` and implementation plans.

## Multi-Agent Hygiene

You are never alone in this repo. Other agents may work concurrently in other clones, branches, or worktrees.
- **Start fresh:** `git fetch` and rebase onto `origin/main` before deciding anything; a stale clone can diverge silently.
- **Claim before work:** search open PRs/issues first, then open a draft PR early; the draft PR *is* the claim.
- **Isolate:** always a branch (worktree preferred), never a shared checkout's main; per-session scratch dirs, no fixed ports.
- **Flush at the end:** push (`--force-with-lease` only) and open/update your PR before finishing; unpushed work is invisible.
- **Main moves only by PR merge.**
