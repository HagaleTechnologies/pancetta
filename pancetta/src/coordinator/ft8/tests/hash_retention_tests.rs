//! PAN-610: the coordinator pins the station callsign and active partners,
//! and the per-window reference sync and the rebuild stay within the
//! learned-callsign bound.

use super::{pin_active_partners, rebuild_decoder_pair, sync_reference_parser_seeds};
use pancetta_ft8::message::LEARNED_CALLSIGN_LIMIT;
use pancetta_ft8::{Ft8Config, Ft8Decoder, Ft8Encoder, Ft8Modulator, Protocol, WINDOW_SAMPLES};
use std::collections::HashSet;

/// Fixed-seed xorshift64 generator of distinct callsigns shaped
/// `[A-Z]{1,2}[0-9][A-Z]{1,3}`, skipping the callsigns the tests name.
fn distinct_callsigns(seed: u64, n: usize) -> Vec<String> {
    let mut state = seed.max(1);
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut seen: HashSet<String> = ["W5AU", "K0ATH", "K1ABC", "VP2V/WE9G"]
        .iter()
        .map(|c| c.to_string())
        .collect();
    let mut out = Vec::with_capacity(n);
    while out.len() < n {
        let mut call = String::new();
        for _ in 0..1 + next() % 2 {
            call.push((b'A' + (next() % 26) as u8) as char);
        }
        call.push((b'0' + (next() % 10) as u8) as char);
        for _ in 0..1 + next() % 3 {
            call.push((b'A' + (next() % 26) as u8) as char);
        }
        if seen.insert(call.clone()) {
            out.push(call);
        }
    }
    out
}

fn pair() -> (Ft8Decoder, Ft8Decoder) {
    (
        Ft8Decoder::new(Ft8Config::default()).unwrap(),
        Ft8Decoder::new(Ft8Config::default()).unwrap(),
    )
}

fn audio(text: &str) -> Vec<f32> {
    let symbols = Ft8Encoder::new().encode_message(text, None).unwrap();
    let mut audio = Ft8Modulator::new_default()
        .unwrap()
        .modulate_symbols(&symbols, 500.0)
        .unwrap();
    audio.resize(WINDOW_SAMPLES, 0.0);
    audio
}

fn native_texts(decoder: &mut Ft8Decoder, audio: &[f32]) -> Vec<String> {
    decoder
        .decode_window(audio)
        .unwrap()
        .into_iter()
        .map(|m| m.text)
        .collect()
}

fn reference_texts(decoder: &Ft8Decoder, audio: &[f32]) -> Vec<String> {
    decoder
        .decode_window_ft8lib_with_context(audio, Protocol::Ft8)
        .into_iter()
        .map(|m| m.text)
        .collect()
}

/// The 12-bit hash bucket, n22 >> 10, as the decoder computes it.
fn hash12(call: &str) -> u32 {
    const CHARSET: &[u8] = b" 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ/";
    let mut n58: u64 = 0;
    let bytes = call.as_bytes();
    for i in 0..11 {
        let j = bytes
            .get(i)
            .and_then(|b| CHARSET.iter().position(|c| c == b))
            .unwrap_or(0);
        n58 = n58 * 38 + j as u64;
    }
    ((((47_055_833_459u64.wrapping_mul(n58)) >> 42) & 0x3F_FFFF) >> 10) as u32
}

fn collider_of(target: &str) -> String {
    let want = hash12(target);
    (b'A'..=b'Z')
        .flat_map(|a| (b'A'..=b'Z').flat_map(move |b| (b'A'..=b'Z').map(move |c| (a, b, c))))
        .map(|(a, b, c)| format!("K0{}{}{}", a as char, b as char, c as char))
        .find(|c| c != target && hash12(c) == want)
        .expect("a 12-bit collider in K0AAA..K0ZZZ")
}

