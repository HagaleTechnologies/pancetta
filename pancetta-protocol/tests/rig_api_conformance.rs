//! Dispensa source: HagaleTechnologies/dispensa, contracts/rig/rig-api.v1.schema.json
//! at 875fd00d0bdb64b410fb8d41a4c15e6769b5bb6a, imported 2026-12-24 by PAN-535.
//! x-status first line: "v1.5 AMENDED 2026-11-13 (Q-0081, ADR-0019, DSP-14; ...)". The same
//! file also carries the later additive v1.6 text (audioSignal PROPOSED, stationHealth).
//! Import: supplied by pancetta commit 7b53d23280715845676f4f9ff7971277c0ca1aa0 on the
//! PAN-535 branch, a byte-for-byte copy by a person (PAN-598, option B); not compared
//! against dispensa from the implement container, which cannot read dispensa.
//! Bytes: 36,084, sha256 0c6b46eb50e78044c18243c46fa47da76a872c06e66fff59e42e0833894f7762
//! (`VENDORED_SCHEMA_SHA256`).
//! Previous source: 869efaa7d565dcb15f81b4003643bd3da53012ca (v1.4, PAN-379).
use boon::{Compiler, Schemas};
use pancetta_core::time::UtcTimestamp;
use pancetta_core::{slot::SlotParity, ResponseStep, TxPolicy};
use pancetta_protocol::{
    ClientCommand as C, ClientFrame, DecodedView, DxRow, Hello, PendingCall, Placement,
    PlacementSlice, QsoEndedOutcome, QsoLoggedState, QsoProgress, ServerEvent as E, ServerFrame,
    Spectrum, StateSnapshot, Welcome, PROTOCOL_VERSION,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

const RAW: &str = include_str!("fixtures/rig-api.v1.schema.json");
/// sha256 of `RAW`, lowercase hex. A re-vendor updates it together with the header;
/// any other edit to the fixture fails `vendored_schema_bytes_match_pinned_sha256`.
const VENDORED_SCHEMA_SHA256: &str =
    "0c6b46eb50e78044c18243c46fa47da76a872c06e66fff59e42e0833894f7762";
/// `serverEvent` members of the fixture that pancetta does not emit yet. Fill it from the
/// `missing samples [...]` drift error; `not_yet_implemented_entries_are_each_needed`
/// fails on an entry the suite does not need.
const NOT_YET_IMPLEMENTED_EVENTS: &[&str] = &[
    "audioSignal",
    "commandAck",
    "stationHealth",
    "txHalted",
    "txMeter",
];
/// `clientCommand` members of the fixture that pancetta does not accept yet.
const NOT_YET_IMPLEMENTED_COMMANDS: &[&str] = &[
    "abortQso",
    "audioSignal",
    "emergencyHalt",
    "resendLast",
    "setMode",
];
/// (`serverEvent` member tag, property) pairs that pancetta never emits, at any depth
/// under that member. Fill it from `declared but unemitted [...]` drift errors. An entry
/// never excuses a property the member lists in `required`.
const NOT_YET_EMITTED_PROPERTIES: &[(&str, &str)] = &[
    ("activeQsos", "audioOffsetHz"),
    ("controlState", "capabilities"),
];
fn schema() -> Value {
    serde_json::from_str(RAW).unwrap()
}
fn stamp() -> UtcTimestamp {
    UtcTimestamp::from_ymd_hms(2026, 11, 7, 12, 0, 0).unwrap()
}
fn decoded(slot_parity: Option<SlotParity>) -> DecodedView {
    let full = slot_parity.is_some();
    DecodedView {
        timestamp: stamp(),
        frequency_hz: 14_075_200.0,
        snr: -8,
        delta_time: 0.2,
        delta_freq: 1.0,
        call_sign: full.then(|| "D2UY".into()),
        grid_square: full.then(|| "JI64".into()),
        message: "CQ D2UY JI64".into(),
        slot_parity,
        is_directed_at_us: false,
        worked_before: false,
        needed: true,
        atno: false,
        priority_score: full.then_some(720),
    }
}
fn row(slot_parity: Option<SlotParity>, source: &str) -> DxRow {
    let full = slot_parity.is_some();
    DxRow {
        call_sign: "D2UY".into(),
        grid_square: full.then(|| "JI64".into()),
        frequency_hz: 14_075_200.0,
        mode: "FT8".into(),
        snr: -8,
        distance_km: full.then_some(1234.0),
        bearing: full.then_some(40.0),
        worked_before: false,
        needed: true,
        atno: false,
        priority: 720,
        entity_name: full.then(|| "Angola".into()),
        rarity_tier: full.then(|| "rare".into()),
        audio_offset_hz: full.then_some(1200),
        slot_parity,
        last_seen: stamp(),
        source: source.into(),
    }
}
fn qso(tx_parity: Option<SlotParity>) -> QsoProgress {
    let full = tx_parity.is_some();
    QsoProgress {
        qso_id: "q1".into(),
        their_callsign: "D2UY".into(),
        state: "calling".into(),
        frequency_hz: 14_075_200.0,
        tx_parity,
        ladder_labels: vec!["grid".into()],
        ladder_ours: vec![true],
        ladder_index: 0,
        now_line: "CQ D2UY".into(),
        next_line: "D2UY K1ABC -08".into(),
        last_tx_text: full.then(|| "CQ D2UY".into()),
        last_rx_text: full.then(|| "CQ D2UY".into()),
        report_sent: full.then_some(-8),
        report_received: full.then_some(-10),
        dx_last_activity: full.then(|| "now".into()),
        started_at: stamp(),
    }
}
fn pending(dx_parity: Option<SlotParity>) -> PendingCall {
    PendingCall {
        callsign: "D2UY".into(),
        dx_parity,
        waited_secs: 15,
    }
}
fn events() -> Vec<E> {
    vec![
        E::QsoLogged {
            qso_id: "q1".into(),
            destination: "cqdx".into(),
            state: QsoLoggedState::Queued,
            remote_id: None,
            at: stamp(),
        },
        E::QsoLogged {
            qso_id: "q1".into(),
            destination: "cqdx".into(),
            state: QsoLoggedState::Uploaded,
            remote_id: Some("qso-8842".into()),
            at: stamp(),
        },
        E::QsoLogged {
            qso_id: "q1".into(),
            destination: "cqdx".into(),
            state: QsoLoggedState::Duplicate,
            remote_id: None,
            at: stamp(),
        },
        E::QsoLogged {
            qso_id: "q1".into(),
            destination: "cqdx".into(),
            state: QsoLoggedState::Held,
            remote_id: None,
            at: stamp(),
        },
        E::QsoEnded {
            qso_id: "q1".into(),
            their_callsign: "D2UY".into(),
            outcome: QsoEndedOutcome::Completed,
            reason: None,
            at: stamp(),
        },
        E::QsoEnded {
            qso_id: "q1".into(),
            their_callsign: "D2UY".into(),
            outcome: QsoEndedOutcome::Aborted,
            reason: Some("UserCancelled".into()),
            at: stamp(),
        },
        E::QsoEnded {
            qso_id: "q1".into(),
            their_callsign: "D2UY".into(),
            outcome: QsoEndedOutcome::Failed,
            reason: Some("ProtocolError".into()),
            at: stamp(),
        },
        E::QsoEnded {
            qso_id: "q1".into(),
            their_callsign: "D2UY".into(),
            outcome: QsoEndedOutcome::TimedOut,
            reason: Some("Timeout".into()),
            at: stamp(),
        },
        E::Decoded {
            decoded: decoded(Some(SlotParity::Even)),
        },
        E::Decoded {
            decoded: decoded(Some(SlotParity::Odd)),
        },
        E::Decoded {
            decoded: decoded(None),
        },
        E::DxHunter {
            rows: vec![
                row(Some(SlotParity::Odd), "local"),
                row(None, "network"),
                row(Some(SlotParity::Even), "both"),
            ],
        },
        E::ActiveQsos {
            qsos: vec![
                qso(Some(SlotParity::Even)),
                qso(Some(SlotParity::Odd)),
                qso(None),
            ],
            pending: vec![
                pending(Some(SlotParity::Odd)),
                pending(Some(SlotParity::Even)),
                pending(None),
            ],
        },
        E::Frequency {
            vfo: 0,
            frequency_hz: 14_074_000,
        },
        E::Split { tx_hz: 14_075_000 },
        E::Mode { mode: "FT8".into() },
        E::Mode { mode: "FT4".into() },
        E::Mode { mode: "FT2".into() },
        E::SignalStrength { db_over_s9: -4 },
        E::Spectrum {
            spectrum: Spectrum {
                bin_start_hz: 14_074_000.0,
                bin_width_hz: 3.125,
                mags_db: vec![-90.0, -80.0],
                seq: 1,
                timestamp: stamp(),
            },
        },
        E::Placement {
            placement: Placement {
                slices: vec![PlacementSlice {
                    offset_hz: 1200.0,
                    score: 0.8,
                    clear_first: true,
                    clear_second: false,
                }],
                openness: vec![1, 3],
                bin_hz: 3.125,
                range: (300.0, 3000.0),
            },
        },
        E::TxStatus { active: true },
        E::TxPolicy {
            policy: TxPolicy::Full,
        },
        E::TxPolicy {
            policy: TxPolicy::RespondOnly,
        },
        E::TxPolicy {
            policy: TxPolicy::Disabled,
        },
        E::ControlState {
            control_held_by_me: true,
            transmit_armed: false,
        },
        E::Status {
            component: "rig".into(),
            status: "ready".into(),
        },
        E::Error {
            component: "rig".into(),
            message: "offline".into(),
        },
    ]
}
fn commands() -> Vec<C> {
    let mut v = vec![
        C::SetFrequency {
            vfo: 0,
            frequency_hz: 14_074_000,
        },
        C::SetSplit {
            enabled: true,
            tx_frequency_hz: 14_075_000,
        },
        C::CallStation {
            callsign: "D2UY".into(),
            frequency_hz: 14_074_000,
            dx_parity: Some(SlotParity::Even),
        },
        C::CallStation {
            callsign: "D2UY".into(),
            frequency_hz: 14_074_000,
            dx_parity: None,
        },
        C::StartCq {
            frequency_offset_hz: 1500.0,
        },
        C::StopCq,
        C::TakeControl,
        C::ReleaseControl,
        C::SetTransmitArmed { armed: true },
    ];
    for step in [
        ResponseStep::Grid,
        ResponseStep::Report,
        ResponseStep::ReportAck,
        ResponseStep::Rr73,
        ResponseStep::SeventyThree,
    ] {
        v.push(C::AnswerCaller {
            callsign: "D2UY".into(),
            frequency_hz: 14_074_000,
            dx_parity: Some(SlotParity::Odd),
            step,
            snr: Some(-8.0),
        });
    }
    v.push(C::AnswerCaller {
        callsign: "D2UY".into(),
        frequency_hz: 14_074_000,
        dx_parity: None,
        step: ResponseStep::Grid,
        snr: None,
    });
    v
}
fn event_tag(e: &E) -> &'static str {
    match e {
        E::Decoded { .. } => "decoded",
        E::QsoLogged { .. } => "qsoLogged",
        E::QsoEnded { .. } => "qsoEnded",
        E::DxHunter { .. } => "dxHunter",
        E::ActiveQsos { .. } => "activeQsos",
        E::Frequency { .. } => "frequency",
        E::Split { .. } => "split",
        E::Mode { .. } => "mode",
        E::SignalStrength { .. } => "signalStrength",
        E::Spectrum { .. } => "spectrum",
        E::Placement { .. } => "placement",
        E::TxStatus { .. } => "txStatus",
        E::TxPolicy { .. } => "txPolicy",
        E::ControlState { .. } => "controlState",
        E::Status { .. } => "status",
        E::Error { .. } => "error",
    }
}
fn command_tag(c: &C) -> &'static str {
    match c {
        C::SetFrequency { .. } => "setFrequency",
        C::SetSplit { .. } => "setSplit",
        C::CallStation { .. } => "callStation",
        C::AnswerCaller { .. } => "answerCaller",
        C::StartCq { .. } => "startCq",
        C::StopCq => "stopCq",
        C::TakeControl => "takeControl",
        C::ReleaseControl => "releaseControl",
        C::SetTransmitArmed { .. } => "setTransmitArmed",
    }
}
fn branches<'a>(
    s: &'a Value,
    family: &str,
    tag_key: &str,
) -> Result<BTreeMap<&'a str, (usize, &'a Value)>, String> {
    let mut out = BTreeMap::new();
    for (position, member) in s
        .pointer(&format!("/$defs/{family}/oneOf"))
        .and_then(Value::as_array)
        .ok_or("missing union")?
        .iter()
        .enumerate()
    {
        let (_, branch) =
            resolve(s, member).map_err(|error| format!("{family}/oneOf/{position}: {error}"))?;
        let properties = branch.get("properties").and_then(Value::as_object);
        let tag = properties
            .and_then(|properties| properties.get(tag_key))
            .and_then(|rule| rule.get("const"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                let constants: BTreeMap<_, _> = properties
                    .into_iter()
                    .flatten()
                    .filter_map(|(key, rule)| Some((key, rule.get("const")?.as_str()?)))
                    .collect();
                format!(
                    "{family}/oneOf/{position}: missing or invalid discriminator field {tag_key:?}; string constant fields {constants:?}"
                )
            })?;
        if out.insert(tag, (position, branch)).is_some() {
            return Err(format!("duplicate discriminator {tag}"));
        }
    }
    Ok(out)
}

