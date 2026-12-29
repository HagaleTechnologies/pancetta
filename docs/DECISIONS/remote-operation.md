<!-- Covers: remote operation (gateway, station agent, split/tune). Content moved from CLAUDE.md 2026-07-07.
     For current behavior trust the code and specs in `docs/superpowers/specs/`. -->

# Remote operation

## Arbitrary-frequency tune + rig-level split (RX≠TX)

`coordinator/{mod.rs,hamlib.rs,tui_relay.rs}`, `pancetta-hamlib/src/{rig.rs,rigctld.rs,mock.rs}`, `pancetta-qso/src/qso_manager.rs`, `pancetta-tui/src/{tui_runner.rs,app.rs,ui/mod.rs}`: a single `split_tx_frequency_hz: Arc<AtomicU64>` atomic (0 = simplex; nonzero = split TX dial Hz) sits beside the RX-dial `operating_frequency_hz`; the **effective TX dial** is `split != 0 ? split : rx_dial`. The Rig trait gains `set_split`/`set_split_freq` (rigctld short-form `S`/`I`, allow-listed, `OPERATOR-CONFIRM(split)`), driven by `RigControlMessage::SetSplit { enabled, tx_frequency }` (hamlib loop sets VFO B TX freq + split-on, RX stays VFO A). Completed-QSO RF is stamped against `effective_tx_dial(rx_dial, split)` at all three stamp sites so split QSOs log the real TX RF. TUI: **Shift+F** opens a modal (RX dial MHz + optional TX split MHz; blank = simplex) → `TuiCommand::SetSplit`; a required **once-per-session** modal warns when the computed TX RF falls outside the US ham bands (`pancetta_core::Band::from_frequency`; acknowledge-to-proceed, never blocks — region-aware band plans are a deferred TODO); a "SPLIT TX x.xxx" title-bar chip shows when active. Split auto-clears on band change (manual `=`/`-` and autonomous band-hop), since the split TX freq is band-specific. Spec: `docs/superpowers/specs/2026-06-25-arbitrary-freq-split-design.md`.

## Read-only remote gateway (Panino client, v1)