/// AC6: after 200,000 learned callsigns and one decoded window, the native
/// decoder holds exactly the limit and the reference sync copies at most it.
#[test]
fn per_window_reference_sync_copies_at_most_the_limit() {
    let (mut native, mut reference) = pair();
    for call in distinct_callsigns(0x0200_000, 200_000) {
        native.seed_hash_callsign(&call);
    }
    let texts = native_texts(&mut native, &audio("CQ K1ABC FN42"));
    assert!(texts.iter().any(|t| t == "CQ K1ABC FN42"), "{texts:?}");
    let learned = native.learned_callsigns();
    assert_eq!(learned.len(), LEARNED_CALLSIGN_LIMIT);
    assert_eq!(learned.last().map(String::as_str), Some("K1ABC"));

    sync_reference_parser_seeds(&native, &mut reference);
    let copied = reference.learned_callsigns();
    assert!(copied.len() <= LEARNED_CALLSIGN_LIMIT);
    let copied: HashSet<String> = copied.into_iter().collect();
    assert!(learned.iter().all(|c| copied.contains(c)));
}

/// AC8: the rebuilt pair pins the station callsign, so a learned collider
/// does not hide it on either decode path.
#[test]
fn rebuild_pins_station_callsign_over_learned_collider() {
    let (mut native, mut reference) = pair();
    assert_eq!(hash12("K0ATH"), hash12("W5AU"));
    native.seed_hash_callsign("K0ATH");
    rebuild_decoder_pair(&Ft8Config::default(), "W5AU", &mut native, &mut reference).unwrap();
    assert!(native.learned_callsigns().contains(&"K0ATH".to_string()));
    let close = audio("VP2V/WE9G <W5AU> RR73");
    let native_out = native_texts(&mut native, &close);
    assert!(
        native_out.iter().any(|t| t == "VP2V/WE9G <W5AU> RR73"),
        "{native_out:?}"
    );
    let reference_out = reference_texts(&reference, &close);
    assert!(
        reference_out.iter().any(|t| t == "VP2V/WE9G <W5AU> RR73"),
        "{reference_out:?}"
    );
}

/// AC8: when the two learned sets together exceed the limit, the rebuilt
/// pair keeps the native decoder's most recent callsigns.
#[test]
fn rebuild_prefers_native_recency_when_union_exceeds_limit() {
    let (mut native, mut reference) = pair();
    let calls = distinct_callsigns(0x4EB1, LEARNED_CALLSIGN_LIMIT + 10);
    let (native_calls, reference_only) = calls.split_at(LEARNED_CALLSIGN_LIMIT);
    for call in native_calls {
        native.seed_hash_callsign(call);
    }
    for call in reference_only {
        reference.seed_hash_callsign(call);
    }
    rebuild_decoder_pair(&Ft8Config::default(), "W5AU", &mut native, &mut reference).unwrap();
    for decoder in [&native, &reference] {
        let learned = decoder.learned_callsigns();
        assert_eq!(learned.len(), LEARNED_CALLSIGN_LIMIT);
        assert!(reference_only.iter().all(|c| !learned.contains(c)));
        assert_eq!(learned.last().map(String::as_str), Some("W5AU"));
        assert_eq!(
            learned[..LEARNED_CALLSIGN_LIMIT - 1],
            native_calls[1..],
            "the newest 511 native callsigns, in order"
        );
    }
}

/// AC9: partner pins follow the active QSOs, on both decoders.
#[tokio::test]
async fn partner_pins_follow_active_qsos() {
    let manager = pancetta_qso::QsoManager::new(pancetta_qso::QsoManagerConfig {
        our_callsign: "W5AU".into(),
        ..Default::default()
    });
    let id = manager
        .respond_to_cq_manual("K1ABC".into(), 500.0, None)
        .await
        .unwrap();
    let (_tx, rx) = tokio::sync::watch::channel(Some(manager.clone()));
    let (mut native, mut reference) = pair();
    let collider = collider_of("K1ABC");
    native.seed_hash_callsign(&collider);
    reference.seed_hash_callsign(&collider);
    pin_active_partners(&mut native, &mut reference, &rx).await;

    let frame = audio("VP2V/WE9G <K1ABC> RR73");
    let native_out = native_texts(&mut native, &frame);
    assert!(
        native_out.iter().any(|t| t == "VP2V/WE9G <K1ABC> RR73"),
        "{native_out:?}"
    );
    let reference_out = reference_texts(&reference, &frame);
    assert!(
        reference_out.iter().any(|t| t == "VP2V/WE9G <K1ABC> RR73"),
        "{reference_out:?}"
    );

    manager.cancel_qso(id).await.unwrap();
    pin_active_partners(&mut native, &mut reference, &rx).await;
    let native_out = native_texts(&mut native, &frame);
    assert!(
        native_out.iter().any(|t| t.contains("<...>")),
        "{native_out:?}"
    );
}