fn check_events(s: &Value, samples: &[(String, Value, Value)]) -> Result<(), String> {
    check_schema(
        s,
        "serverEvent",
        "event",
        samples,
        NOT_YET_IMPLEMENTED_EVENTS,
        NOT_YET_EMITTED_PROPERTIES,
    )
}
fn check_commands(s: &Value, samples: &[(String, Value, Value)]) -> Result<(), String> {
    check_schema(
        s,
        "clientCommand",
        "cmd",
        samples,
        NOT_YET_IMPLEMENTED_COMMANDS,
        &[],
    )
}
/// `unimplemented`: fixture members with no samples. `unemitted`: (member tag, property)
/// pairs no sample emits.
fn check_schema(
    s: &Value,
    family: &str,
    tag_key: &str,
    samples: &[(String, Value, Value)],
    unimplemented: &[&str],
    unemitted: &[(&str, &str)],
) -> Result<(), String> {
    let branches = branches(s, family, tag_key)?;
    for tag in unimplemented {
        if !branches.contains_key(tag) {
            return Err(format!(
                "{family}: not-yet-implemented {tag:?} is not in the fixture"
            ));
        }
    }
    for (tag, property) in unemitted {
        if !branches.contains_key(tag) {
            return Err(format!(
                "{family}: not-yet-emitted ({tag:?}, {property:?}) names a member that is not in the fixture"
            ));
        }
    }
    let mut by_tag: BTreeMap<&str, Vec<_>> = BTreeMap::new();
    for (tag, payload, frame) in samples {
        by_tag.entry(tag).or_default().push((payload, frame));
    }
    let sample_tags: BTreeSet<_> = by_tag.keys().copied().collect();
    let expected_tags: BTreeSet<_> = branches
        .keys()
        .copied()
        .filter(|tag| !unimplemented.contains(tag))
        .collect();
    if sample_tags != expected_tags {
        return Err(format!(
            "{family} tag drift: missing samples {:?}; surplus samples {:?}",
            expected_tags.difference(&sample_tags).collect::<Vec<_>>(),
            sample_tags.difference(&expected_tags).collect::<Vec<_>>()
        ));
    }
    let id = s["$id"].as_str().ok_or("missing $id")?;
    let mut compiler = Compiler::new();
    compiler.enable_format_assertions();
    compiler
        .add_resource(id, s.clone())
        .map_err(|e| e.to_string())?;
    let mut schemas = Schemas::new();
    let union = compiler
        .compile(&format!("{id}#/$defs/{family}"), &mut schemas)
        .map_err(|e| e.to_string())?;
    let frame_family = if family == "serverEvent" {
        "serverFrame"
    } else {
        "clientFrame"
    };
    let frame_schema = compiler
        .compile(&format!("{id}#/$defs/{frame_family}"), &mut schemas)
        .map_err(|e| e.to_string())?;
    let mut absorbed = BTreeSet::new();
    for (tag, samples) in by_tag {
        let (position, branch) = branches[tag];
        let branch_schema = compiler
            .compile(
                &format!("{id}#/$defs/{family}/oneOf/{position}"),
                &mut schemas,
            )
            .map_err(|e| e.to_string())?;
        let mut errors = Vec::new();
        let payloads: Vec<_> = samples
            .iter()
            .map(|&(payload, _)| (String::new(), payload))
            .collect();
        let skip: Vec<&str> = unemitted
            .iter()
            .filter(|&&(member, _)| member == tag)
            .map(|&(_, property)| property)
            .collect();
        let mut used = BTreeSet::new();
        compare_shape(s, branch, &payloads, &skip, &mut used, &mut errors);
        absorbed.extend(used.into_iter().map(|property| (tag, property)));
        for (payload, frame) in samples {
            for (name, value, index) in [
                ("branch", payload, branch_schema),
                ("union", payload, union),
                ("frame", frame, frame_schema),
            ] {
                if let Err(e) = schemas.validate(value, index) {
                    errors.push(format!("{name}: {e:#}"));
                }
            }
        }
        if !errors.is_empty() {
            return Err(format!("{tag}: {}", errors.join("; ")));
        }
    }
    for &(tag, property) in unemitted {
        if !absorbed.contains(&(tag, property.to_owned())) {
            return Err(format!(
                "{family}: not-yet-emitted ({tag:?}, {property:?}) is not needed: no sample of that member leaves it unemitted"
            ));
        }
    }
    Ok(())
}
fn resolve<'a>(
    root: &'a Value,
    mut node: &'a Value,
) -> Result<(Option<&'a str>, &'a Value), String> {
    let mut seen = BTreeSet::new();
    let mut location = None;
    while let Some(reference) = node.get("$ref").and_then(Value::as_str) {
        if !seen.insert(reference) {
            return Err(format!("cyclic reference {reference:?}"));
        }
        location = reference.strip_prefix('#');
        node = location
            .and_then(|pointer| root.pointer(pointer))
            .ok_or_else(|| format!("unresolved local JSON Pointer {reference:?}"))?;
    }
    Ok((location, node))
}
// Values at the same schema location share a property set, including array items.
// Keep each instance path for per-object required-field diagnostics. A declared property
// in `unemitted` may stay unemitted at any depth; each one excused goes into `used`.
fn compare_shape(
    root: &Value,
    node: &Value,
    values: &[(String, &Value)],
    unemitted: &[&str],
    used: &mut BTreeSet<String>,
    errors: &mut Vec<String>,
) {
    let Some((path, _)) = values.first() else {
        return;
    };
    let node = match resolve(root, node) {
        Ok((_, node)) => node,
        Err(error) => {
            errors.push(format!("{path}: {error}"));
            return;
        }
    };
    if let Some(props) = node.get("properties").and_then(Value::as_object) {
        let mut objects = values
            .iter()
            .filter_map(|(path, value)| Some((path, value.as_object()?)))
            .peekable();
        let Some(&(first_object_path, _)) = objects.peek() else {
            return;
        };
        let declared: BTreeSet<_> = props.keys().map(String::as_str).collect();
        let mut emitted = BTreeSet::new();
        let mut children: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for (path, object) in objects {
            for required in node
                .get("required")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                if !object.contains_key(required) {
                    errors.push(format!("{path}: missing required {required}"));
                }
            }
            for (key, value) in object {
                emitted.insert(key.as_str());
                if props.contains_key(key) {
                    children
                        .entry(key)
                        .or_default()
                        .push((format!("{path}/{key}"), value));
                }
            }
        }
        let mut missing = Vec::new();
        for property in declared.difference(&emitted) {
            if unemitted.contains(property) {
                used.insert((*property).to_owned());
            } else {
                missing.push(property);
            }
        }
        let extra: Vec<_> = emitted.difference(&declared).collect();
        if !missing.is_empty() || !extra.is_empty() {
            let location = if first_object_path.is_empty() {
                "/"
            } else {
                first_object_path
            };
            errors.push(format!(
                "property set across samples (first object at {location}): declared but unemitted {missing:?}; emitted but undeclared {extra:?}"
            ));
        }
        for (key, values) in children {
            compare_shape(root, &props[key], &values, unemitted, used, errors);
        }
    } else if let Some(items) = node.get("items") {
        let mut elements = Vec::new();
        for (path, value) in values {
            if let Some(array) = value.as_array() {
                for (index, element) in array.iter().enumerate() {
                    elements.push((format!("{path}/{index}"), element));
                }
            }
        }
        compare_shape(root, items, &elements, unemitted, used, errors);
    }
}
fn event_samples() -> Vec<(String, Value, Value)> {
    events()
        .into_iter()
        .map(|e| {
            let tag = event_tag(&e).to_string();
            let payload = serde_json::to_value(&e).unwrap();
            assert_eq!(payload["event"], tag);
            let frame = serde_json::to_value(ServerFrame::event(e.clone())).unwrap();
            assert_eq!(
                serde_json::from_value::<E>(payload.clone()).unwrap(),
                e,
                "{tag}"
            );
            assert_eq!(
                serde_json::from_value::<ServerFrame>(frame.clone()).unwrap(),
                ServerFrame::event(e),
                "{tag} frame"
            );
            (tag, payload, frame)
        })
        .collect()
}
fn command_samples() -> Vec<(String, Value, Value)> {
    commands()
        .into_iter()
        .map(|c| {
            let tag = command_tag(&c).to_string();
            let payload = serde_json::to_value(&c).unwrap();
            assert_eq!(payload["cmd"], tag);
            let frame = serde_json::to_value(ClientFrame::command(c.clone())).unwrap();
            assert_eq!(
                serde_json::from_value::<C>(payload.clone()).unwrap(),
                c,
                "{tag}"
            );
            assert_eq!(
                serde_json::from_value::<ClientFrame>(frame.clone()).unwrap(),
                ClientFrame::command(c),
                "{tag} frame"
            );
            (tag, payload, frame)
        })
        .collect()
}
#[test]
fn vendored_schema_is_v1_5() {
    assert_eq!(
        schema()["x-status"]
            .as_str()
            .unwrap()
            .split_whitespace()
            .next(),
        Some("v1.5")
    );
}
#[test]
fn vendored_schema_bytes_match_pinned_sha256() {
    let digest = Sha256::digest(RAW.as_bytes())
        .iter()
        .fold(String::new(), |mut hex, byte| {
            write!(hex, "{byte:02x}").unwrap();
            hex
        });
    assert_eq!(
        digest, VENDORED_SCHEMA_SHA256,
        "the vendored fixture changed: copy dispensa's bytes verbatim, then update the header and VENDORED_SCHEMA_SHA256"
    );
}
#[test]
fn qso_logged_samples_validate_against_member_union_and_frame() {
    let s = schema();
    let samples: Vec<_> = event_samples()
        .into_iter()
        .filter(|(tag, _, _)| tag == "qsoLogged")
        .collect();
    let states: BTreeSet<_> = samples
        .iter()
        .map(|(_, payload, _)| payload["state"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        states,
        BTreeSet::from(["queued", "uploaded", "duplicate", "held"].map(String::from))
    );
    let remote_ids: BTreeSet<_> = samples
        .iter()
        .map(|(_, payload, _)| match &payload["remoteId"] {
            Value::String(_) => "string",
            Value::Null => "null",
            other => panic!("remoteId must be a string or null, got {other}"),
        })
        .collect();
    assert_eq!(remote_ids, BTreeSet::from(["null", "string"]));
    assert!(!NOT_YET_IMPLEMENTED_EVENTS.contains(&"qsoLogged"));
    let (position, member) = branches(&s, "serverEvent", "event").unwrap()["qsoLogged"];
    let id = s["$id"].as_str().unwrap();
    let mut compiler = Compiler::new();
    compiler.enable_format_assertions();
    compiler.add_resource(id, s.clone()).unwrap();
    let mut schemas = Schemas::new();
    let mut compile = |pointer: &str| {
        compiler
            .compile(&format!("{id}#{pointer}"), &mut schemas)
            .unwrap()
    };
    let member_schema = compile(&format!("/$defs/serverEvent/oneOf/{position}"));
    let union = compile("/$defs/serverEvent");
    let frame_schema = compile("/$defs/serverFrame");
    for (_, payload, frame) in &samples {
        for (name, value, index) in [
            ("member", payload, member_schema),
            ("union", payload, union),
            ("frame", frame, frame_schema),
        ] {
            if let Err(e) = schemas.validate(value, index) {
                panic!("{name} rejected {value}: {e:#}");
            }
        }
    }
    let required = member["required"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .find(|&property| property == "qsoId")
        .expect("the qsoLogged member requires qsoId");
    for (_, payload, frame) in &samples {
        let mut payload = payload.clone();
        assert!(payload.as_object_mut().unwrap().remove(required).is_some());
        let mut frame = frame.clone();
        frame["event"] = payload.clone();
        for (name, value, index) in [
            ("member", &payload, member_schema),
            ("union", &payload, union),
            ("frame", &frame, frame_schema),
        ] {
            assert!(
                schemas.validate(value, index).is_err(),
                "{name} accepted {value} without {required}"
            );
        }
    }
}
#[test]
fn qso_ended_samples_validate_against_member_union_and_frame() {
    let s = schema();
    let samples: Vec<_> = event_samples()
        .into_iter()
        .filter(|(tag, _, _)| tag == "qsoEnded")
        .collect();
    let outcomes: BTreeSet<_> = samples
        .iter()
        .map(|(_, payload, _)| payload["outcome"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        outcomes,
        BTreeSet::from(["completed", "aborted", "failed", "timedOut"].map(String::from))
    );
    let reasons: BTreeSet<_> = samples
        .iter()
        .map(|(_, payload, _)| match &payload["reason"] {
            Value::String(_) => "string",
            Value::Null => "null",
            other => panic!("reason must be a string or null, got {other}"),
        })
        .collect();
    assert_eq!(reasons, BTreeSet::from(["null", "string"]));
    assert!(!NOT_YET_IMPLEMENTED_EVENTS.contains(&"qsoEnded"));
    let (position, member) = branches(&s, "serverEvent", "event").unwrap()["qsoEnded"];
    let id = s["$id"].as_str().unwrap();
    let mut compiler = Compiler::new();
    compiler.enable_format_assertions();
    compiler.add_resource(id, s.clone()).unwrap();
    let mut schemas = Schemas::new();
    let mut compile = |pointer: &str| {
        compiler
            .compile(&format!("{id}#{pointer}"), &mut schemas)
            .unwrap()
    };
    let member_schema = compile(&format!("/$defs/serverEvent/oneOf/{position}"));
    let union = compile("/$defs/serverEvent");
    let frame_schema = compile("/$defs/serverFrame");
    for (_, payload, frame) in &samples {
        for (name, value, index) in [
            ("member", payload, member_schema),
            ("union", payload, union),
            ("frame", frame, frame_schema),
        ] {
            if let Err(e) = schemas.validate(value, index) {
                panic!("{name} rejected {value}: {e:#}");
            }
        }
    }
    let required = member["required"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .find(|&property| property == "qsoId")
        .expect("the qsoEnded member requires qsoId");
    for (_, payload, frame) in &samples {
        let mut payload = payload.clone();
        assert!(payload.as_object_mut().unwrap().remove(required).is_some());
        let mut frame = frame.clone();
        frame["event"] = payload.clone();
        for (name, value, index) in [
            ("member", &payload, member_schema),
            ("union", &payload, union),
            ("frame", &frame, frame_schema),
        ] {
            assert!(
                schemas.validate(value, index).is_err(),
                "{name} accepted {value} without {required}"
            );
        }
    }
    let mut payload = samples[0].1.clone();
    assert!(payload.as_object_mut().unwrap().remove("outcome").is_some());
    let mut frame = samples[0].2.clone();
    frame["event"] = payload.clone();
    for (value, index) in [
        (&payload, member_schema),
        (&payload, union),
        (&frame, frame_schema),
    ] {
        assert!(
            schemas.validate(value, index).is_err(),
            "accepted event without outcome"
        );
    }
}
#[test]
fn not_yet_implemented_entries_are_each_needed() {
    let s = schema();
    let events = event_samples();
    let commands = command_samples();
    let without = |list: &[&'static str], index: usize| {
        let mut list = list.to_vec();
        list.remove(index);
        list
    };
    for (index, tag) in NOT_YET_IMPLEMENTED_EVENTS.iter().enumerate() {
        let error = check_schema(
            &s,
            "serverEvent",
            "event",
            &events,
            &without(NOT_YET_IMPLEMENTED_EVENTS, index),
            NOT_YET_EMITTED_PROPERTIES,
        )
        .unwrap_err();
        assert!(error.contains(&format!("{tag:?}")), "{error}");
    }
    for (index, tag) in NOT_YET_IMPLEMENTED_COMMANDS.iter().enumerate() {
        let error = check_schema(
            &s,
            "clientCommand",
            "cmd",
            &commands,
            &without(NOT_YET_IMPLEMENTED_COMMANDS, index),
            &[],
        )
        .unwrap_err();
        assert!(error.contains(&format!("{tag:?}")), "{error}");
    }
    for (index, (_, property)) in NOT_YET_EMITTED_PROPERTIES.iter().enumerate() {
        let mut unemitted = NOT_YET_EMITTED_PROPERTIES.to_vec();
        unemitted.remove(index);
        let error = check_schema(
            &s,
            "serverEvent",
            "event",
            &events,
            NOT_YET_IMPLEMENTED_EVENTS,
            &unemitted,
        )
        .unwrap_err();
        assert!(error.contains(&format!("{property:?}")), "{error}");
    }
    let check_events_with = |unimplemented: &[&str], unemitted: &[(&str, &str)]| {
        check_schema(
            &s,
            "serverEvent",
            "event",
            &events,
            unimplemented,
            unemitted,
        )
    };
    // A name absent from the fixture fails.
    let mut typo = NOT_YET_IMPLEMENTED_EVENTS.to_vec();
    typo.push("noSuchMember");
    let error = check_events_with(&typo, NOT_YET_EMITTED_PROPERTIES).unwrap_err();
    assert!(
        error.contains("not-yet-implemented \"noSuchMember\" is not in the fixture"),
        "{error}"
    );
    let mut typo = NOT_YET_IMPLEMENTED_COMMANDS.to_vec();
    typo.push("noSuchMember");
    let error = check_schema(&s, "clientCommand", "cmd", &commands, &typo, &[]).unwrap_err();
    assert!(error.contains("\"noSuchMember\""), "{error}");
    let mut typo = NOT_YET_EMITTED_PROPERTIES.to_vec();
    typo.push(("noSuchMember", "capabilities"));
    let error = check_events_with(NOT_YET_IMPLEMENTED_EVENTS, &typo).unwrap_err();
    assert!(error.contains("\"noSuchMember\""), "{error}");
    // Listing a member that has samples fails.
    let mut sampled = NOT_YET_IMPLEMENTED_EVENTS.to_vec();
    sampled.push("decoded");
    let error = check_events_with(&sampled, NOT_YET_EMITTED_PROPERTIES).unwrap_err();
    assert!(error.contains("surplus samples [\"decoded\"]"), "{error}");
    // Listing a property that every sample emits fails.
    let mut emitted = NOT_YET_EMITTED_PROPERTIES.to_vec();
    emitted.push(("frequency", "frequencyHz"));
    let error = check_events_with(NOT_YET_IMPLEMENTED_EVENTS, &emitted).unwrap_err();
    assert!(
        error.contains("(\"frequency\", \"frequencyHz\") is not needed"),
        "{error}"
    );
}
#[test]
fn not_yet_implemented_lists_excuse_only_the_listed_drift() {
    // Stand-ins for contract additions pancetta does not implement yet: a new event
    // member and an optional property on a member pancetta emits.
    let mut s = schema();
    s["$defs"]["serverEvent"]["oneOf"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "type": "object",
            "properties": {"event": {"const": "driftTestEvent"}},
            "required": ["event"],
            "additionalProperties": false
        }));
    let (index, _) = branches(&s, "serverEvent", "event").unwrap()["controlState"];
    branch_mut(&mut s, "serverEvent", index)["properties"]["driftTestProperty"] =
        json!({"type": "array", "items": {"type": "string"}});
    let events = event_samples();
    // Each run adds the stand-in entries to the pinned lists, which excuse the fixture's
    // own not-yet-implemented drift.
    let run = |s: &Value, unimplemented: &[&str], unemitted: &[(&str, &str)]| {
        check_schema(
            s,
            "serverEvent",
            "event",
            &events,
            &[NOT_YET_IMPLEMENTED_EVENTS, unimplemented].concat(),
            &[NOT_YET_EMITTED_PROPERTIES, unemitted].concat(),
        )
    };
    let error = run(&s, &[], &[]).unwrap_err();
    assert!(
        error.contains("missing samples [\"driftTestEvent\"]"),
        "{error}"
    );
    let error = run(&s, &["driftTestEvent"], &[]).unwrap_err();
    assert!(
        error.contains("controlState")
            && error.contains("declared but unemitted [\"driftTestProperty\"]"),
        "{error}"
    );
    run(
        &s,
        &["driftTestEvent"],
        &[("controlState", "driftTestProperty")],
    )
    .unwrap();
    // An entry never excuses a property the member requires.
    branch_mut(&mut s, "serverEvent", index)["required"]
        .as_array_mut()
        .unwrap()
        .push(json!("driftTestProperty"));
    let error = run(
        &s,
        &["driftTestEvent"],
        &[("controlState", "driftTestProperty")],
    )
    .unwrap_err();
    assert!(
        error.contains("missing required driftTestProperty"),
        "{error}"
    );
}
#[test]
fn date_time_formats_are_asserted() {
    let mut events = event_samples();
    let (_, payload, frame) = events
        .iter_mut()
        .find(|(tag, _, _)| tag == "decoded")
        .unwrap();
    payload["decoded"]["timestamp"] = json!("not-a-date");
    frame["event"] = payload.clone();
    let error = check_events(&schema(), &events).unwrap_err();
    assert!(
        error.starts_with("decoded:") && error.contains("date-time"),
        "{error}"
    );
}
#[test]
fn server_events_conform_and_round_trip() {
    check_events(&schema(), &event_samples()).unwrap();
}
#[test]
fn client_commands_conform_and_round_trip() {
    check_commands(&schema(), &command_samples()).unwrap();
}
#[test]
fn handshake_frames_conform_and_round_trip() {
    let s = schema();
    let id = s["$id"].as_str().unwrap();
    let mut c = Compiler::new();
    c.add_resource(id, s.clone()).unwrap();
    let mut schemas = Schemas::new();
    let client = c
        .compile(&format!("{id}#/$defs/clientFrame"), &mut schemas)
        .unwrap();
    let server = c
        .compile(&format!("{id}#/$defs/serverFrame"), &mut schemas)
        .unwrap();
    for token in [None, Some("fake-token".into())] {
        let frame = ClientFrame::hello(Hello {
            protocol_version: PROTOCOL_VERSION,
            client_name: "Panino".into(),
            client_version: "1.0".into(),
            gateway_token: token,
        });
        let v = serde_json::to_value(&frame).unwrap();
        schemas.validate(&v, client).unwrap();
        assert_eq!(serde_json::from_value::<ClientFrame>(v).unwrap(), frame);
    }
    // `StateSnapshot.mode` deserializes to "FT8" when the key is absent and
    // the schema lists it as optional, so neither Boon nor the round trip can
    // see a serializer that drops it. Sample every mode and check the key.
    for mode in ["FT8", "FT4", "FT2"] {
        let frame = ServerFrame::welcome(Welcome {
            protocol_version: PROTOCOL_VERSION,
            server_version: "0.9.6".into(),
            snapshot: StateSnapshot {
                frequency_hz: 14_074_000,
                split_tx_hz: 14_075_000,
                tx_policy: TxPolicy::Full,
                mode: mode.into(),
                dx_hunter: vec![row(Some(SlotParity::Odd), "local")],
                active_qsos: vec![qso(Some(SlotParity::Even))],
                pending_calls: vec![pending(Some(SlotParity::Odd))],
                recent_decodes: vec![decoded(Some(SlotParity::Even))],
            },
        });
        let v = serde_json::to_value(&frame).unwrap();
        schemas.validate(&v, server).unwrap();
        assert_eq!(
            v["welcome"]["snapshot"]["mode"], mode,
            "welcome snapshot must carry `mode` on the wire"
        );
        assert_eq!(serde_json::from_value::<ServerFrame>(v).unwrap(), frame);
    }
}
fn branch_mut<'a>(s: &'a mut Value, family: &str, index: usize) -> &'a mut Value {
    let member = format!("/$defs/{family}/oneOf/{index}");
    let (location, _) = resolve(s, s.pointer(&member).unwrap()).unwrap();
    let target = location.map(str::to_owned).unwrap_or(member);
    s.pointer_mut(&target).unwrap()
}