`pancetta/src/coordinator/remote_gateway/{mod.rs,translate.rs}`, `pancetta-protocol` crate, `pancetta-config/src/network.rs`: a **default-OFF, localhost-bound** axum WebSocket component that serves the read-only remote view (decodes + QSO progress + scalar status) to WebSocket clients (panino) using the `pancetta_protocol` wire types. **NO control / NO remote-TX** in v1 — inbound `clientCommand` frames are accepted but ignored (logged); the control/relay/auth path is gated behind dispensa ADR-0002 (Accepted) and is not built here. Started in `start_remote_gateway_component` (mirrors `start_pskreporter_component`: disabled → drain channel, enabled → bus-pump + axum-serve tasks). The pure `translate.rs` maps bus payloads → protocol types (`ActiveQsoSnapshotItem`→`QsoProgress`, `DecodedMessage`→`DecodedView` enriched with worked/needed/atno from `CachedStationLookup`, etc.). Live feed via **additive dual-destination** bus sends gated on a cached `gateway_enabled: Arc<AtomicBool>` (zero overhead when off): decode fan-out (`ft8.rs`), `ActiveQsosSnapshot` ×3 (`qso.rs`), Frequency+SignalStrength (`hamlib.rs`), Split-clear (`autonomous.rs`), Mode (`tui_relay.rs`, see below) — the existing `→Tui` sends are **untouched** (additive-only invariant; `pancetta-tui` diff empty). After an authenticated `hello`: `Welcome{StateSnapshot}` (full state, sent every reconnect) then `event` deltas; `protocolVersion = 1`. v1 emits `decoded`/`activeQsos`/`frequency`/`signalStrength`/`split`/`mode`/`spectrum` (NOT `dxHunter` rows — client builds DX Hunter from the decode stream; NOT live `txStatus`/`txPolicy`). **`mode` field** (2026-07-06, dispensa Q-0027 — fulfills the Q-0009 promise made when FT4 landed): `StateSnapshot.mode: String` (station-wide operating mode, "FT8"/"FT4"/"FT2"; `#[serde(default)]` ⇒ "FT8" for back-compat) seeded from the live `active_protocol_mode` atomic at gateway startup, plus a new `ServerEvent::Mode` pushed on every successful Shift+M switch (`tui_relay.rs`'s `CycleOperatingMode` handler, gated through `relay_to_gateway` same as Frequency/Split) so already-connected clients see a live mode change without reconnecting. Additive/optional on the wire — no schema-breaking change. **`spectrum` event** (2026-07-22, dispensa Q-0024, rig-api v1.2): `ServerEvent::Spectrum{spectrum: {binStartHz, binWidthHz, magsDb, seq, timestamp}}`, event-only (not carried in `StateSnapshot` — consumers key off `seq` and tolerate gaps). Source is `pancetta-ft8::decoder::generate_waterfall_data` — raw, pre-normalization dB (distinct from the TUI's own 0-1 color-mapped waterfall, which is untouched). `ft8.rs` forwards one `MessageType::SpectrumRow` (native ~2.93 Hz/bin resolution, audio-baseband `audio_bin_start_hz`) per waterfall row (~4 per FT8 decode window) to the gateway, gated by `display_feed_enabled` exactly like the `DecodedMessage` relay. The pure `translate::spectrum_row_to_event` pair-averages bins down to ~5.86 Hz/bin (matching panino's fixture default) and converts `audio_bin_start_hz` → RF-absolute by adding the live dial frequency (mirrors `decoded_to_view`'s enrichment); `handle_bus_msg` assigns `seq` from a per-display-feed-session `AtomicU64`. Config: `[network.remote_gateway]` (`enabled`=false, `bind_addr`=`127.0.0.1:4080`, required `auth_token` when enabled, `allowed_origins`=[], `allow_network_exposure`=false). Clients must authenticate with `hello.gatewayToken` before receiving station data. Plain `ws://` is loopback-only unless explicitly exposed; wss/TLS remains deferred. See [gateway configuration](../CONFIG.md#networkremote_gateway--local-read-only-view-panino). Cross-repo: dispensa ADR-0003 (rig-API) + ADR-0009 (this v1 implemented profile) + `contracts/rig/rig-api.v1.schema.json`. Spec: `docs/superpowers/specs/2026-06-26-remote-operation-design.md`; plan: `docs/superpowers/plans/2026-06-27-remote-gateway.md`.

## Station agent — remote rig control (P0–P2 safety core + P3 relay/pairing wire landed offline; the FINAL TX authority)

`pancetta-agent` crate: `arm.rs`, `audit.rs`, `noise.rs`, `keys.rs`, `pairing.rs`, `capability.rs`, `relay.rs`, `session.rs`, `control.rs`; `pancetta/src/coordinator/{mod.rs,tx.rs}`; `pancetta/src/message_bus.rs`; `pancetta-config/src/network.rs`: the offline safety core for future remote operation. **`pancetta-agent`** ships (a) a Noise-IK E2E conformance layer (`noise.rs`), (b) an append-only **audit log** (`audit.rs`), and (c) the crown-jewel **armed-TX state machine** `ArmState` (`arm.rs`) — a **pure, clock-free** gate whose `tx_permitted(now_ms)` is the logical **AND** of armed ∧ tx-scope ∧ unexpired (TTL) ∧ heartbeat-fresh (dead-man, `HEARTBEAT_TIMEOUT_MS=30s`) ∧ local-consent ∧ ¬local-kill (adding a gate can only make it more restrictive). **Coordinator gate (the ONE change to the live TX path):** `MessageType::{TransmitRequest,MultiTransmitRequest}` carry a `TxOrigin` (`Local` **default** / `Remote`); every existing construction site is explicitly `Local`, so **local TX is byte-identical**. The coordinator holds `remote_tx_arm: Arc<Mutex<ArmState>>` (`remote_tx_arm()` accessor), seeded at startup with `set_local_consent(config.network.station_agent.remote_tx_enabled, now)`. The TX worker (`tx.rs`) gates **only** `origin == Remote` requests through `remote_tx_permitted(arm, now_unix_ms)` **before keying PTT** — if not permitted it drops exactly like the drop-stale-TX gate (no PTT, clears the TX strip, failed `TransmitComplete`, logs `target:"agent.tx"`). It **fails CLOSED on a poisoned lock** (the OPPOSITE of `tx_qso_is_live`'s fail-open — this is a safety gate) and **ANDs UNDER `TxPolicy`** (Disabled hard-mutes everything first). **Inert in P0–P2:** nothing arms it and nothing constructs a `Remote` request, and `[network.station_agent].remote_tx_enabled` **defaults OFF**, so `tx_permitted()` is always false — this phase adds the *gate*, not the ability to use it. Config `[network.station_agent]` (`enabled` [no runtime effect yet — transport unbuilt] + `remote_tx_enabled` [LOCAL operator consent] + `audit_log_path`), all default OFF/None. **P3 relay/pairing wire landed offline** in `pancetta-agent` (`relay.rs` relay.v1 frames + mockable `WsConn`; `session.rs` agent-leg auth + Noise-over-`env`; `pairing.rs` enroll client; `capability.rs` two-stage `verify_capability_token`→`verify_arm_grant`→`VerifiedArmGrant`; `control.rs` `map_client_frame`→`ControlAction`; `keys.rs` identity). **P3.4b — the live component (`pancetta/src/coordinator/station_agent/{mod.rs,net.rs}`)**: `start_station_agent_component` mirrors `start_remote_gateway_component` — **default-OFF + inert** (disabled OR unpaired OR missing relay/pairing URL → no-op drain task; local consent still seeded from config so the gate reflects `remote_tx_enabled` even when off). Enabled + paired: loads `AgentIdentity`+`PairedState` from `key_dir`, dials the relay (`net::RealWsConn`, tokio-tungstenite; pairing HTTP = `net::ReqwestPairingHttp`, both thin sync→async `block_on` bridges over the network-free agent traits), runs `AgentSession`, and dispatches decrypted control frames (`dispatch_action`): **`Arm{grant}`** → verify capability (pinned IdP) + client-signed grant (allow-list + `clientSig`) → `remote_tx_arm.lock().arm(verified)` (fail-closed: any verify error audits `TxDenied`, never arms); **`Heartbeat{arm_jti,seq}`** → `heartbeat(&arm_jti, seq, now)` — **P3.4c**: rejects a wrong `arm_jti` or non-monotonic `seq` WITHOUT sliding the window (a replayed heartbeat can't hold the arm past its dead-man; a fresh arm resets the seq); **`Disarm`**/session-teardown/socket-loss → `disarm()` (fail TX-off on control-channel loss, Part-97) + capped-backoff reconnect; **`Qsy`/`SetSplit`** → coordinator `RigControlMessage` (NON-TX rig control); **`TxRequest(callStation/answerCaller/startCq)`** → **P3.4c**: routed into the QSO engine as a **remote-origin** QSO (`QsoMetadata.remote_origin=true`), so every `TransmitRequest` it emits carries `TxOrigin::Remote` and is **arm-gated end to end** — creation is allowed but TRANSMISSION is gated: an unarmed remote operator's QSO is created yet every frame it emits is dropped by the TX
worker's arm gate — logged, surfaced to the local TUI Diagnostics overlay, AuditLog-appended,
and relayed to any connected remote client as a generic `error` event (dispensa Q-0051, all
three phases; see below). The origin derivation (`coordinator/qso.rs`: `origin = remote_origin ? Remote : Local`) covers the MessageToSend forward, keep-call, coalesce, and auto-73 resend sites; **no remote QSO frame is ever emitted as `Local`** (no arm bypass). `remote_origin` defaults false at every `QsoMetadata` site ⇒ local/TUI/autonomous QSOs byte-identical. **P3.4d — reconciled to the FROZEN `e2e-auth.v1` (dispensa `03bac8b`, Q-0014/Q-0015 resolved).** The arm frame is the `txArm` E2E inner frame `{type:"txArm", capabilityToken, grant}` carrying the `capabilityToken` (compact JWS) + `txArmGrant` as **siblings** — the token is verified as a SEPARATE input (against the pinned IdP key), NEVER read from inside the grant (`clientSig` signs only the canonical `txArmGrant`, which references the token via `capabilityJti`). `ControlAction::Arm{capability_token, grant}` maps the frame; a `txArm` missing either sibling is a **hard error** (`ControlError::MalformedFrame`, fail-closed), not a silent no-op. **`txEnabledUntil` (clock-2 TX enablement, epoch SECONDS):** the arm path additionally requires the capabilityToken to be TX-**enabled** — `capability::require_tx_enabled(cap, now)` refuses to arm unless `txEnabledUntil` is present AND `> now` (`CapError::NotTxEnabled`); an absent/expired enablement NEVER arms (status/qsy are unaffected — they don't call it). Minted only after a WebAuthn step-up, never client-asserted. **Short-TTL backstop** (in `verify_capability_token`): a non-enabled token is rejected if `exp − iat > 900s` (`TtlTooLong`); an enabled token skips the 900s cap but must satisfy `exp == txEnabledUntil` (`EnablementMismatch`) and `txEnabledUntil − iat ≤ 24h` (`EnablementTooLong`). **Arm-time best-effort deny-list:** `verify_arm_grant(…, revoked_jtis, …)` refuses a capability whose `jti` is on the deny-list (`Revoked`) FIRST (right after the enablement gate); the set is **EMPTY/inert in v1** (never blocks — the station-local TX-allow-list is the authoritative revoke; a future cqdx-fed deny-list, populated on (re)connect and fail-open when offline, is the documented seam on `ArmContext.revoked_jtis`). **`txDisarm{armJti}`** → `ControlAction::Disarm{arm_jti}`: fail-safe TX-OFF that ALWAYS disarms; `armJti` is a sanity match (a non-empty mismatch still disarms + `warn!`). Frozen-shape drift is guarded by field-name round-trip tests (camelCase `capabilityToken`/`armJti`, `type` consts) in `control.rs`. Read stream is minimal-v1 (decodes/status via `remote_gateway::translate`, opportunistic). `ComponentId::StationAgent` added. **End-to-end security proof** (`station_agent::tests::e2e_arm_over_noise_permits_remote_tx`): a scripted mock relay + client drive the REAL `AgentSession` through auth → Noise IK → an encrypted `Arm` → the shared `remote_tx_arm` becomes `tx_permitted`; negatives covered (consent-OFF never permits, un-allow-listed rejected, heartbeat-loss auto-disarms, replayed jti rejected). Case-3 (Remote request keys PTT when armed / dropped when not) stays proven by the existing P2.3 `coord_sim` remote-TX scenarios. Config `[network.station_agent]` gains `relay_url`/`pairing_api_url`/`key_dir`/`tx_allow_list` (all default None/empty; validation rejects enabled-without-URLs and remote_tx_enabled-with-empty-allow-list). Still **no autonomous-over-remote**; the agent remains the FINAL TX authority.

## WSJT-X-compatible UDP: emit + consume (2026-07-15)

`pancetta/src/coordinator/wsjtx_udp/{mod.rs,codec.rs}`, `pancetta-config/src/network.rs`
(`WsjtxUdpConfig`): a new default-OFF UDP companion-protocol component that emits
Heartbeat/Status/Decode/Clear/QSOLogged/LoggedADIF/Close for GridTracker/JTAlert/logger
interop, and consumes Reply/HaltTx/Replay when explicitly enabled. Spec:
`docs/superpowers/specs/2026-07-13-wsjtx-udp-design.md`; protocol reference:
`docs/superpowers/specs/2026-07-13-wsjtx-udp-protocol-notes.md`.

**Clean-room provenance.** The protocol reference notes were built entirely from
permissively-licensed sources — Apache-2.0 (`k0swe/wsjtx-go`), MIT (`bmo/py-wsjtx`),
BSD-3 (GridTracker, `schlatterbeck/wsjtx-srv`, `MarcFontaine/wsjtx-udp`), Qt's own GFDL
documentation, and WSJT-X's own release notes / user guide (documentation, not source).
WSJT-X's normative upstream reference (`Network/NetworkMessage.hpp`, GPLv3) was
**deliberately never read**, consistent with this repo's clean-room policy (README
§Provenance): every byte-level fact in the protocol notes traces to a permissive-license
citation, and facts that couldn't be verified that way are explicitly flagged (⚑) in the
notes' §8 and treated as best-effort rather than asserted. No GPL text or structure was
copied into pancetta.

**Arm-sharing decision: Option A shipped.** A GridTracker double-click (`Reply(4)`) is
remote TX initiation and is routed through the identical `TxOrigin::Remote` enforcement
the station-agent remote path already uses (`coordinator/tx.rs`'s `remote_tx_permitted`,
fail-closed on a poisoned lock, ANDed under `TxPolicy`). The design spec offered two
options for how `[network.wsjtx_udp].allow_tx_initiation` interacts with the shared
`remote_tx_arm`: **Option A** (shipped) — `allow_tx_initiation = true` seeds the SAME
`remote_tx_arm` the station agent's `remote_tx_enabled` seeds
(`remote_tx_arm_consent(station_agent_enabled, wsjtx_allow_tx_initiation)` — an OR of
both channels' local consent, applied at both `set_local_consent` call sites so neither
channel's seed clobbers the other's), with a loud startup audit diagnostic naming the
wsjtx-udp channel whenever it contributes the seed. **Option B** (not built) would have
added a dedicated per-channel `ArmState` checked separately in the TX worker. Rationale
for A: the arm is the operator's channel-independent "I consent to remote TX" last-line
bit — one shared surface is easier to audit and reason about than parallel arm gates that
must each be independently verified never to diverge, and both options converge on the
identical `TxOrigin::Remote` enforcement point regardless; each channel still carries its
own upstream per-message consent (`accept_udp_requests` + `allow_tx_initiation` +
source filtering, ANDed, same fail-closed posture as every other remote-TX gate) and
Option A required zero changes to the safety-critical `tx.rs` gate logic itself, only to
the seeding call sites. This decision was filed as a cross-repo question — dispensa
Q-0031 (<https://github.com/HagaleTechnologies/dispensa/pull/16>, merged) — per the
5-check remote-TX security spine and CLAUDE.md's cross-repo contract-first policy; the
merged PR is the concurrence record for shipping Option A.

**Correction (2026-10-13, PAN-98): per-channel consent.** Option A's safety argument
("each channel still carries its own upstream consent") held only for the WSJT-X UDP
channel. The shared `ArmState` remains (one arm, one TX-worker gate); the shared
consent boolean is gone. `ArmState` now holds one consent bit per channel
(`ConsentChannel::{StationAgent, WsjtxUdp}`), seeded independently at both seeding sites
from `remote_tx_enabled` and `enabled && allow_tx_initiation`;
`remote_tx_arm_consent` is deleted. The originating channel's own current consent is
required at every enforcement point: **arm**: `verify_and_arm` and `ArmState::arm` refuse
without station-agent consent, since arming is a station-agent-only act. **Intent**: a
station-agent `txRequest` is refused, audited `TxDenied`; WSJT-X Reply keeps its gate 2.
**Transmission**: `remote_tx_permitted_for` and `ArmSnapshot` pick the bit from
`remote_client_key_id`: `Some` means station agent, `None` means the WSJT-X UDP bridge.
Consequence: with `remote_tx_enabled = false` nothing can arm, so WSJT-X-UDP-originated
frames are dropped `not-armed` even with `allow_tx_initiation = true`. A follow-up
dispensa question should record this correction against Q-0031's concurrence record.

**v1 non-goals.** No IPv6 (multicast destinations are IPv4-only; an IPv6 `destination`
falls back to non-multicast socket-option handling and — deliberately fail-closed for the
inbound gate — is still treated as a multicast-shaped peer for source filtering, never
the looser unicast-single-peer path). No cryptographic peer authentication of any kind:
inbound-request trust is LAN-scoped IP-source gating only (`request_allowed`: unicast
destinations infer the single configured peer host, multicast destinations require an
explicit non-empty `allowed_request_hosts` allow-list, empty = refuse everyone). This
matches WSJT-X's own upstream security posture for this protocol — the real WSJT-X
"Accept UDP requests" checkbox has no peer-auth story either, and the protocol has no
provision for one (no signing, no shared secret, no TLS). Pancetta's `Id`-field targeting
and the five-ANDed-gate model add real risk-reduction on top of that baseline, but the
transport-level trust boundary is deliberately the same as upstream's: a hostile actor
already on the operator's LAN, sourced from an allow-listed (or destination-matching)
host, is out of scope for v1 — consistent with treating the LAN itself as the trust
boundary, the same assumption WSJT-X, GridTracker, and JTAlert all make.

**Operator verification needed (meatspace, at-rig).** No in-repo running list for
at-rig action items was found for this branch (see CLAUDE.md's multi-agent-hygiene /
memory conventions for cross-session tracking), so the acceptance drill from the design
spec's §Acceptance items 2-4 is recorded here instead, for the operator to run once the
station hardware is available:

1. **Same-host GridTracker (spec item 2):** with pancetta and GridTracker on one
   machine (`destination = "127.0.0.1:2237"`), confirm GridTracker's Band Activity shows
   pancetta's live decodes and its map populates from Status — visual check.
2. **Cross-host decode flow (spec item 3, first half):** GridTracker on a second LAN
   machine, pancetta on the rig machine, multicast `destination` (e.g.
   `224.0.0.73:2237`) with `multicast_interface` set to the real LAN NIC — confirm
   decodes/status arrive on the second machine.
3. **Double-click call + HaltTx (spec item 3, second half):** with
   `accept_udp_requests = true`, `allow_tx_initiation = true`, and the second machine's
   IP in `allowed_request_hosts` (or unicast, which infers it), double-click a CQ in
   GridTracker and confirm pancetta calls the station — arm-gated, visible in the QSO
   panel and in the `remote.wsjtx` diagnostics (`Shift+D`). Then confirm GridTracker's
   "Halt TX" button stops pancetta's TX within one slot.
4. **Hostile-replay negative check (spec item 4):** with `accept_udp_requests = false`
   (the default), have a LAN host replay a previously-captured valid `Reply` packet at
   pancetta and confirm it produces **zero TX** and an audit trail entry (refused, not
   silently dropped) in `Shift+D`.

## Concurrent multi-client station agent (2026-07-20)

`pancetta-agent/src/multi_session.rs` (new), `pancetta-agent/src/relay.rs`,
`pancetta/src/coordinator/station_agent/{mod.rs,net.rs}`,
`pancetta/src/coordinator/{mod.rs,remote_gateway/mod.rs}`: the station agent now admits up to
`MAX_PEERS` (8 — the relay's own `MAX_CLIENTS` cap) concurrent, independently-Noise-sessioned
clients over the one relay websocket, instead of exactly one. Six implementation tasks landed,
all with clean reviews (no Critical/Important findings):

1. **`CAPACITY` terminal-code fix** — `relay.rs` was missing the 12th relay.v1 terminal code
   (sent by the relay on a 9th-client attempt); now handled like the other 11.
2. **Timeout-bounded websocket receive** — `WsConn::recv_text` (and `RealWsConn`) gained a
   bounded-wait variant so the session loop can interleave control-frame reads with other
   per-tick work instead of blocking indefinitely.
3. **`MultiPeerSession`** (`pancetta-agent`, new module beside `session.rs`) — demuxes the
   single relay leg's `env` frames by DO-authenticated `src` into per-peer Noise state
   (`HashMap<String, PeerState>`), admission-checks an unknown `src` against the station-local
   `tx_allow_list` *before* allocating any handshake state, and reports `Plaintext`/
   `PeerEstablished`/`PeerDown`/`Idle`/`Closed` to the caller. `AgentSession` is kept untouched
   as the tested single-peer reference.
4. **Coordinator switch to `MultiPeerSession`** with per-peer identity binding — `ArmContext`
   gained a `peers: HashMap<String, PeerCtx>` (each peer's own `hello_scopes`, rooted in the
   actual demuxed `src` of the frame that carried its capability token, never a session-global
   value or another peer's identity).
5. **One-controller-at-a-time, free grab** — `ArmContext::controller: Option<String>`. Rules:
   `takeControl` from any admitted peer holding a currently-valid `qsy`-or-higher hello capability
   always succeeds (a status-only or unauthorized peer is refused with no state change, PAN-253),
   disarming a displaced controller's live arm first (arms never transfer — the new controller must re-arm through the full grant
   verification); `releaseControl` from the controller clears it (disarms if armed); a
   control-mutating action from `controller == None` implicitly grabs it (so a legacy client that
   never sends `takeControl` still arms exactly as it always has), but only from a peer that holds
   a currently-valid hello capability, checked before the grab: `txArm`, `setFrequency`,
   `setSplit` and TX requests (`callStation`, `answerCaller`, `startCq`) need `qsy` or higher
   (PAN-283), and `stopCq` needs any scope (PAN-250); a peer without it is refused with no
   state change and no frame; the same action from a
   non-controller while someone else holds control is refused with an audited error frame, never
   an implicit grab; controller `down`/session teardown/shutdown clears `controller` and disarms,
   a listener disconnecting disarms nothing.
6. **Shared display feed / relay read stream** — the gateway's bus→`ServerEvent` translation
   pump (`handle_bus_msg`) was hoisted into `remote_gateway::DisplayFeed`, started when *either*
   the localhost gateway or the station agent is enabled (`display_feed_enabled` generalizes the
   old `gateway_enabled` flag; TUI emit sites are untouched, additive-only). The station agent
   subscribes a `broadcast::Receiver<ServerEvent>` and, between control-frame reads, drains it
   and fans each event out as an encrypted `env` per established peer — the module doc's old
   "read stream (minimal v1)" aspiration is now real. `ServerEvent::ControlState` (already
   defined in rig-api.v1, no wire change) is sent per-peer on every controller/arm transition and
   on session establishment.

**Two deliberate safety asymmetries** (reviewed and intentional, not gaps):

- **`Disarm` is accepted from ANY established peer**, controller or not — fail-safe TX-OFF beats
  exclusivity, consistent with disarm-any's pre-existing posture.
- **`Heartbeat` is accepted from any peer** — `ArmState`'s existing `arm_jti` + monotonic-`seq`
  binding already guarantees only the armer's heartbeats can slide the dead-man window, so
  restricting heartbeat acceptance to the controller would add no safety and would risk
  spurious disarms if control changes hands mid-session.

No relay or cqdx-side wire changes: `controlState`, `error`, `takeControl`, and `releaseControl`
all already existed in rig-api.v1 — this work defines semantics for the previously no-op verbs.
Spec: `docs/superpowers/specs/2026-07-20-concurrent-multi-client-station-agent-design.md`
(Status: Implemented). Plan:
`docs/superpowers/plans/2026-07-20-concurrent-multi-client-station-agent.md`.

## `armedUntil` ceiling raised 10 min → 60 min (dispensa Q-0048), 2026-07-29

panino's operator hit this live: `armedUntil`'s v1 conservative 10-minute ceiling (originated as an
arbitrary `N` instantiation in dispensa ADR-0002 §Decision #5, never derived from a Part-97 number or
specific threat model) forced a full re-arm ceremony every 10 minutes during any real operating
session. Confirmed via `docs/fcc-part97-compliance.md`: §97.109(c) control-operator presence is what
the dead-man heartbeat already enforces continuously (the client sends every 5-15 s; the station
disarms after 30 s of silence); `armedUntil` is a
coarser, independent worst-case-exposure backstop, not doing compliance work the heartbeat isn't
already doing. cqdx concurred (2026-07-28) on 60 minutes as a fixed contract constant (not
station-configurable — matches the existing `MIN_HEARTBEAT_SEC`/`MAX_HEARTBEAT_SEC` pattern).

Coordinated three-sided bump, in-place `e2e-auth.v1` text/bound amendment (not a `v2` — no field
shape changes): dispensa's `contracts/auth/e2e-auth.v1.schema.json` `txArmGrant.armedUntil`
description → `<= 60 min`; pancetta's `MAX_ARM_MS` (`pancetta-agent/src/capability.rs`) →
`3_600_000`; panino's `TxArmController.arm()` `BOUNDS` ceiling updates separately on panino's side
(not this repo). None of the three should land independently — a mismatched trio would be a live
footgun (e.g. panino allowing 60 min while pancetta still rejected above 10). Full thread: dispensa
`questions/0048-relax-tx-arm-armeduntil-10min-ceiling.md`.

## Remote-TX arm-gate drop gains full visibility — local, audit, and wire (dispensa Q-0051), 2026-07-30

panino reported (dispensa Q-0051): a remote client's QSO could show `active` via `activeQsos` while
its transmissions were silently dropped by the Step 0a remote-TX arm gate (`tx.rs`), with only an
`info!`-level log line as any trace — no operator-visible signal anywhere, local or remote.
Confirmed both the single-TX (`tx.rs`'s `TransmitRequest` handler) and multi-TX bundle sibling drop
sites matched exactly: unlike their neighboring Step 0 (`TxPolicy::Disabled`) and Step 0b
(drop-stale-TX) gates — both of which already call `emit_diagnostic` — Step 0a called only `info!`.
Also found the QSO-creation-time comment in `station_agent/mod.rs` (`ControlAction::TxRequest`
handling) claimed the TX worker "audits" the drop; it didn't — the TX worker has no access to the
station agent's `AuditLog` at all today (constructed locally inside
`start_station_agent_component`, never a shared coordinator field).

**Phase A (this fix):** both Step 0a sites now call `emit_diagnostic` (`target: "agent.tx"`,
`DiagnosticLevel::Warn` — a security-relevant drop, not routine housekeeping) alongside the existing
log line, upgraded from `info!` to `warn!` to match. Surfaces immediately in the TUI's Diagnostics
overlay (Shift+D), matching the sibling gates' existing pattern exactly — no new abstraction, reuses
the generic `emit_diagnostic` helper already wired into ~13 other call sites. The stale
`station_agent/mod.rs` comment was corrected to describe what's actually true today.

**Phase B (audit event), shipped same day.** The TX worker had no access to the station agent's
`AuditLog` at all — it's constructed locally inside `start_station_agent_component`, never a shared
coordinator field. Fixed by hoisting construction up into `ApplicationCoordinator` itself: a new
`audit_log: AuditLog` field (+ `audit_log()` accessor, mirroring `remote_tx_arm()`), built once at
startup from `[network.station_agent].audit_log_path` (falling back to
`pancetta_agent::audit::default_audit_path()`), cheap to construct unconditionally since `AuditLog`
does no I/O until `append()`. `start_station_agent_component` now uses `self.audit_log()` instead of
building its own; the TX worker captures a clone the same way it already captures `remote_tx_arm`.
Both Step 0a drop sites now append `AuditKind::TxDenied` (operator callsign best-effort read from
the arm state, `None` when nothing to attribute), matching the existing `Arm`-rejection audit
pattern in `station_agent/mod.rs` exactly.

**Phase C (client-visible wire signal), shipped same day — no contract change.** New
`MessageType::TxDenied { reason, qso_id }` bus variant; both Step 0a sites call
`remote_gateway::relay_to_gateway` (the same additive dual-destination pattern already used from
`hamlib.rs`/`autonomous.rs`/`qso.rs`, 8+ existing call sites) to forward it to
`ComponentId::RemoteGateway`. `translate::server_event_from_bus` maps it to the already-frozen,
already-wire-shipped `ServerEvent::Error { component: "tx", message }` — the exact reuse proposed in
the original question, requiring zero `rig-api.v1` schema touch.

Full technical trail: dispensa
`questions/0051-remote-tx-dropped-by-arm-gate-is-invisible-to-clients.md`.

## StationAgent crash teardown is a definitive, attributed disarm (PAN-5), 2026-07-31

A StationAgent task death is a security-state transition, not merely a lost transport. Both the
live session's unwind guard and supervisor teardown disarm the shared `ArmState` with
`DisarmReason::ComponentCrash`, preserving an accurate audit attribution instead of reporting an
operator disarm. If the arm mutex is poisoned, teardown recovers the protected state, removes the
session, applies the disarm effects, and only then calls `clear_poison`; the remote-TX gate therefore
remains fail-closed until no live authorization remains.

The crash invalidates only remote-origin QSOs (`QsoMetadata.remote_origin == true`), reported as
`QsoFailureReason::ComponentCrash("StationAgent")`. Local QSOs do not depend on StationAgent and
continue unchanged. A restarted StationAgent keeps the same shared arm object but cannot inherit an
authorization: re-arming must pass through the normal capability and grant-verification path.

## Client identity binding + hello-gated read stream (PAN-95, 2026-10-12)

The station agent's multi-peer session now establishes a relay peer only under the keyId it proves
inside the Noise IK handshake, and it sends a peer nothing until that peer holds a currently-valid
`status`-or-higher capability from a verified `hello`. This brings pancetta in line with dispensa
Q-0019 §5 and Q-0023. The TX-arm chain (`capabilityToken`, `txArmGrant.clientSig`,
`tx_arm_allow_list`, `ArmState`) is unchanged. Spec, including the ready-to-file dispensa question:
`docs/superpowers/specs/2026-10-12-client-identity-binding-design.md`.

Decisions:

- **D1 — proof in msg1.** The client puts a JSON identity proof in its Noise IK msg1 payload: its
  Ed25519 identity public key and its pairing.v1 `idSig`. The station verifies `idSig` over the
  initiator static key the handshake authenticated (`get_remote_static()`), and the peer's identity
  is the keyId derived from the proven Ed25519 key. keyIds are self-certifying, so no registry or
  provisioning is needed, and it works in both static-config and cqdx-poll modes. Rejected:
  cqdx-delivered client keys on authorization edges (no static-config coverage, couples handshakes
  to poll freshness), TOFU pinning (first contact unverified), a `cnf` claim in `capabilityToken`
  (binds at `hello`, after per-peer state exists).
- **D2 — `src` is routing metadata.** It stays the cheap allow-list/capacity pre-filter before any
  handshake state is allocated, but a peer is established only if the proven keyId equals it.
- **D3 — fail closed, no config opt-out.** No proof means refused.
- **D4 — one outbound predicate.** `peer_may_receive` (status tier, unexpired) is applied in
  `deliver_sends` and `drain_read_stream`, the only two station→client paths. Nothing goes to an
  unauthorized peer, `error` frames included.
- **D5 — greeting on hello.** The `controlState` greeting is sent on a successful `hello`, not on
  establishment.
- **D6 — expiry-aware scopes.** `PeerCtx` holds `PeerAuth { scopes, exp_ms }`; `qsy`/`setSplit`
  use the same `PeerCtx::grants` predicate at the `qsy` tier. `sweep_expired_peer_auth` clears
  expired auth once per loop and logs each peer once. If the expired peer is the controller,
  `expire_peer_auth` also disarms and releases control (fail TX-off, as on controller loss), so an
  armed controller is never left transmitting while the station sends it nothing
  (`controller_capability_expiry_disarms_and_releases_control`).
- **D7 — no unfiltered fan-out.** `MultiPeerSession::broadcast` is replaced by `broadcast_to`,
  where the caller names who may receive.
- **D8 — refusal reasons.** `Poll::PeerRefused` carries a `RefuseReason` (`NotAllowListed`,
  `AtCapacity`, `Handshake`, `IdentityProofMissing`, `IdentityProofInvalid`, `IdentityMismatch`),
  logged at WARN so operators can tell an outdated client from an unlisted one.
- **D9 — proof format.** UTF-8 JSON `{"v":1,"identityPublicKey","idSig"}`, camelCase, at most 1024
  bytes, unknown fields ignored, `v` must be 1. The client reuses its enrollment `idSig`.
- **D10 — dispensa first.** The dispensa question is drafted in the spec; the PR merges only after
  a human files it.

Files touched: `pancetta-agent/src/peer_identity.rs` (new; `verify_client_identity_proof`),
`pancetta-agent/src/noise.rs` (`ResponderHandshake::remote_static`),
`pancetta-agent/src/multi_session.rs` (`bootstrap_peer`, `RefuseReason`, `broadcast_to`),
`pancetta-agent/src/keys.rs` (`key_id_from_identity_public`, `AgentIdentity::from_secret_bytes`),
`pancetta-agent/src/lib.rs`, `pancetta-agent/src/session.rs` (doc warning only: the single-peer
reference does not bind client identity and is not the production path),
`pancetta-agent/tests/pairing_sig_vectors.rs`, and
`pancetta/src/coordinator/station_agent/mod.rs` (`PeerAuth`, `PeerCtx::grants`,
`peer_may_receive`, `sweep_expired_peer_auth`).

Gherkin scenarios and their tests:

- **Scenario 1 — a peer is identified only by the identity it proves in the handshake.**
  `relay_key_claiming_admitted_client_is_refused`,
  `relay_key_with_its_own_proof_under_client_label_is_refused` (`multi_session.rs`), and
  `run_one_session_refuses_relay_keyed_impersonation` (`station_agent/mod.rs`).
- **Scenario 2 — station data reaches a peer only after a valid `hello`.**
  `read_stream_events_reach_only_hello_authorized_peers`,
  `no_frame_reaches_a_peer_until_it_sends_a_valid_hello`, and
  `read_stream_withheld_after_capability_expiry` (`station_agent/mod.rs`).

Rollout: the station enforces both rules on release (the station agent stays default-OFF).
Clients must send the identity proof in msg1 and re-send `hello` with a fresh token before `exp`
(non-TX tokens last at most 900 s). Until panino and cqdx `/rig` ship that, their connections are
refused with `reason=IdentityProofMissing`. **Merge prerequisite:** file the dispensa question from
the spec's "Proposed dispensa question" section.

Coordination with PAN-96: PAN-96 (expiry and revocation of existing peers' authority) should build
on `PeerAuth`, `PeerCtx::grants` and `sweep_expired_peer_auth` rather than add a parallel
mechanism. PAN-95 already makes `qsy`/`setSplit` check expiry. PAN-96 still owns evicting or
de-authorizing established peers when an authorization poll revokes them.

Follow-up, closed: implicit control grabs now require a currently-valid hello capability.
Explicit `takeControl` requires `qsy` or higher (PAN-253, below). Implicit grabs through `txArm`,
`setFrequency`, `setSplit` and TX requests require `qsy` or higher (PAN-283, below), and
`stopCq` requires any scope (PAN-250, below).

## Live authority checks + eviction on revocation (PAN-96, 2026-10-12)

PAN-95 made a peer's hello capability expire at use time. PAN-96 makes the rest of a peer's
authority live too: revoking a client's authorization (or letting its token expire) now stops it
on its current connection, not only the next time it reconnects. Plan:
`thoughts/shared/plans/2026-10-12-PAN-96-revoking-or-expiring-a-remote-clients-authority-should-stop.md`.

Decisions:

- **D1 — per-use checks.** `peer_grants` is now admitted ∧ unexpired ∧ not deny-listed ∧ scope.
  `peer_admitted` reads the live `tx_allow_list` on every call and fails closed on a poisoned lock.
  `qsy`/`setSplit` and the outbound predicate `peer_may_receive` all go through it, so a peer the
  poll task drops is refused and sent nothing from the moment the new list is published, before any
  eviction runs.
- **D2 — a dropped peer may only reduce authority.** At the top of `dispatch_action`, a peer that
  is no longer admitted gets every action refused except `Disarm` and `ReleaseControl`. This runs
  before `controller_gate`, so a revoked peer cannot implicitly grab control either. `Heartbeat` is
  refused too: refusing it can only shorten an arm.
- **D3 — token identity.** `PeerAuth` keeps the hello token's `jti`. Client identity is the
  `PeerCtx` key (the handshake-proven keyId, equal to the token's `clientKeyId`), so no copy is kept.
- **D4 — authorization generation.** `poll_authorizations_loop` bumps a shared
  `authz_generation` counter after publishing the lists, and only when either list's contents
  changed. A failed poll, or one that changes nothing, bumps nothing. Static-config stations never
  bump it, so their session path is unchanged.
- **D5 — reconcile in the session task.** `session_housekeeping` (the end of every loop iteration
  and the PAN-34 malformed-frame path) first runs `reconcile_authorizations`. When the session's
  `authz_generation_seen` lags the counter, it replaces the demux admission set and, for every peer
  the live list no longer holds, drops its Noise transport, removes its `PeerCtx`, and adds its
  hello `jti` to `revoked_jtis`. If an evicted peer held control or the arm, it disarms with
  `authorization-revoked` (a no-op when the poll task already did, so no duplicate audit record),
  releases control and sends the remaining peers the updated `controlState`. The step has no
  `.await`, so no frame from the evicted peer is processed in between. Latency is one `RECV_TICK`
  (200 ms) after the poll publishes.
- **D6 — `MultiPeerSession::replace_allowed`.** Replaces the admission set and returns the evicted
  keyIds. This also resolves the 2026-07-22 auto-populate spec's deferred non-goal: a client
  authorized mid-session can now connect without waiting for the relay session to cycle.
- **D7 — re-authentication.** An evicted client must be re-admitted, run a fresh Noise handshake
  (its old transport keys are gone), and present a token with a new `jti`. The old token is refused
  at `hello` and, through the existing `CapError::Revoked`, at arm.
- **D8 — silent eviction.** No new wire frame, config key, CLI output or `AuditKind`. relay.v1 has
  no kick frame, and an evicted client's unanswered requests and stopped display drive its own
  reconnect. New `agent.control` log lines: "control frame refused — peer is no longer authorized
  on this station", "remote peer evicted — its authorization was revoked; it must be re-authorized
  and reconnect" and "hello capabilityToken was revoked on this station — fetch a fresh token".
  A controller eviction also logs "controller evicted with a live arm — disarming" on `agent.tx`.

Known limits:

- `revoked_jtis` is process-lifetime and best-effort. A StationAgent restart clears it. The token's
  own `exp` still bounds it, and the client also needs re-admission plus a new handshake.
- A revoke followed by a re-authorization inside one poll interval is never observed, so nothing is
  evicted. That is inherent to polling.
- A scope downgrade on an edge that stays admitted takes effect at token expiry (at most 900 s for
  non-TX tokens). The token's IdP-signed scopes stay the authority, and arm is still gated live by
  `tx_arm_allow_list`.

Tests: `expired_hello_capability_cannot_qsy_or_split` (the ticket's
`security_review_expired_hello_still_controls_rig` evidence),
`real_poll_revocation_stops_qsy_split_and_reads` and
`revoking_a_connected_client_evicts_its_live_session` (`station_agent/mod.rs`), and the three
`replace_allowed_*` tests (`multi_session.rs`).

## Dead-man loss needs a fresh signed arm (PAN-97), 2026-10-13

Normative station behaviour for heartbeat timing:

- **Cadence vs. silence limit.** `heartbeatIntervalSec` (validated to [5,15] s) is how often the
  client *sends*. The station's silence limit is the fixed `HEARTBEAT_TIMEOUT_MS` = 30 s for every
  accepted cadence; it is not derived from the cadence. The verified cadence and the signed
  `armedUntil` are carried on `VerifiedArmGrant`, alongside the capability and enablement
  horizons added by PAN-105. The effective lifetime and cadence are recorded in the arm audit
  (`armed ttl_ms=… heartbeat_interval_sec=… heartbeat_timeout_ms=30000`). Changing the limit, or
  tying it to the cadence, is a dispensa contract question, not a local tweak.
- **Expiry is terminal.** Once 30 s pass without an accepted heartbeat, or the arm's lifetime ends,
  the arm is gone. `ArmState::heartbeat` runs the same expiry transition as `tick` *before* any
  `armJti`/`seq` check, so a heartbeat at or after the deadline (`>=`) cannot refresh anything, even
  on the same still-connected session. The only way back is a newly signed, previously unseen
  `txArm` grant (`seen_jtis` still refuses the consumed one). Dead-man expiry removes arm authority
  only; the Noise peer, the controller slot and `seen_jtis` stay.
- **Independent sweep.** `run_one_session` calls `ArmState::tick` on every receive-loop iteration,
  before acting on the received frame (valid, malformed or idle), and broadcasts the existing
  `controlState` (`transmitArmed:false`) on a real transition. The display drain is capped at 64
  items per iteration so a busy read stream cannot hold the sweep off. The TX worker's key-time
  check stays independent of both.
- **Two clocks.** Local liveness (silence, the arm's maximum lifetime) is measured on the monotonic
  clock, so a wall-clock step cannot stretch it. Signed authority deadlines are checked against wall
  time. PAN-105 bounds acceptance by the raw TTL, the verified effective TTL and remaining authority
  at acceptance, so neither delayed acceptance nor rollback can enlarge the verified lifetime. Production gates take their `ArmTime`
  sample after acquiring the arm lock. A monotonic sample earlier than a stored instant denies.
- **Suspend counts as silence.** `Instant`'s monotonic clock stops while the host sleeps on Linux
  and macOS, so silence and lifetime are also measured on a suspend-aware clock (Linux
  `CLOCK_BOOTTIME`, Apple `CLOCK_MONOTONIC`; elsewhere it follows `Instant`). Either clock reaching
  a limit expires the arm, so an operator silent through a suspend longer than 30 s must re-arm on
  wake. A wall-clock forward step still does not expire liveness; only real elapsed time does. A
  suspend-aware sample earlier than the stored one denies.

## Accepted arms end at the earliest authority expiry (PAN-105), 2026-10-24

The effective TX deadline is `min(armedUntil, capability exp, txEnabledUntil)`.
All three verified absolute horizons travel with the arm. The verifier converts enablement
seconds to milliseconds with checked arithmetic and retains the remaining effective lifetime.
It still rejects a raw arm window exceeding 60 minutes before applying the tighter bound.
At acceptance the elapsed lifetime is the minimum of the raw TTL, that verified effective
lifetime and the time remaining to the earliest absolute deadline. Wall rollback cannot
extend it; both monotonic and suspend-aware clocks enforce the stored elapsed cap.

At the deadline, equality means expired. Every permission read, heartbeat and session sweep
checks the same predicate. The earliest authority source supplies the reason even if several
horizons have passed by the time of observation. Ties prefer capability, then enablement,
then arm. Enabled production tokens require `exp == txEnabledUntil`, so that tie reports
`capability-expired`. Independent enablement expiry reports `tx-enablement-expired`; the arm
window keeps `ttl-expired`. Authority expiry takes precedence over simultaneous heartbeat loss.
The elapsed backstop preserves its limiting source under wall rollback; an independently
shorter raw TTL keeps the arm reason.

Expiry consumes the arm once and broadcasts the existing `controlState` with
`transmitArmed:false`. A pure read before that mutation gives the typed expiry reason;
afterward it gives `not-armed`, while the audit retains `auto-disarm: <source>`.
The controller slot, Noise session and consumed-JTI cache remain. The capability that
originally authorized the arm is distinct from replaceable hello authority. A refreshed
hello or renewed local consent cannot extend the old arm. Recovery requires a fresh signed,
previously unseen arm with current authority. No wire fields or signature inputs change.

Already keyed remote single frames and summed bundles stop through the existing playback
permission poll, approximately every 50 ms. PTT-off precedes confirmed audio flush, audit
and notification delivery; unsuccessful completion waits for the flush acknowledgment.
Permission is denied at the exact boundary, but physical unkeying also depends on device
and transport scheduling. Session receive polling is bounded at 200 ms and is independent
of the worker gate. Local-origin playback does not consult remote arm authority.

## Relay session IO is bounded (PAN-102), 2026-10-14

Normative station behaviour for the station agent's relay connection:

- **Every relay wait has a deadline.** The constants live in
  `pancetta/src/coordinator/station_agent/net.rs` (`RelayTimeouts::default()`):
  `RELAY_CONNECT_TIMEOUT` = 15 s bounds dial + TLS + WebSocket upgrade; `RELAY_HELLO_TIMEOUT` =
  10 s bounds the wait for the relay's opening `hello` after the upgrade; `RELAY_SEND_TIMEOUT` =
  5 s bounds a send's wait for room in the 64-slot outbound queue; `RELAY_WRITE_TIMEOUT` = 10 s
  bounds one frame's socket write + flush. Each is shorter than the 30 s dead-man window
  (`HEARTBEAT_TIMEOUT_MS`), and a test asserts it. The adapter's `block_in_place` waits cannot be
  cancelled, so every one of them carries one of these deadlines; that bound is what keeps the
  session task cancellable.
- **The `hello` deadline is the authentication deadline.** `MultiPeerSession::authenticate` takes
  it explicitly. A relay that completes the upgrade but sends no `hello` in time fails the
  session with `SessionError::Timeout("awaiting hello")`.
- **Reader and writer progress independently.** The adapter's socket pump runs its reader and
  writer as two concurrent futures, so inbound frames (a `txDisarm`, a relay `presence: down`)
  keep reaching the session loop while an outbound write is stuck.
- **A transport failure ends the session.** A write that cannot finish within the write deadline
  closes the connection; a send that cannot enqueue within the send deadline aborts it at once.
  Inbound frames still buffered when the outbound side fails are discarded, not delivered, so a
  queued heartbeat or TX request cannot act after the connection has failed; a read-side close or
  socket error is reported after the frames that preceded it, which are still delivered.
- **The session loop yields every tick.** `run_one_session` awaits `yield_now` once per
  `RECV_TICK` (200 ms) and ends the session when the component shutdown flag is set, so an
  `abort()` or a requested shutdown takes effect on a quiet authenticated relay without waiting for
  a socket event; the caller then disarms.
  Any relay transport error on a send latches in `MultiPeerSession`: the relay socket is shared by
  every peer, so no later send touches it, nothing received afterwards is acted on, and the next
  poll returns the error. `run_session_loop` then disarms (`disarm_on_loss`) and reconnects with
  the existing 2 s → 60 s backoff. An oversized frame is not a transport failure and stays a
  per-peer skip.
- **Display sends never wait, but display frames share the outbound FIFO.** `drain_read_stream`
  takes display events only while the outbound queue has at least `DISPLAY_FEED_MIN_SEND_CAPACITY`
  = 16 free slots (two fan-outs at `MAX_PEERS`), so a display fan-out never waits and always leaves
  at least `MAX_PEERS` free slots, enough for one control fan-out. Under congestion the events stay
  in the broadcast ring, which drops the oldest. A larger control batch (an `Arm` that implicitly
  grabs control sends two `controlState` fan-outs) waits for display frames to drain: each send
  past the free slots can wait up to the send deadline, and a timeout ends the session. Control
  frames are not prioritised: the queue is one FIFO, so a control frame can sit behind up to
  `RELAY_QUEUE_DEPTH - DISPLAY_FEED_MIN_SEND_CAPACITY + MAX_PEERS` = 56 queued display frames plus
  the one being written. The write deadline bounds each of those writes, not their sum: a relay
  that takes just under 10 s per frame delays that control frame by up to about 57 × 10 s. Frames
  are encrypted before they are queued and each peer's Noise transport uses implicit nonces, so a
  peer's queued frames cannot be reordered or dropped. The spec's rule that control frames are
  never queued behind the lossy read stream
  (`docs/superpowers/specs/2026-07-20-concurrent-multi-client-station-agent-design.md`) holds for
  the broadcast ring, which control frames never enter, not for the relay socket's queue.
- **Constants, not config.** The deadlines are not configuration keys. There is no idle-read
  timeout for a relay that authenticates and then goes quiet, and no deadline on `ready` after
  `auth`; adding relay keepalive or changing `ready` timing changes relay.v1 behaviour and is a
  `dispensa` question first.

## Local gateway authentication (PAN-99), 2026-10-13

The [design spec](../superpowers/specs/2026-10-13-local-gateway-authentication-design.md)
defines admission for the read-only local gateway. It leaves the relay-connected
station agent, display-feed translation and TUI behavior unchanged.

| Decision | Required behavior |
|----------|-------------------|
| D1 | The first text frame must be a `hello` with `gatewayToken` within 5 seconds. Subscribe and send station data only after authentication. |
| D2 | An enabled gateway requires a configured secret of at least 32 characters, without whitespace or control characters. |
| D3 | Compare token bytes with `subtle::ConstantTimeEq`. |
| D4 | A present Origin must match the explicit allow-list, ignoring ASCII case. Reject `null`. Native clients without Origin still authenticate. |
| D5 | Parse an IP-literal socket address. A non-loopback IP requires `allow_network_exposure = true`. |
| D6 | Validate enabled sections at config load and again at component start; invalid runtime config leaves the listener unstarted. |
| D7 | Authentication failure closes with 1008 and `authentication required`; log only a fixed local reason. |
| D8 | Cap inbound frames and messages at 64 KiB. |
| D9 | TLS remains deferred. Network-exposed `ws://` requires the explicit acknowledgement and logs a warning. |
| D10 | Keep protocol version 1 and omit `gatewayToken` when absent. File the dispensa proposal before merge. |
| D11 | Commit messages describe the required behavior in generic terms. |
| D12 | Bind the parsed address and log the real `listener.local_addr()`. |

Implementation is in `pancetta/src/coordinator/remote_gateway/{auth.rs,mod.rs}`,
with component tests in `pancetta/src/coordinator/mod.rs`, the optional wire field
in `pancetta-protocol/src/session.rs`, config validation and redaction in
`pancetta-config/src/network.rs`, the merge guardrail in `pancetta-config/src/lib.rs`,
and regenerated `pancetta-config/defaults.toml`. `pancetta/Cargo.toml` and
`Cargo.lock` make the existing `subtle` dependency direct. The config reference,
changelog and AGENTS.md record the operator requirements and invariant.

| Scenario | Regression tests |
|----------|------------------|
| No credential, no station data | `client_without_credential_gets_no_welcome`, `hello_without_token_is_closed_without_welcome`, `hello_with_wrong_token_is_closed_without_welcome`, `non_hello_first_frame_is_closed_without_welcome`, `oversized_first_message_is_rejected_without_welcome`; `auth::tests::*` |
| Browser admission | `untrusted_browser_origin_is_refused_before_upgrade`, `null_origin_is_refused_before_upgrade`, `allowed_browser_origin_with_token_gets_welcome` |
| Authenticated view | `authenticated_client_gets_welcome_then_events`, `welcome_snapshot_reflects_initial_state` |
| Bind opt-in and validation | `remote_gateway_non_loopback_bind_requires_explicit_opt_in`, `remote_gateway_loopback_bind_needs_no_opt_in`, `remote_gateway_bind_addr_must_be_ip_and_port`, `remote_gateway_allowed_origins_must_be_bare_origins`, `network_validation_covers_remote_gateway`, `remote_gateway_disabled_is_not_validated` |
| Component backstop | `remote_gateway_does_not_bind_non_loopback_without_opt_in`, `remote_gateway_binds_on_loopback_with_auth_token`, `remote_gateway_does_not_bind_without_auth_token` |
| Secret handling | `remote_gateway_enabled_requires_auth_token`, `credential_debug_is_redacted`, `hello_debug_redacts_gateway_token` |
| Config merge | `merge_with_carries_over_every_opt_in_integration`, `merge_with_carries_every_field` |
| Wire compatibility | `hello_without_gateway_token_serializes_unchanged`, `hello_missing_gateway_token_key_deserializes_none`, `hello_gateway_token_round_trips_camel_case`, `frames_roundtrip`, `frame_shapes_match_schema` |

On upgrade, enabled gateways need `auth_token` or startup fails with the named
fix. Panino's `?gateway=` transport must send `hello.gatewayToken` first; browser
dev-server Origins must also be configured. Production relay transport is
unaffected. Token and bind changes require restart. There is no data migration.

Merge prerequisite: file the dispensa question in the design spec's
`Proposed dispensa question` section before merging. Panino's `?gateway=` mode
cannot connect until it sends `hello.gatewayToken`.

## Bounded local-gateway connections (PAN-612), 2026-12-26

The local gateway was served with `axum::serve`, which builds hyper's connection
builder with no timer, so hyper drops its default header read timeout. A peer
that sent nothing held its socket forever, there was no cap on accepted sockets,
and a write to a client that stopped reading had no deadline. With
`allow_network_exposure = true` any reachable host could exhaust the station
process's file descriptors before a token or Origin check ran.
`pancetta/src/coordinator/remote_gateway/serve.rs` now serves the router itself.

| Decision | Required behavior |
|----------|-------------------|
| D1 | Hold at most 16 TCP connections (`MAX_CONNECTIONS`), authenticated or not. An accepted socket without a free `Semaphore` permit is dropped at once with no bytes sent. The cap is global, with no per-address share: a peer that keeps 16 sockets open can refuse a legitimate client until their deadlines close them. Per-address admission is out of scope; the trade is a bounded process. |
| D2 | The permit lives in the IO wrapper (`PermitIo`) around the `TcpStream`, not in the connection task. hyper's upgradeable connection completes at a WebSocket upgrade and hands the socket to axum, so a task-held permit is released while the WebSocket stays open. |
| D3 | Serve with `hyper::server::conn::http1::Builder`, a `TokioTimer` and `header_read_timeout` 5 s (`HEADER_READ_TIMEOUT`), with upgrades. The `auto` builder sniffs for an HTTP/2 preface with no timer running and cannot close a peer that sends nothing. The gateway's WebSocket upgrade is HTTP/1.1 only. The whole HTTP phase has the same 5 s deadline: a connection that has not upgraded by then is dropped, so a peer cannot hold a slot by sending a cheap request (a 403 or 404) on a keep-alive connection before each header deadline. Turning keep-alive off instead breaks the upgrade. |
| D4 | Bound both sends to an authenticated client, the Welcome and each event, at 30 s (`SEND_TIMEOUT`) without write progress. The deadline runs from the last time the socket accepted bytes, which `PermitIo` stamps in a `WriteProgress` handed to the handler as a request extension, not from the start of the send. A client already stalled when an event comes due is dropped at once; a send the socket keeps taking bytes for is not cut off. The send is polled before the deadline, so a healthy client idle for longer than 30 s still takes its next event. On the deadline the client is dropped without a Close frame, which would block on the same socket. Progress stops only once the kernel's buffers are full, so a slow peer on a low-rate feed is not dropped. A ping/pong keepalive is a deliberate non-goal. |
| D4a | The policy Close after a failed hello gets only what is left of the 5 s hello deadline. Past it (no hello in time) it is tried once and skipped if the socket cannot take it at once, so an unauthenticated socket lasts at most the 5 s header deadline plus the 5 s hello deadline. |
| D5 | The limits are constants carried in `GatewayLimits`, not configuration keys. Tests shorten them the way they shorten `hello_timeout`. |
| D6 | The serving task keeps its supervisor contract. It returns `Ok(())` only when the shutdown flag is set. Connection-level accept errors retry at once; anything else, EMFILE included, is logged and retried after 1 s, as axum does. On shutdown, pre-upgrade connections are asked to finish gracefully, and the loop returns only after they have, as `axum::serve`'s graceful shutdown did. Each is bounded by the 5 s HTTP-phase deadline. The coordinator's shutdown join still gives the gateway task 1 s and then aborts it, as it did with `axum::serve`. Upgraded WebSockets are not waited for, as before. |
| D7 | Refusals log the first one and then at most one counted line per 60 s, with no station data. |
| D8 | No new invariant. I8 holds: nothing reaches a peer before an authenticated hello, and an over-cap peer gets no bytes at all. I4 holds: no bus send changed. No wire change, so nothing goes to dispensa. |

Production and tests serve through the one `serve_gateway` function. The
startup log line names the cap. `docs/CONFIG.md` states the three limits.

| Scenario | Regression tests |
|----------|------------------|
| Silent or half-sent request closed | `silent_and_partial_tcp_peers_are_closed_within_the_header_read_timeout` |
| Repeated cheap requests cannot hold a slot | `repeated_cheap_requests_cannot_hold_a_connection_past_the_deadline` |
| Over-cap connection refused, others served, slot freed | `connection_beyond_the_cap_is_refused_and_existing_clients_keep_receiving` |
| Stalled reader dropped, slot freed | `stalled_reader_is_dropped_and_its_slot_freed` |
| Already stalled reader dropped when the next event is due; an idle healthy client is kept | `already_stalled_reader_is_dropped_when_the_next_event_is_due` |
| Failed-hello Close stays within the hello deadline | `unauthenticated_peer_that_stopped_reading_is_gone_by_the_hello_deadline` |
| Documented numbers | `production_limits_match_the_documented_values` |
| Supervisor contract | `serve_gateway_returns_after_the_shutdown_flag_is_set`, `serve_gateway_waits_for_http_connections_before_returning`, `accept_error_classification_matches_axum` |

All are in `pancetta/src/coordinator/remote_gateway/tests/connection_limits_tests.rs`.

## PAN-134: authorize PTT and audio after the bus lock wait

`MessageBus::send_message_if` waits for the channel table's read lock, calls a
synchronous authorization predicate, then enqueues with `try_send`. No await
separates the predicate from enqueue. Both single-TX and multi-TX use it for
PTT-on and audio output. Since PAN-202, PTT-on uses
`MessageBus::send_rig_command_if` instead, with the same predicate, no table
lock and no await; audio output still uses `send_message_if` (see
tx-scheduling.md, PAN-202). A disarm or control transfer during the table-lock wait
is therefore observed before either message can reach its consumer.

The predicate must be a leaf with no bus calls, awaits, or blocking work beyond
a short arm-state probe. Lock order is `channels` then `ArmState`; callers must
never acquire the bus while holding a lock the predicate takes. The shared
private enqueue helper preserves plain-send delivery semantics, counters, and
logging. `Denied` runs the existing cleanup: clear the local PTT flag, unwind
pivot tombstones, report each unaired frame, and emit denial signals. Audio
rejection also sends PTT-off first because PTT is already asserted at that stage.

The planning phase refuted converting the table to `std::sync::RwLock` alone.
Its probe C held a writer for 80 ms and disarmed at 20 ms; the pre-lock check
still authorized the later enqueue. The recorded result was
`probe_c_std_conversion_still_leaves_gap ... ok`, with the assertion
`std conversion leaves the gap open under contention`. Blocking a worker thread
instead of suspending a task leaves the same stale check before the wait.

This change closes the await gap. Another core can still change `ArmState`
after the predicate releases its guard and before `try_send` commits. There is
no wall-clock bound on that instruction-level interval; full cross-thread
atomicity would require holding the arm guard across enqueue. The existing
mid-TX poll remains the backstop.

Following round 9's log-ordering requirement, `TxFrameLogged` is emitted only
on `Enqueued`. Denied or dropped audio no longer appears as an aired frame in
Band Activity. Concurrent bundle items retain a shared timestamp. PAN-135
confirms the PTT-off and audio-flush sends at these unwinds; see below. Tune,
config, and wire formats are unchanged.

## PAN-135: confirm PTT-off and the disarm audio flush before proceeding

`MessageBus` has four delivery tiers. `send_message` stays best-effort
(PAN-38): a dropped delivery still returns `Ok(())`. `send_message_checked`
and `send_message_retrying` confirm enqueue; a `DeliveryAck` carried inside
the message confirms the consumer applied it.

PAN-185 added the fourth, `send_message_durable` with `DurableInbox`. A
message to a destination that reads through its inbox is never silently
dropped: a full channel parks it on a bus-owned FIFO lane the inbox yields
once the channel backlog that preceded it has been read (never overtaken by
traffic refilling a freed slot), and once one message is parked later
durable messages park behind it. A destination with no inbox gets checked
delivery. It adds no
retry, sleep or await beyond the channel table's read lock. Use it for
order-independent, replay-safe corrections whose consumer reads through an
inbox; today that is the TX worker's outcome reports to the Qso and
Autonomous components.

A safety send is handed off once it is enqueued on the same FIFO as
everything it must precede. PTT-off qualifies: Hamlib applies its channel in
order, so a later PTT-on from the TX worker always lands after it. The disarm
audio flush does not: it travels the Audio channel and relay while the next
key travels Hamlib's channel, so it needs the audio thread's acknowledgement.

At every remote-revocation unkey (the four `AbortedByDisarm` arms and the two
Step 7 `SendIfOutcome::Denied` pre-audio rechecks), `PttGuard::release`
retries PTT-off at 5, 20 and
50 ms and stands the guard down and clears `ptt_active` only after an attempt
is enqueued. If every attempt drops, the guard stays armed and its `Drop`
retries on scope exit with the same schedule; Hamlib's 14 s PTT watchdog is
the backstop. A late fallback PTT-off can only cut a later transmission
short, never extend one.

PAN-273 extends this to every TX-worker unkey after a key-down: single-TX and
multi-TX Step 9, tune completion, both clock-step PTT hold guards (PAN-114)
and supersede. Each used to build its own PTT-off, send it with
`send_message` (whose `Err` arm could never fire on a drop) and then
`disarm()` regardless, so a PTT-off dropped on a momentarily full Hamlib
channel left the rig keyed until the watchdog. They now call
`PttGuard::release`. `supersede_and_rekey_or_bundle` and
`supersede_multi_reenqueue` take the caller's `&mut PttGuard` and release
through it, so their callers no longer disarm afterwards. `disarm()` is left
only for frames whose PTT-on was never enqueued (before the key-down send,
or after a `Denied` one). With no Hamlib channel registered (`--replay`, a
build without `pancetta-hamlib`) nothing was keyed, so `release` stands the
guard down without sending and returns `PttRelease::NoRig`
(`MessageBus::has_rig_route`). An armed guard's `Drop` records its retry
task in the coordinator-owned `PendingPttOff`, and `PttGuard::new` waits for
that task before the next TX-worker key-down (Codex P2 on PR #587). So when
a supersede's release is undelivered and the caller re-keys, the old guard's
fallback PTT-off reaches Hamlib's channel before the new PTT-on and cannot
cut the new frame short. The wait is bounded by the 5, 20 and 50 ms retry
schedule and happens before the pre-PTT gates. A PTT-on that does not
construct a `PttGuard` (for example the gain sweep) does not wait for it.

The mid-playback arms send `MessageType::AudioFlush { ack }` in band. The
relay forwards it in order, and the audio thread settles the ack `Applied`
only when the output callback completed the flush within `queue_output`'s
20 ms handshake (the callback discards the ring buffer before it reads
another sample). A handshake that times out, because the callback is
stalled, settles `NotApplied`: that flush is still pending and would clear
whatever is buffered when the callback resumes, including a later frame. The TX
worker waits for the ack before draining or re-enqueuing pending work.
Without one (dropped, not applied, or no reply) it waits until the revoked
waveform's playback end plus 250 ms, never less than 250 ms; shutdown ends
the wait. In `--no-audio`, stub-audio and replay modes nothing acks, so a
mid-playback remote disarm waits out the frame. An output callback that has
not run within the 20 ms handshake counts as stalled, so on a device whose
callback period exceeds 20 ms every mid-playback disarm also waits out the
frame. A callback still stalled when that wait ends leaves the flush
pending, and it can then clear a later frame's audio; PAN-115's TX hard mute
refuses keying only once the output callback has been silent for 2 s.

Rejected: a priority lane (a PTT-off overtaking a still-queued PTT-on of the
same frame would leave the rig keyed); a CAT-level ack for PTT-off (FIFO
hand-off already orders it, and the worker cannot repair a failed CAT call);
changing `send_message` for its other callers; an out-of-band flush channel
(it could clear the buffer before the revoked samples reached it).

Not covered: manual PTT (TUI and remote) does not pass through the TX worker
and is not gated on the flush wait. Since PAN-272, a failed CAT unkey keeps
Hamlib's PTT watchdog armed with its original key-down time, and the watchdog
retries the unkey within a second until the rig confirms it or a later
key-down starts a fresh timer. Non-remote PTT-off sites (clock-step hold, normal
Step 9, supersede, tune completion) keep best-effort delivery. PAN-642 sends the
same confirmed flush after an operator halt during playback, a tune stopped
early and a Step 8 multi-TX supersede that requeues a single frame, waiting at
most 250 ms for the ack; see
[the decision](tx-scheduling.md#a-stopped-transmissions-unplayed-audio-is-flushed-pan-642-2026-12-25).

## PAN-136: bundle items carry their own authorization

A multi-TX bundle is gated by one bundle-level binding (`origin` plus
`remote_client_key_id`). The coalescer folded it once, at coalesce time. The
bundle can then wait up to about 30 s before PTT, and during that wait Step
4b-pivot (`pivot_bundle_items`) can swap a live item's payload for a fresher
`LatestTxIntent` produced under a different authority. `TransmitRequestItem`
had no binding fields, so the pivot discarded the intent's binding, and Step
4b-arm, Step 4d-arm, the mid-TX polls and the audio enqueue all checked the
stale coalesce-time binding. Single-TX Step 4c already carried the binding with
the payload (PR #362 round 4); the bundle arm did not.

Both shapes reproduced through the real TX worker on `e90233a` (temporary
module over `worker_gate_tests::worker_harness`, `qa` intent re-bound to
`client-B`, two-item bundle):

```
$ cargo test -p pancetta --lib pan136_repro_tmp -- --nocapture --test-threads=3
CONTROL-REMOTE: completions=[("SM2LIY K5ARH R-14", false), ("C6AVD K5ARH EM10", false)] ptt_on=false diags=["Remote TX denied (not armed/permitted): multi-TX bundle of 2 items"]
TEXT-PIVOT: completions=[("SM2LIY K5ARH 73", true), ("C6AVD K5ARH EM10", true)] ptt_on=true diags=[]
AUTH-ONLY: completions=[("SM2LIY K5ARH R-14", true), ("C6AVD K5ARH EM10", true)] ptt_on=true diags=[]
$ cargo test -p pancetta --lib pan136_repro_tmp::repro_client_a -- --nocapture
A-TO-B: armed=Some("client-A") completions=[("SM2LIY K5ARH R-14", true), ("C6AVD K5ARH EM10", true)] ptt_on=true diags=[]
```

A `Local` bundle keyed a frame re-bound to an unarmed client (with or without
new text), and client A's bundle aired client B's frame under A's gate. The
same scenarios are now the `bundle_binding_worker_tests` module in
`coordinator/tx.rs`. With Step 4b-rebind disabled, its three reproduction tests
fail and the armed-B and unarmed-control tests pass, as on `main`.

**Decision: thread the binding through `TransmitRequestItem` permanently.**
Each item has `origin` and `remote_client_key_id` (both `#[serde(default)]`, no
`Default` on the struct, so every literal names its binding). Every production
construction site fills in the binding of the request or entry it came from;
only the autonomous sequencer's items are legitimately `Local`. The coalescer
now computes the bundle binding with `coordinator::fold_bundle_identity` over
the items it built, which is its original fold lifted into a shared helper, and
supersede's conflict match became `coordinator::remote_identities_conflict`
with the same truth table.

The research phase had recommended the alternative: keep the item type, read
each item's binding from `latest_tx_intent` after the pivot, and re-fold. It
cannot close the gap, for four reasons:

1. An authorization-only rebind must count as a pivot, so that it plants the
   `pivoted_once` tombstone and Step 0-dup drops the producing request still
   queued behind the frame; otherwise the frame airs again a cycle later (the
   double-PTT class). Detecting the rebind means comparing each item's own
   binding with its intent's. A bundle-level binding manufactures spurious
   pivots: a `Local` item in a `Remote` bundle never matches its own intent.
2. The PAN-75 rollback needs the replaced frame's binding. When a pivot changes
   only the binding, `UnsentAttemptPayload.remote_binding` is the only thing
   that tells the replaced frame from the fresh same-text, same-offset one.
3. Items without an intent (`qso_id: None`, a missing entry, or a poisoned
   `latest_tx_intent` lock) would have no binding to read.
4. Supersede's scalar precedent combines exactly two bindings; a bundle pivot
   handles up to `MAX_RETAINED_TX_STREAMS` items, each with its own.

`pivot_bundle_items` now passes each item's own binding to `tx_pivot_target`,
exactly like Step 4c, so an authorization-only rebind is a bundle pivot
(tombstoned and re-encoded like any other), and the binding is replaced
atomically with the payload. Step 4b-pivot records each replaced frame with
`remote_binding: Some(<the item's binding before the pivot>)`.

**Step 4b-rebind.** Immediately after the pivot, and only when something
pivoted, the bundle arm:

- holds any live item whose new binding conflicts with the bundle's anchor
  (`coordinator::bundle_identity_conflict_mask`). The anchor is the binding
  the bundle was admitted under while a live item still carries it, otherwise
  the first live `Remote` item in bundle order (the coalescer's "keep the first
  remote channel" rule). A peer that re-binds one QSO therefore cannot displace
  frames the arm already admitted. Items are still separable at this point, so
  the hold reuses the per-item drop and re-encode path, with its own diagnostic
  (`holding multi-TX item: its remote binding changed during the pre-PTT wait
  and conflicts with the rest of the bundle: '<text>'`) and the PAN-75 report of
  the replaced frame. The held items' pivots are removed from the tombstone
  list, so their own queued requests get full per-entry admission next cycle;
- re-folds `origin` and `remote_client_key_id` with `fold_bundle_identity` over
  the surviving live items, shadowing the coalesce-time values for every later
  gate, poll, supersede and denial attribution in the arm.

When nothing pivoted the arm is unchanged. Step 4b-arm and Step 4d-arm remain
the authorization; the mask is pure and takes no arm lock.

**Accepted trade-off.** If a `Local` bundle's item is re-bound to an unarmed
client, the re-folded bundle is `Remote` and Step 4b-arm denies the whole
bundle for that slot, audited per item through the existing denial path with
the existing "arm went stale during slot wait" text. This is the same rule as
an arm that goes stale mid-wait: the gate covers the whole summed waveform. The
siblings retry next cycle through keep-call. Per-item arm filtering at Step 4b
would add a second audited denial path inside the worker, and we chose not to.

**Mid-TX refreshes compare per item (Codex P2 on PR #456).** Two bundles can
fold to the same binding while one matching item's binding changed, e.g. a
local takeover of one of two Remote-A QSOs with identical text. Comparing only
the folded scalars, `classify_incoming_during_tx` saw an unchanged overlap and
requeued the refresh, the requeue strip dropped every item as already sent,
and client A's disarm then aborted the old bundle with the entitled local
refresh gone. The classifier (both arms, including the pivot-tombstone and
untracked-duplicate checks) and the requeue strip now also require each
matching in-flight item's own `origin` and `remote_client_key_id` to match,
on top of the bundle-level comparison, so such a refresh supersedes.
`items_abandoned_by_supersede` no longer counts a re-bound same-content item
as carried over, and reports it under its own (old) binding so the PAN-75
rollback reverses the old-authority attempt, not the re-bound one.

**Out of scope.** Otherwise the supersede paths' rollback binding
(`items_abandoned_by_supersede`, `report_abandoned_bundle_item`) still passes
the bundle's binding only when the bundle-level authorization changed; it is
PAN-75 supersede code. There is no
re-pivot at Step 4d: an intent written between Step 4b-pivot and PTT is not
picked up, as on the single-TX path, and the Step 4d-arm predicate re-checks
the re-folded binding. The bundle-level scalars on `MultiTransmitRequest` stay
as the gate binding. No wire, config or dispensa contract changes:
`MessageType` is never serialized and neither type appears in
`pancetta-protocol` or `pancetta-agent`.

## PAN-209: record a split change only once Hamlib has it

The TX band-plan gate resolves the TX dial from the coordinator's shared
split atomic, and split is never polled back from the rig. Every write to
that atomic now goes through `coordinator::forward_split_change`: the remote
`SetSplit` from a verified peer, the TUI `SetSplit`, the split clear on a
manual band change, and the split clear on an autonomous band hop.
`record_split_state` is private to `coordinator/mod.rs` and is called only
from that helper.

The helper sends `RigControlMessage::SetSplit` with `send_message_retrying`
on the PAN-135 schedule (retries at 5, 20 and 50 ms) and stores the new
value only once an attempt is enqueued on Hamlib's channel. Enqueue is
enough for the same reason as PAN-135's PTT-off: Hamlib applies its channel
in order, so a PTT-on that passes the gate after the store lands behind the
`SetSplit`, and from its supersession check through the CAT call Hamlib's
own in-flight count mutes TX.

If every attempt drops, the atomic keeps the split the rig is still on. The
caller echoes that value to the TUI split chip (and, for the band hop, to
the gateway), so an optimistic chip snaps back, and the helper emits an
`Error` diagnostic under `rig.split` saying the change was not delivered and
which TX dial the band check still uses. The retry wait (about 75 ms) is
paid only when the send fails; a healthy change makes one attempt.

Rejected: storing first and rolling back on a drop (during the retry window
the gate would read a split the rig was never sent, the same bug in
transient form), and PAN-19's producer-side in-flight pre-mark (it would
couple the station agent and TUI relay to Hamlib-private bookkeeping, to
close a gap with no await point between the successful enqueue and the
store, no wider than the TX worker's own gate-check-to-PTT-on window).

Accepted (PAN-216): having no await point does not make the enqueue and
the store atomic to the PTT gate. A gate check on another thread that lands
between the successful `try_send` and the store reads the split the rig is
about to leave. A change that moves the TX dial out of band (enabling or
retuning an out-of-band split, or clearing split onto an out-of-band RX
dial) can then pass the gate in two ways:

- The check's PTT-on queues behind the `SetSplit`. This is the TX worker's
  own window, from its band-plan check to the PTT-on enqueue in
  `send_message_if`. That window reaches the same outcome when the check
  lands before the enqueue too, and it is wider: it includes the bus
  table-lock wait, which this gap does not.
- The writer's thread is preempted or otherwise stalled after the enqueue
  for as long as Hamlib takes to dequeue the `SetSplit`, apply it over CAT
  and drop its in-flight count. A check in that interval keys right after
  the rig has switched.

Both are accepted, with no producer-side inhibit. The first widens the TX
worker's existing window only by this gap. The second needs a stall at
least as long as Hamlib's dequeue and CAT round trip.

Rig-side split readback is now covered by PAN-206's poll-loop reconciliation
(see `tx-scheduling.md`). A TUI and a remote `SetSplit` interleaving between
enqueue and store can still leave the atomic on the earlier of the two.

## PAN-139: refuse denied remote close-step opens before mutating the QSO

Round 23 on PR #362 (Codex): round 15's pre-mutation identity-bound permission
check for a brand-new QSO opened directly at a close step covered
`ResponseStep::SeventyThree` only. If a client's queued `answerCaller(rr73)`
was processed after control transferred to another armed client, the TX
worker's arm gate correctly dropped the `FinalConfirmation` frame at key-time
(no unauthorized transmission — availability, not security), but
`respond_to_caller` had already created a `WaitingForConfirmation` QSO and
recorded the never-aired frame as `Sent`. `rearm_manual_calls_at` has no
keep-call concept past RR73 by design (the DX's own next frame drives that
stage), so nothing retried or corrected the phantom — the QSO sat until
`confirmation_timeout` (30 s default; three slots since PAN-631) retired it as `Failed(Timeout)`, a
quietly lost QSO.

The guard now covers both close steps via `step_ladder_rank(step) >= Some(2)`
— the identical predicate FIX B uses for "close step", so a future close-step
addition is covered automatically — and still runs before
`supersede_active_qsos_for` per round 16 (a denied request must not cancel an
ongoing autonomous same-call QSO first). The refusal message names the
requested step instead of hardcoding `SeventyThree`.

Refuse-outright rather than preserve-retryable: the PAN-75 unsent-attempt
ledger is never populated for an opening call (`record_keep_call_attempt`
fires only from the rearm loop and `resend_last_tx`), so "retryable" would
require new unreviewed mechanism; the half-duplex-parity-deferred admission
queue already re-queues a failing entry at the front and retries it on later
terminal-QSO events within its 10-minute `QUEUED_CALL_TTL` (an authorization
denial can legitimately re-arm inside that window), and the immediate path
logs a warning and emits a status line exactly as `SeventyThree` refusals
already do. A later authorized call then opens the QSO fresh.

Scope: `Report`/`ReportAck` opens are deliberately not covered — their states
are rearm-eligible and `frame_reaches_the_air` already refuses to compound a
denial (no further false `Sent`, no stall accounting), so they self-correct
under the manual keep-call watchdog.

## The remote-access audit log is bounded and its failures are visible (PAN-104), 2026-10-18

**Decision.** `pancetta-agent/src/audit.rs` keeps the synchronous writer but
bounds it: the active file and three archives (`.1` newest) are each at most
1 MiB; operator/detail fields are capped at 64/1,024 UTF-8 bytes and each
record at 8,192 bytes; each of the six event kinds has a token bucket (burst
20, refill 10/s), so any T-second window admits at most `120 + 60*T`
ordinary-record attempts. Over-limit events are counted in fixed per-kind
counters and written as `Summary` records (operator `null`) by
`AuditLog::maintain`, which the five-second health monitor runs on the
blocking pool with at most one pass in flight (it skips a busy writer rather
than waiting). Clones share one writer mutex, the buckets, the counters and
the health. Oversized pre-existing files are reset to zero bytes, with a
`discarded_bytes` notice; an incomplete trailing record is trimmed.

`append` returns `Result<AuditAppendOutcome, AuditError>`. Every failure
marks the shared health before returning; the readiness snapshot appends
`Remote audit unavailable; events may be missing` to the degraded summary
(composed per snapshot, never written into `degraded_summary`), and headless
logs it at ERROR, then at most once per 60 s. A failure episode clears only
after maintenance has repaired storage and written every pending count, and
no sooner than five seconds after it began; an ordinary successful append
does not clear it.

**Availability, not an audit gate.** A valid remote arm proceeds while
auditing is failing. `verify_and_arm` publishes the arm before it writes the
record, so refusing on a failed write would briefly expose a live arm and
then retract it; a transactionally audited arm needs its own prepare/commit
design. Audit health is not a `TxMuteCause`, not part of `TxPolicy`, and not
an input to `ArmState::tx_permitted`. Every identity, scope, consent, expiry
and heartbeat check is unchanged.

**Lock and PTT ordering.** Audit I/O never runs under the arm mutex, the
eligibility locks or the PTT path. The eviction, static-revocation and
authorization-poll disarms collect their `ArmEffect`s under the lock, publish
the disarm and eligibility change (and bump the generation), then write the
audit records. TX-worker interrupts release PTT before
`emit_disarm_interrupt_signals` writes its `TxDenied` record. Control paths
use `AuditLog::record`, which ignores the outcome because the sink has
already recorded the failure.

**Limits.** There is no hard deadline on a hung filesystem syscall, no
multi-process writer coordination, and no immutable retention. `sync_data`
confirms the record write, not directory renames across power loss.
In-memory counts are lost on a crash.


## PAN-137: a controller change ends the previous controller's QSOs

PR #362's round-7 review found an availability issue. A QSO bound to a
previous controller could no longer pass the identity-bound arm gate, but
still held the station's TX parity and a capacity slot until its watchdog
expired. A new opposite-parity call therefore stayed queued for minutes.

Whenever the station agent's controller becomes `Some(P)` and was not
already P, it owes cleanup for P. This covers explicit `takeControl` and
implicit grabs after release, disconnect or expiry. A same-peer takeover
owes nothing. Arm loss alone, including disarm, heartbeat/TTL expiry,
release, disconnect, authorization eviction and local kill, ends no QSO.
The client can return and resume. Retiring on a denied frame would confuse
these pauses with displacement; waiting for a blocked call would leave
stale QSOs consuming capacity and require fixes in every admission path.

Cleanup covers every band and only QSOs or queued calls with
`remote_origin == true` and `remote_client_key_id == Some(k)` where k differs
from P. Local QSOs, unbound WSJT-X UDP QSOs and P's QSOs stay. The manager
and pending-call queue use the same `bound_to_other_remote_client` predicate.
The parity and capacity gates still count every active QSO regardless of
arm state. A temporarily unarmed QSO must keep its window.

The station agent sends `QsoMessage::RemoteControllerChanged` to the QSO
component. Under the admission lock, the handler first purges other clients'
queued calls, then calls `retire_qsos_bound_to_other_remote_clients`.
Purging first prevents retirement's failure events from promoting an old
client's queued call into a fresh stale QSO. Selection and removal share
one manager write lock, and normal `StateChanged` and `QsoFailed` events
follow after unlocking. Those events purge TX state and promote waiting
calls. A queue-only change also pushes a fresh display snapshot.

Cleanup stays owed until `send_message_checked` confirms enqueue. A newer
controller change replaces an undelivered cleanup. The session loop retries
every tick, and `TxRequest` flushes before forwarding an intent. If that
flush fails, the request receives the existing station-agent error event
asking the client to retry. A full inbox could otherwise drain between the
failed cleanup and the intent send, allowing the intent to overtake it.
One sender and FIFO delivery preserve the order once enqueue succeeds.
The retry does not sleep in the session loop; heartbeats remain serviceable.
Teardown does not erase cleanup already owed by a displacement.

Retirement uses `ControlTransferred`, displayed as "remote control passed
to another client" in the status line and Recent-QSOs panel, in gray. It
uses the existing failure-backoff behavior. TX authorization gates stay
unchanged and continue to deny displaced clients while cleanup is pending.

Taking over and repeating the previous client's exact call now starts a
fresh QSO after retirement. The new client can use `answerCaller` with a
`step` to select the exchange rung. Automatically inheriting the old QSO
would let its arm authorize transmissions it never requested. A QSO already
rebound to P before retirement is kept; other repeat/rebind paths still work.

This changes no wire schema, config key, CLI or persisted schema, and needs
no dispensa proposal. Remote clients observe removal through the existing
active-QSO snapshot. The retry error uses an existing event type.

## PAN-138: re-check remote TX permission under the lock that charges the resend

The existing-QSO keep-call path in `respond_to_cq_with` and the idempotent
reply, recently completed re-key (FIX B), and ladder-advance paths in
`respond_to_caller` now check remote permission under the same `qsos` write
guard that rebinds identity and charges or advances the QSO. There is no
`.await` between the check and the mutation. This follows
`rearm_manual_calls_at`'s existing pattern. A denial leaves identity, call
count, pacing timestamp and exchange state unchanged and emits no frame or
completion event.

`resend_existing_if_permitted` owns the guarded resend. Its bookkeeping
helper, `charge_resend_locked`, is also used by the local TUI's
`resend_last_tx`; that API keeps its behavior. The permission predicate
remains `!remote_origin || remote_tx_permitted(key)`, so local actions do not
depend on a remote arm. The TX worker remains the final authority at key
time.

`respond_to_caller_with_outcome` returns a `ManualCallOutcome` alongside the
QSO id. The original `respond_to_caller` and `respond_to_cq_with` signatures
remain wrappers, so existing callers need no changes. The Grid route uses
the private `respond_to_cq_with_outcome` to preserve the outcome.
`emitted_frame()` means a `MessageToSend` event was emitted, not that RF
transmission succeeded.

`maybe_auto_resend_73` retains its early permission check as a fast path and
uses the engine outcome for the authoritative result. Every non-emitting
result, including an engine error, restores the previous `resends` and
`last_resend_at` and shows no "Re-sending 73" status. Both refusal paths use
`roll_back_auto_73_commit`, which only restores the entry with the same
`qso_id` and this attempt's `last_resend_at` stamp. A replacement completion
or a newer commit is left alone. The existing active-QSO skip still keeps
its charge to bound retries while the live exchange handles the station.

Two authorization windows remain outside this change. The guard orders the
check against other `qsos` holders, not against `ArmState`: the predicate
releases the arm mutex before the mutation, and a grant can also expire on
the clock, so the check is a point-in-time read. A disarm after the
engine's guarded check but before key time still makes the TX worker drop
the frame. Holding the arm mutex across the mutation would not change that,
because the frame keys seconds later, in its own slot. PAN-75 compensates
charged resends on active QSOs, but completed-QSO auto-73 attempts need a
separate pending-attempt marker to distinguish them from an operator's
same-text re-key before compensation can be extended. A ladder advance that
passed the check records no PAN-75 attempt, so a dropped frame leaves the
advanced state in place. An advance to 73 records the completion and emits
`QsoCompleted` before key time, so the contact stays logged even if the TX
worker then drops the 73. A brand-new close-step open still checks
permission before awaited supersede and insert operations. Closing that
window requires supersede and insert under one guard. PAN-280 (below) closed
the logged-after-drop limit, the completed-QSO auto-73 marker and the
close-step guard, and PAN-275 closed the auto-73 grace-window budget reset;
the remaining limits are recorded in [known gaps](2026-07-development-phases-and-gaps.md).

No wire, config or persisted-schema changes are involved. The outcome type
is internal to the unpublished workspace crates, so no dispensa proposal is
needed.

## Explicit takeover needs qsy scope (PAN-253, 2026-11-01)

A station-agent viewer whose verified hello granted only `status` could send
`takeControl`, displace the current controller, disarm it and retire its
QSOs. dispensa Q-0080 (approved 2026-10-31) says status-only access must not
reach that. `dispatch_action` now refuses `TakeControl` unless
`peer_grants(ctx, peer, "qsy", now)` holds: admitted, unexpired, not
revoked, and scoped `qsy` or `tx`. `qsy` is the lowest tier that controls
the rig, so a tuning operator can still hold control without TX permission.
Taking control still never arms the new controller.

The check runs before the displacement test, so a refused takeover changes
nothing: the controller keeps control and its arm, no PAN-137 cleanup is
owed, and no frame is sent. It logs a `warn!` like the QSY and split scope
refusals. `controller_gate` is not consulted first because it can mutate
ownership. No wire, schema or config change was needed.

Disarm and ReleaseControl keep their existing rules. Implicit grabs were
left alone here; PAN-250 (`StopCq`, any live hello) and PAN-283 (Arm, QSY,
split and TX requests, `qsy` or higher, below) later put a hello check ahead
of them. The local WebSocket gateway does not dispatch `takeControl` and is
unchanged.

## Implicit grabs need a qsy hello (PAN-283, 2026-11-08)

With the controller slot empty, `controller_gate` makes the sender
controller and owes the PAN-137 cleanup that retires other remote clients'
QSOs. `Arm`, `Qsy`, `SetSplit` and `TxRequest` reached that gate before any
capability check: `Qsy` and `SetSplit` checked `qsy` only after the grab, and
`Arm` and `TxRequest` never checked the hello. A peer with no hello, an
expired or revoked one, or a status-only one could therefore take control,
send every other peer a `controlState`, retire other remote operators' QSOs
and, through `callStation`, open a remote-origin QSO. A peer with no hello
and a valid arm grant could even end up armed and controller while the
station could send it nothing. TX itself stayed arm-gated, so the harm was
control-plane disruption.

`dispatch_action` now calls `refuse_without_control_capability` as the first
statement of the `Arm`, `Qsy`, `SetSplit`, `TxRequest` and `TakeControl`
arms. It requires `peer_grants(ctx, peer, "qsy", now)`: admitted, unexpired,
not revoked, scoped `qsy` or `tx`. `qsy` matches PAN-253's lowest
control-capable tier; `tx` was not required because a client may hello with a
short-lived non-TX token and arm with a separate TX-enabled one. All three
wire TX requests (`callStation`, `answerCaller`, `startCq`) share the
`TxRequest` arm. For `Qsy` and `SetSplit` the check also runs ahead of the
PAN-252 activity refusal, so a peer without the tier learns nothing about rig
or QSO activity, and the late scope check after the gate is gone.

A refusal changes nothing: no frame, no controller change, no owed cleanup,
no QSO or rig message, no arm. It logs `warn!` on `agent.control` naming the
verb and the missing `qsy` capability. `txArm` and TX-request refusals are
also audited `TxDenied` (`arm refused: ...` and `txRequest refused: ...
(callStation W1XYZ)`). No `error` frame is sent: the PAN-95 outbound gate
withholds every frame from a peer without a live `status` hello, and a
status-only peer is refused silently exactly as `takeControl` refuses it.
Two error frames a status-only peer used to get are therefore gone:
`another client holds control — takeControl first` (it could not act on it,
since `takeControl` needs `qsy`) and `setFrequency refused — the rig is
transmitting`. A peer with a `qsy` or `tx` hello sees no change.

`stopCq` keeps PAN-250's rule: any live hello, so a status-only peer can still
stop CQ and, with the slot empty, grab control through it. `Heartbeat`,
`Disarm`, `ReleaseControl` and `Hello` are unchanged. No wire, schema or
config change was needed.

## PAN-250: remote stopCq stops calling CQ

Before 2026-11-01 the station agent accepted a controller's `stopCq`, logged
it and did nothing, so a remote operator who pressed Stop CQ kept
transmitting. The agent now forwards the same station-wide
`QsoMessage::StopCq` that the TUI `s` key and WSJT-X `HaltTx` send. It cancels
every un-answered `CallingCq` QSO, including a local `c` CQ, because the
operator was told the station stopped and stopping TX is the safe direction.
Answered exchanges still finish. The controller gate (implicit grab, refusal
of a non-controller) is unchanged for a peer with a live hello.

Because the stop can end a local CQ, it re-checks the peer's authority like
every other action. `dispatch_action` refuses `StopCq` unless
`peer_grants(ctx, peer, "status", now)` holds: admitted, unexpired, not
revoked, any scope. Stopping needs no control tier, so a status-only viewer
that holds control can still stop. The check runs before the controller gate,
so a peer with no hello, or an expired or revoked one, grabs no control, owes
no PAN-137 cleanup and is sent nothing. This narrows the closing note of the
PAN-253 section: an implicit grab through `StopCq` now needs that live hello.

The client learns of the stop from the QSO engine's next `activeQsos`
snapshot. That snapshot is published only after the CQ has left
`active_tx_qsos`, so it reports the cancellation itself and the TX worker
already refuses the CQ's next frame at key time. No `status` acknowledgement
is sent at enqueue time. If the QSO inbox refuses the stop, the requesting
peer gets `error {component: "stationAgent", message: "stop CQ not
delivered; retry stopCq"}`.

The stop never waits on an owed PAN-137 controller-change cleanup. The agent
flushes the cleanup first, which keeps it ahead of the stop when both fit,
and then sends the stop whether or not the flush succeeded. Both messages
reduce TX, so their order does not matter. A frame already on the air
finishes, as with the local `s` key; `Disarm` remains the immediate TX-off
control. No wire, protocol or config change is involved.

## PAN-252: a remote QSY never retunes a keyed rig or moves a station-run QSO

Every station-agent peer arrives over the cloud relay and has no local trust.
The TUI and WSJT-X command paths remain unchanged. Before controller or scope
checks, `Qsy` and `SetSplit` refuse when the rig is keyed, then when any
active QSO has no `metadata.remote_client_key_id`. That QSO check covers local,
autonomous and WSJT-X bridge QSOs, including CallingCq. A cloud-bound QSO
does not block an unkeyed QSY. Autonomous enabled but idle does not block it.

Keyed means the TX worker's `ptt_active` is set, or the bus `gain_tx_gate`
holds a key-down reservation. `tx::send_ptt_command` sets that reservation for
every PTT-on path, including manual PTT and tune with no QSO, as soon as the
key-down is enqueued. Hamlib clears it when the rig acknowledges a bus PTT-off
or a PTT watchdog forced-off (PAN-634), and a receive-gain restore clears it
after reading PTT off. The bounds:

- An acknowledged unkey keeps the reservation while a key-down is queued behind
  it (PAN-651), so the check sees that key-down before Hamlib takes it.
- A PTT-off that fails holds the reservation until the PTT watchdog's retry
  succeeds (PAN-634). Only an unkey forced by Hamlib teardown or a new
  generation's startup PTT-off still leaves it set. Remote QSY then stays
  refused until the next acknowledged PTT-off.
- PTT keyed outside pancetta (front-panel MOX, a foot switch, VOX, another CAT
  client) is not detected.

Each refusal logs on `agent.control` and sends only the requesting peer a
`ServerEvent::Error` with component `stationAgent`. It neither grabs control
nor creates QSO cleanup work, changes the split atomic, echoes split status,
or writes an audit event. The messages are:

- `setFrequency refused — the rig is transmitting`
- `setFrequency refused — the station is running a local or autonomous QSO`
- `setSplit refused — the rig is transmitting`
- `setSplit refused — the station is running a local or autonomous QSO`

The activity check applies to both VFOs because VFO B can carry TX in split
operation. It borrows the QSO-manager watch afresh and clones the manager before
awaiting, so a QSO-component restart publishes the replacement to the guard.
An unpublished manager means there is no QSO block; PTT still blocks.

The Hamlib command loop also discards only StationAgent-sourced SetFrequency
while `ptt_active || ptt_on_since.is_some()`, covering manual PTT and a command
queued before key-down. It retires any matching producer mark without marking
the command applied or pending. Local frequency commands keep their behavior.
SetSplit deliberately has no Hamlib drop. Once forwarded, its atomic reflects
the accepted command, and dropping it later could make the band-plan gate read
a split the rig never applied. The dispatch-time guard covers split changes,
including while a manual key-down is held. A key-down that starts after the
guard passes, while dispatch is still awaiting, is not re-checked.

No new wire shape is introduced. Replace the Error response with commandAck
when that contract exists; this ticket does not wait for it.

## PAN-613: a remote retune names a usable dial, at most 2 then 1 per 3 s

A remote `setFrequency` or `setSplit` runs these checks in order: admitted peer, live qsy-scoped hello (PAN-283), usable dial, idle rig and no station-run QSO (I41), per-peer allowance, then controller gate. A refusal before the controller gate changes no controller or rig state and sends one `stationAgent` error event to that peer. A peer without a live hello receives no frame.

The dial must be a positive whole number of hertz inside `[rig.frequency.limits]`, inclusive. When `rig.frequency.band_plan.edge_warnings` is enabled, `setSplit` with `enabled = true` also requires its TX dial inside the configured amateur band plan. `enabled = false` ignores `txFrequencyHz` and forwards zero to clear split. The configured limits and band plan are captured at station-agent start, since frequency config changes require a restart.

The errors are `setFrequency refused — frequency <hz> Hz is outside this station's tunable range (<min>-<max> Hz)`, `setFrequency refused — frequency <hz> Hz is not a whole number of hertz`, `setSplit refused — TX frequency <hz> Hz is outside this station's tunable range (<min>-<max> Hz)`, `setSplit refused — TX frequency <hz> Hz is not a whole number of hertz`, and `setSplit refused — TX frequency <hz> Hz is outside the configured amateur band plan`. A fast request gets `<command> refused — rate limited, retry in <n> s`, where the wait rounds up to seconds.

One GCRA allowance per verified client keyId lives in `ArmContext`. Both commands share two immediate retunes, then one every three seconds. The allowance survives a relay reconnect while the key is admitted. Authorization refresh and relay reconnect remove allowances for keys no longer on the admission list. Invalid, activity-refused and rate-limited requests spend no allowance. The first rate refusal in a run logs at warn, and later refusals log at debug.

A rig may still reject an in-range split frequency after dispatch. Hamlib currently attempts to enable split even when its frequency write fails. That rig-side sequence needs a separate fix.

## PAN-280: log a completion when its closing 73 airs

- `respond_to_caller_with_outcome`'s brand-new QSO path runs the remote
  permission check, the supersede of same-call active QSOs and the insert
  under one `qsos` write guard. The supersede is split into
  `supersede_active_locked` (mutates under the caller's guard) and
  `emit_superseded` (announces after it drops, in the old order). The guard's
  only await is `qsos_by_callsign`, taken in the existing `qsos` then
  `qsos_by_callsign` order. A clock-based arm expiry right after the check is
  caught by the TX worker at key time, and the deferral below then retires
  the open as `Failed{CloseNotAired}` with nothing logged.
- `ManualCallOutcome::{Opened, Resent, Advanced}` carry the emitted frame's
  `TxAttemptId`, and `QsoMessage::TxFrameSent` carries the aired frame's
  attempt id (the pivot target's after a pivot).
- Each `RecentManualCompletion` keeps `pending_resends`, one marker per
  auto-73 resend it charged and whose TX outcome has not arrived. A
  `TxFrameNotSent` for a marked attempt refunds one unit of `resends` and
  restores `last_resend_at` only while it still holds that resend's stamp. A
  `TxFrameSent` for it keeps the charge. An operator FIX B re-key is never
  marked, so its report never touches the auto-73 budget.
- A completion that queues a closing frame (open at the close, ladder
  advance to 73, our 73 answering the DX's RR73) keeps the tentative
  `Completed` state but holds its `QsoCompleted` in a pending record keyed by
  QSO id. The record's attempt set is the closing frame's id plus each FIX B
  re-key charged while it is pending. `TxFrameSent` for any of them emits the
  held event once, with the payload built at queue time (`TIME_OFF` stays the
  queue time). `TxFrameNotSent` for the last one, or no outcome within
  `max(6 slots, 30 s)`, reverts it: an advanced QSO goes back to its pre-73
  state, reports and `Sent` record, and is exempt from every timeout for one
  `COMPLETED_QSO_REWORK_GRACE` only when `admit_new_qso` still admits its latched
  TX parity against the side other active QSOs use. Otherwise it retires like
  an open at the close as `Failed{CloseNotAired}`, emits `QsoFailed`, and logs
  nothing (PAN-392). An id-less not-sent report
  never reverts (PAN-75); an id-less aired report commits only on a text,
  offset and binding match after the queue time. Completions with no closing
  frame (the DX's bare 73, a Hound on the Fox's RR73) still log at once.
- The coordinator keeps a completed QSO's key TX-live from the `Completed`
  state change, not from `QsoCompleted`, and its 45 s grace purge acts only if
  the key's generation is unchanged, so a reopened, failed or re-completed QSO
  keeps the key it needs. A reopened QSO shows `73 to <call> was not sent; QSO
  not logged, still open`.
- PAN-391: `bar_pending_completion_reopens` runs before the active-QSO walk
  in `CancelAllQsos` and `BandChanged`. The supervisor QSO-drop path calls
  `fail_active_qsos_and_bar_pending_closes`, which bars in-scope pending
  closes and removes in-scope active QSOs under one `qsos` write guard. A
  close is held under that guard too, so a QSO that reaches its close while
  the drop runs is either barred or failed, never skipped by both passes.
  After a QSO-engine crash the bar acts on the stashed pre-restart manager,
  and the restarted engine's fresh manager never receives that close's TX
  report, so the close neither logs nor reopens. A
  pending close is already `Completed`, so the walk skips it. Barring makes
  an unsent or expired 73 retire as `Failed{CloseNotAired}` instead of
  reopening after teardown. Cancelling the pending QSO would lose the log
  entry if its 73 did air; a barred close still logs when `TxFrameSent` arrives.

## Rig API schema conformance (PAN-379)

`pancetta-protocol/tests/fixtures/rig-api.v1.schema.json` is a verbatim copy of
`contracts/rig/rig-api.v1.schema.json` from dispensa commit
`875fd00d0bdb64b410fb8d41a4c15e6769b5bb6a`, whose `x-status` starts with v1.5
and also carries the later additive v1.6 text (PAN-535). The previous source
was `869efaa7d565dcb15f81b4003643bd3da53012ca` (v1.4, PAN-379). On a contract bump,
re-vendor the upstream bytes, update the source revision, the version assertion
and `VENDORED_SCHEMA_SHA256` in `rig_api_conformance.rs`, and run `cargo test
--locked -p pancetta-protocol --test rig_api_conformance`. Fill
`NOT_YET_IMPLEMENTED_EVENTS`, `NOT_YET_IMPLEMENTED_COMMANDS` and
`NOT_YET_EMITTED_PROPERTIES` from the drift errors the suite then prints, never
from a contract summary; the suite fails on an entry it does not need. The
sha256 pin (PAN-535) makes any other edit to the fixture fail, and
`check_schema` asserts `format` keywords such as `date-time`. The existing
Workspace Tests CI lane runs this suite, including for a change to the vendored
schema alone.

## rig-api v1.5 qsoLogged (PAN-530)

The QSO upload subscriber and outbox worker send a live `qsoLogged` event for
each enabled destination: `clublog`, `qrz`, `eqsl`, `cqdx`, or `lotw`. The event
carries the same string `qsoId` as `activeQsos`, plus `destination`, `state`,
nullable `remoteId`, and a UTC `at` timestamp. A contact with no enabled upload
destination sends no event. These events are absent from the Welcome snapshot;
a client that connects later does not receive past events. They use the existing
display feed for authenticated local-gateway clients and relay peers with a
valid `status` capability. `--replay` starts neither the feed nor the outbox.

| Station result | Wire state | `remoteId` | Station action |
|---|---|---|---|
| Upload scheduled | `queued` | `null` | Send the record |
| Temporary failure or queue-save delay | `queued` | `null` | Retry with the outbox backoff |
| Service accepted | `uploaded` | cqdx receipt ID, otherwise `null` | No more attempts |
| Service already has the contact | `duplicate` | cqdx receipt ID, otherwise `null` | No more attempts |
| Record rejected or login rejected | `held` | `null` | Retry on the next station start |
| Queue full, queue closed, or record cannot be built | `held` | `null` | No automatic retry; contact remains in `qsos.adi` |

The event follows the same PAN-344 status writes as the TUI: pending maps to
`queued`; accepted maps to `uploaded` or `duplicate`; rejected and failed map
to `held`; unknown sends nothing. Local failures use `held` because no upload
is scheduled. This is dispensa Q-0096 option 2: there is no console retry
command. Record-held entries and login-held destination lanes are released
only when a new station worker starts.

`remoteId` is always serialized, including as `null`; only a cqdx acceptance
receipt supplies a string. The timestamp is recorded when the state changes.
One event is sent per state change for a `(qsoId, destination)` pair. The
coordinator keeps the most recent 1,000 pairs in oldest-first eviction order,
including across a QSO-component restart. The subscriber sends its initial
`queued` state before enqueueing; the worker sends later changes in recorded
order. Releasing held entries at startup sends nothing until a new delivery
result exists. Delivery is live and may drop under the display feed's existing
bounds. The feed is additive to the TUI and does not change TUI messages.
No `qsoLifecycle` capability is advertised here; console controls and
`qsoEnded` is described below (PAN-534).

PAN-535 vendored dispensa's rig-api v1.5 schema at `875fd00`. Every
`qsoLogged` state (`queued`, `uploaded`, `duplicate`, `held`), with `remoteId`
as a string and as `null`, is validated against the `qsoLogged` member, the
`serverEvent` union and `serverFrame`, with `date-time` formats asserted. This
change implements an existing contract and makes no dispensa proposal.

## rig-api v1.5 qsoEnded (PAN-534)

The QSO coordinator sends one live `qsoEnded` after each terminal `QsoEvent`.
A completed event follows the aired closing frame and logged contact (I32).
The event is sent to the display feed for authenticated local-gateway clients
and `status` relay peers. It is absent from Welcome, so a client that was away
misses it; `activeQsos` remains authoritative. No new config key is needed.

| Station end | Wire outcome | Wire reason | `qsoLogged` |
|---|---|---|---|
| Completed and logged | `completed` | `null` | Per enabled destination |
| `Timeout` | `timedOut` | `Timeout` | None |
| `UserCancelled`, `Superseded`, `ControlTransferred` | `aborted` | Variant name | None |
| Every other `QsoFailureReason` | `failed` | Variant name | None |

The reason is always serialized as a string or null. For tuple variants only
the Rust variant name is sent, without its payload. `theirCallsign` falls back
to `?` if no partner was identified. The handler stamps `at` in UTC.

The station does not advertise `qsoLifecycle` yet. The cqdx console consumes
`qsoEnded` without a capability check, while dispensa DSP-29 records an /app
client that drops a greeting `controlState` carrying `capabilities`. Revisit
advertisement after that client constraint clears or dispensa records the
capability's complete obligations.

## Two trust roots (PAN-362)

Decision (Tony, 2026-11-07): keep zero-touch admission under cqdx
auto-populate and document what it roots. C12, a later change, is meant to
make station-local admission cheap; until it lands the residual below
stands.

Auto-populate has no switch of its own. It runs when `[network.cqdx]` has
`enabled = true` and a non-empty `token` and the station agent is enabled,
has `relay_url` and `pairing_api_url` set, and is paired (`has_relay_config`
and `cqdx_will_poll`, `station_agent/mod.rs`), and pancetta is not running
with `--replay`, which never starts the station agent.

| Question | Static mode | cqdx auto-populate |
|---|---|---|
| Who may connect | `tx_allow_list` | `tx_allow_list` until the first successful poll, then cqdx authorization edges for this agent, delegated guests included, replacing the set on each successful poll |
| Is the peer who it claims | msg1 proof of its own keys (PAN-95) | same |
| What scope (`status`, `qsy`, `tx`) | hello token signed by the cqdx IdP key pinned at pairing | same |
| Who may arm | `localTrust ∩ tx_allow_list` | `localTrust ∩ owner edges` |
| What an arm needs | a signature that verifies against `clients/<keyId>.pub`, a TX-enabled token, `remote_tx_enabled` | same |

- TX is rooted on the station. `verify_and_arm` needs the keyId in the arm
  set and a device key from `<key_dir>/clients/<keyId>.pub`, which only
  `pancetta trust-client` writes (PAN-309). cqdx can withhold TX by dropping
  an owner edge but cannot grant it. The owner/delegate split is
  cloud-asserted, so TX safety rests on the `.pub` file, not on `delegatedBy`.
- Admission and non-TX control are rooted in cqdx under auto-populate. cqdx
  decides who connects and signs the token that sets scope. The station adds
  the identity proof, the per-action admission re-check (PAN-96), the PAN-252
  refusals while keyed or while a station-run QSO is active, and the PAN-118
  band-plan gate on every PTT-on. In static mode cqdx still signs scope but
  cannot add a peer.
- Cloud mode has no station-local admission veto. Removing a key from
  `tx_allow_list` evicts it at once only if the static list held it, and
  the next successful poll re-admits an edge cqdx still returns. The local
  levers that hold are `enabled = false` in `[network.station_agent]` (all
  station-agent remote access, applied live; the local gateway is a
  separate channel), `remote_tx_enabled = false` and
  `pancetta untrust-client` (TX only), and the TUI disarm. Turning
  `[network.cqdx]` off or clearing its token is not a live reload for the
  station agent: the poll keeps running until a restart. Cloud revocation
  takes up to one poll interval plus two request times (default 45 s,
  minimum 10 s; each request is bounded by the 30 s client timeout, and a
  response cqdx built just before the revocation can still be in flight), a
  failed poll keeps the last good set, and a scope downgrade lands at token
  expiry (at most 900 s for non-TX tokens).

Residual, accepted: whoever can add an authorization edge for this station
on cqdx, a compromised cqdx included, can connect a key it holds, receive
the display feed, `qsy` or `setSplit` an idle rig, `stopCq`, and
`takeControl` from the operator's own remote client, which disarms that
client and ends its QSOs (PAN-137). While `remote_tx_enabled` is on, a
controller it holds can also send `txRequest`, which queues QSOs that
cannot transmit without an arm. It cannot arm TX without a device key
the operator trusted on the station. This replaces the relay-rooted Medium
finding of `docs/security-review-remote-rig-2026-07-02.md`; see its PAN-362
status update.

Evidence: `cqdx_enabled_seeds_tx_arm_allow_list_empty_regardless_of_static_list`,
`tx_arm_set_is_local_trust_intersect_owner_edges`,
`poll_authorizations_loop_keeps_last_known_good_on_failure`,
`real_poll_revocation_stops_qsy_split_and_reads` and
`take_control_disarms_previous_controllers_arm`
(`pancetta/src/coordinator/station_agent/tests/tests.rs`), and
`unlisted_peer_is_refused_without_state` (`pancetta-agent/src/multi_session.rs`).
PAN-362 changed documentation, comments and two warning strings only.

## WSJT-X decode ingest (PAN-381), 2026-11

With `[network.wsjtx_udp] accept_decodes = true`, a same-host WSJT-X's live
Decode(2) datagrams show in Band Activity and DX Hunter tagged `EXT` and are
scored like pancetta's own. The listener is
`pancetta/src/coordinator/wsjtx_udp/ingest.rs`.

- **Display only (D1).** An external decode is a `RelayedDecode` with
  `origin: DecodeOrigin::WsjtxUdp { mode }` sent on a clone of
  `ft8_to_tui_tx`, never on the message bus. The QSO engine and the
  autonomous operator read no decode provenance and can key transmit, so
  keeping external decodes off the bus is what makes "never triggers a
  transmission on its own" structural. The TUI relay's
  `decoded_view_for_relay` scores them with the same `PriorityScorer`.
  Feeding the autonomous scorer, pounce, alerts, PSKReporter, the remote
  gateway or the WSJT-X re-emit is out of scope. Operator actions are gated
  by dial (PAN-435, PAN-443): Space and Callers Enter on an external decode
  refuse with a status line unless WSJT-X's dial is within 10 Hz of
  pancetta's dial, its mode matches, and the rig readback is not a band
  change. Pancetta never retunes. The rule and its reasons are in
  `docs/DECISIONS/tui.md`, "WSJT-X decodes are matched by dial (PAN-443,
  2026-11)".
- **A separate receive-only loopback socket (D2).** The listener binds
  `decode_listen` (default `127.0.0.1:2238`, away from GridTracker's 2237)
  and never sends a datagram. Validation refuses a non-loopback address,
  port 0, or an address equal to a parseable `destination`. The start path
  refuses an unparseable or non-loopback address again even when validation
  was bypassed. The per-datagram loopback source check is defence in depth,
  as in PAN-312.
- **Independent of `enabled` (D3).** `enabled` keeps meaning "pancetta
  broadcasts as a WSJT-X-role app". An operator using WSJT-X as the modem
  may not want that broadcast, so `accept_decodes` stands alone.
- **Dial from Status, never guessed (D4).** The listener parses Status(1)
  through its Mode field and keeps the last non-zero dial per sender Id, at
  most 8 Ids with the least recently updated evicted first. A decode from an
  Id with no dial is dropped and counted; a zero dial or a Close forgets the
  Id. There is no fallback to pancetta's own dial or to 14.074 MHz, because
  either would mis-band every decode on a station without CAT.
- **Only live, confident FT8/FT4 decodes (D5).** `New = true`,
  `OffAir = false`, `LowConfidence = false`, mode glyph `~` (FT8, 15 s
  slots) or `+` (FT4, 7.5 s slots). Slot parity comes from the wire `Time`
  field, rounded to the nearest slot start, because WSJT-X writes an FT4
  slot start such as 12:00:07.5 at whole-second resolution. Datagrams
  carrying pancetta's own `instance_id` are dropped as echo. Range checks:
  SNR -60..=60, finite `|DT| <= 30`, DF up to 6000 Hz, `Time` below one day.
- **Native constructor and sanitizing (D6).** The text is built with
  `DecodedMessage::from_ft8lib` and cleaned by the native
  `sanitize_decoded_message`. An implausible sender call (free text) keeps
  its text but loses its from-call, to-call and grid, so it shows in Band
  Activity and creates no DX Hunter row.
- **Flood bounds (D7).** `try_send` only, because the native decoder sends
  on the same channel with a blocking `send`. At most 250 accepted decodes
  per fixed 15 s window; the budget is taken before `try_send`, so a decode
  dropped as display queue full still uses it. One summary diagnostic per
  60 s, only for operator-actionable drops (non-loopback, malformed, before
  Status, over budget, display queue full); Info when the only reason is
  "before Status", Warn otherwise.
- **Headless and replay start nothing (D12).** In headless mode the only
  consumer of `ft8_to_tui_tx` is a debug drain; in `--replay` live WSJT-X
  traffic would mix with replayed decodes. Each case logs one line and
  binds nothing. Both keys are restart-required.
- **TUI tags.** `DecodedMessageView.external` drives Band Activity's `EXT `
  Msg prefix. DX Hunter gains `SpotSource::External` (`EXT`) and
  `ExternalNetwork` (`EX+N`); a native decode upgrades them to `RX`/`RX+N`,
  and an external decode never downgrades `RX`/`RX+N` or changes that row's
  fields. Both paint with the `external` theme token, except that Band
  Activity's prefix on a row directed at us takes that row's directed style.
  DX Hunter's Src column keeps its position, so on a narrow panel `EXT` is
  hidden like `RX` and `NET`; Band Activity's `EXT` shows at every width.
  The Callers panel does not tag external callers.

Live qualification against a real WSJT-X is pending.
