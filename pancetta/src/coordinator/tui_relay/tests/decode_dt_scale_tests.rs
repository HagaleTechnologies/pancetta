use super::*;
use crate::coordinator::pipeline::{DecodeOrigin, RelayedDecode};
use crate::coordinator::wsjtx_dt::test_support::{backend_decodes, synthesized_ft8_window};
use crate::priority_evaluator::CachedStationLookup;

fn view(
    message: pancetta_ft8::DecodedMessage,
    origin: DecodeOrigin,
    protocol_mode: u8,
) -> pancetta_tui::DecodedMessageView {
    let lookup = CachedStationLookup::new();
    let scorer = pancetta_qso::PriorityScorer::new(
        pancetta_qso::priority::PriorityWeights::default(),
        Box::new(lookup.clone()),
    );
    let mut last_grids = RelayCache::default();
    let mut last_rank_inputs = RelayCache::default();
    decoded_view_for_relay(
        &RelayedDecode {
            message,
            dial_hz: 14_074_000,
            origin,
        },
        &mut RelayDecodeCtx {
            last_grids: &mut last_grids,
            last_rank_inputs: &mut last_rank_inputs,
            station_coords: None,
            lookup: &lookup,
            scorer: &scorer,
            our_callsign: "K5ARH",
            protocol_mode,
        },
    )
}
#[test]
fn punctual_station_shows_zero_on_either_backend() {
    for (_, d) in backend_decodes(&synthesized_ft8_window("CQ DL1ABC JO31", 1450.0, 0.5)) {
        if d.text == "CQ DL1ABC JO31" {
            assert!(view(d, DecodeOrigin::Native, 0).delta_time.abs() <= 0.1);
        }
    }
}
#[test]
fn ft4_native_row_keeps_its_dt() {
    let mut d = pancetta_ft8::DecodedMessage::from_ft8lib("CQ DL1ABC JO31", 1450.0, -5.0, 0);
    d.time_offset = 0.2;
    d.stamp_decode_origin(0);
    assert_eq!(view(d, DecodeOrigin::Native, 1).delta_time, 0.2_f32);
}
#[test]
fn ingested_wsjtx_decode_keeps_its_dt_on_the_native_scale() {
    use crate::coordinator::wsjtx_udp::{
        codec::{OutMsg, Writer},
        ingest::{DecodeIngest, IngestLimits, Ingested},
    };
    use std::{net::SocketAddr, time::Instant};
    let mut ingest = DecodeIngest::new("pancetta", IngestLimits::default());
    let from: SocketAddr = "127.0.0.1:50123".parse().unwrap();
    let now = Instant::now();
    let mut status = Writer::new();
    status.u32(0xadbc_cbda);
    status.u32(2);
    status.u32(1);
    status.utf8("WSJT-X");
    status.u64(14_074_000);
    status.utf8("FT8");
    ingest.accept(&status.into_vec(), from, now);
    let wire = OutMsg::Decode {
        new: true,
        time_ms: 39_435_000,
        snr: -5,
        delta_time: 0.3,
        delta_freq: 1302,
        mode: "~".into(),
        message: "CQ DX JA1ABC PM95".into(),
        low_confidence: false,
        off_air: false,
    }
    .encode("WSJT-X");
    let Ingested::Decode(relayed) = ingest.accept(&wire, from, now) else {
        panic!("decode refused")
    };
    let external = view(relayed.message, relayed.origin, 0);
    assert_eq!(external.delta_time, 0.3_f32);
    assert!(external.external);
    for (_, d) in backend_decodes(&synthesized_ft8_window("CQ DL1ABC JO31", 1450.0, 0.8)) {
        if d.text == "CQ DL1ABC JO31" {
            assert!((view(d, DecodeOrigin::Native, 0).delta_time - 0.3).abs() <= 0.1);
        }
    }
}