fn reference_union_member(s: &mut Value, family: &str, key: &str, tag: &str) {
    let (index, _) = branches(s, family, key).unwrap()[tag];
    let member = &mut s["$defs"][family]["oneOf"][index];
    let definition = std::mem::replace(member, json!({"$ref": "#/$defs/driftTestAlias"}));
    s["$defs"]["driftTestAlias"] = json!({"$ref": "#/$defs/driftTestDefinition"});
    s["$defs"]["driftTestDefinition"] = definition;
}

fn rename(s: &mut Value, family: &str, key: &str, tag: &str, old: &str, new: &str, required: bool) {
    let (index, _) = branches(s, family, key).unwrap()[tag];
    let b = branch_mut(s, family, index);
    let props = b["properties"].as_object_mut().unwrap();
    let value = props.remove(old).unwrap();
    props.insert(new.into(), value);
    if required {
        for v in b["required"].as_array_mut().unwrap() {
            if v == old {
                *v = json!(new);
            }
        }
    }
}
#[test]
fn required_field_rename_reports_variant_and_fields() {
    let mut s = schema();
    reference_union_member(&mut s, "serverEvent", "event", "frequency");
    check_events(&s, &event_samples()).unwrap();
    rename(
        &mut s,
        "serverEvent",
        "event",
        "frequency",
        "frequencyHz",
        "freqHz",
        true,
    );
    let e = check_events(&s, &event_samples()).unwrap_err();
    for part in ["frequency", "frequencyHz", "freqHz"] {
        assert!(e.contains(part), "{e}");
    }
}
#[test]
fn optional_field_rename_reports_variant_and_fields() {
    let mut s = schema();
    reference_union_member(&mut s, "clientCommand", "cmd", "callStation");
    check_commands(&s, &command_samples()).unwrap();
    let (index, branch) = branches(&s, "clientCommand", "cmd").unwrap()["callStation"];
    assert!(!branch["required"]
        .as_array()
        .unwrap()
        .contains(&json!("dxParity")));
    rename(
        &mut s,
        "clientCommand",
        "cmd",
        "callStation",
        "dxParity",
        "slotParity",
        false,
    );
    let branch = branch_mut(&mut s, "clientCommand", index);
    branch["additionalProperties"] = json!(true);
    let id = s["$id"].as_str().unwrap();
    let mut compiler = Compiler::new();
    compiler.add_resource(id, s.clone()).unwrap();
    let mut schemas = Schemas::new();
    let index = compiler
        .compile(
            &format!("{id}#/$defs/clientCommand/oneOf/{index}"),
            &mut schemas,
        )
        .unwrap();
    let call = command_samples()
        .into_iter()
        .find(|(tag, _, _)| tag == "callStation")
        .unwrap();
    assert!(
        schemas.validate(&call.1, index).is_ok(),
        "Boon alone must accept an optional rename in an open branch"
    );
    let e = check_commands(&s, &command_samples()).unwrap_err();
    for part in ["callStation", "dxParity", "slotParity"] {
        assert!(e.contains(part), "{e}");
    }
}
#[test]
fn renamed_discriminator_reports_tag_drift() {
    let mut s = schema();
    reference_union_member(&mut s, "serverEvent", "event", "frequency");
    check_events(&s, &event_samples()).unwrap();
    let (index, _) = branches(&s, "serverEvent", "event").unwrap()["frequency"];
    let b = branch_mut(&mut s, "serverEvent", index)
        .pointer_mut("/properties/event/const")
        .unwrap();
    assert_eq!(b, "frequency");
    *b = json!("dialFrequency");
    let e = check_events(&s, &event_samples()).unwrap_err();
    assert!(
        e.contains("frequency") && e.contains("dialFrequency"),
        "{e}"
    );
}

#[test]
fn nested_event_samples_cover_both_parities_and_null() {
    let samples = event_samples();
    for (tag, array, key) in [
        ("decoded", None, "slotParity"),
        ("dxHunter", Some("rows"), "slotParity"),
        ("activeQsos", Some("qsos"), "txParity"),
        ("activeQsos", Some("pending"), "dxParity"),
    ] {
        let parities: BTreeSet<_> = samples
            .iter()
            .filter(|(sample_tag, _, _)| sample_tag == tag)
            .flat_map(|(_, payload, _)| match array {
                Some(array) => payload[array]
                    .as_array()
                    .unwrap()
                    .iter()
                    .collect::<Vec<_>>(),
                None => vec![&payload["decoded"]],
            })
            .map(|dto| dto.get(key).unwrap().as_str())
            .collect();
        assert_eq!(
            parities,
            BTreeSet::from([None, Some("even"), Some("odd")]),
            "{tag} {array:?} {key}"
        );
    }
}

#[test]
fn union_members_can_use_local_references() {
    let mut s = schema();
    reference_union_member(&mut s, "serverEvent", "event", "frequency");
    check_events(&s, &event_samples()).unwrap();
}

#[test]
fn discriminator_field_rename_reports_variant_and_fields() {
    let mut s = schema();
    rename(
        &mut s,
        "serverEvent",
        "event",
        "frequency",
        "event",
        "kind",
        true,
    );
    let error = check_events(&s, &event_samples()).unwrap_err();
    for part in ["\"frequency\"", "\"event\"", "\"kind\""] {
        assert!(error.contains(part), "{error}");
    }
}

#[test]
fn optional_properties_can_be_omitted_from_individual_instances() {
    let s = schema();
    let mut commands = command_samples();
    let (_, payload, frame) = commands
        .iter_mut()
        .find(|(tag, _, _)| tag == "callStation")
        .unwrap();
    assert!(payload
        .as_object_mut()
        .unwrap()
        .remove("dxParity")
        .is_some());
    frame["command"] = payload.clone();
    let command_result = check_commands(&s, &commands);

    let mut events = event_samples();
    let (_, payload, frame) = events
        .iter_mut()
        .find(|(tag, _, _)| tag == "dxHunter")
        .unwrap();
    assert!(payload["rows"][0]
        .as_object_mut()
        .unwrap()
        .remove("slotParity")
        .is_some());
    frame["event"] = payload.clone();
    let event_result = check_events(&s, &events);
    assert!(
        command_result.is_ok() && event_result.is_ok(),
        "{command_result:?}; {event_result:?}"
    );

    let (_, payload, frame) = events
        .iter_mut()
        .find(|(tag, _, _)| tag == "dxHunter")
        .unwrap();
    assert!(payload["rows"][0]
        .as_object_mut()
        .unwrap()
        .remove("callSign")
        .is_some());
    frame["event"] = payload.clone();
    let error = check_events(&s, &events).unwrap_err();
    assert!(
        error.contains("/rows/0: missing required callSign"),
        "{error}"
    );
}
