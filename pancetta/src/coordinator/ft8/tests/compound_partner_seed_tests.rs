use super::pin_active_partners as seed_active_compound_partners;
use pancetta_ft8::{Ft8Config, Ft8Decoder};

fn pair() -> (Ft8Decoder, Ft8Decoder) {
    (
        Ft8Decoder::new(Ft8Config::default()).unwrap(),
        Ft8Decoder::new(Ft8Config::default()).unwrap(),
    )
}

#[tokio::test]
async fn active_compound_partner_seeds_both_decoders_before_first_reply() {
    let manager = pancetta_qso::QsoManager::new(pancetta_qso::QsoManagerConfig {
        our_callsign: "W5AU".into(),
        ..Default::default()
    });
    manager
        .respond_to_cq_manual("VP2V/WE9G".into(), 500.0, None)
        .await
        .unwrap();
    let (_tx, rx) = tokio::sync::watch::channel(Some(manager));
    let (mut native, mut reference) = pair();
    seed_active_compound_partners(&mut native, &mut reference, &rx).await;
    for decoder in [&native, &reference] {
        assert!(decoder
            .learned_callsigns()
            .contains(&"VP2V/WE9G".to_string()));
    }

    let symbols = pancetta_ft8::Ft8Encoder::new()
        .encode_message("W5AU VP2V/WE9G -10", None)
        .unwrap();
    let mut audio = pancetta_ft8::Ft8Modulator::new_default()
        .unwrap()
        .modulate_symbols(&symbols, 500.0)
        .unwrap();
    audio.resize(pancetta_ft8::WINDOW_SAMPLES, 0.0);
    assert!(native
        .decode_window(&audio)
        .unwrap()
        .iter()
        .any(|m| m.text == "W5AU <VP2V/WE9G> -10"));
    assert!(reference
        .decode_window_ft8lib_with_context(&audio, pancetta_ft8::Protocol::Ft8)
        .iter()
        .any(|m| m.text == "W5AU <VP2V/WE9G> -10"));
    reference.seed_hash_callsign("W5AU");
    let close_symbols = pancetta_ft8::Ft8Encoder::new()
        .encode_message("VP2V/WE9G <W5AU> RR73", None)
        .unwrap();
    let mut close_audio = pancetta_ft8::Ft8Modulator::new_default()
        .unwrap()
        .modulate_symbols(&close_symbols, 500.0)
        .unwrap();
    close_audio.resize(pancetta_ft8::WINDOW_SAMPLES, 0.0);
    assert!(reference
        .decode_window_ft8lib_with_context(&close_audio, pancetta_ft8::Protocol::Ft8)
        .iter()
        .any(|m| m.text == "VP2V/WE9G <W5AU> RR73"));
    let (mut rebuilt_native, mut rebuilt_reference) = pair();
    seed_active_compound_partners(&mut rebuilt_native, &mut rebuilt_reference, &rx).await;
    for decoder in [&rebuilt_native, &rebuilt_reference] {
        assert!(decoder
            .learned_callsigns()
            .contains(&"VP2V/WE9G".to_string()));
    }
    assert!(rebuilt_native
        .decode_window(&audio)
        .unwrap()
        .iter()
        .any(|m| m.text == "W5AU <VP2V/WE9G> -10"));
    assert!(rebuilt_reference
        .decode_window_ft8lib_with_context(&audio, pancetta_ft8::Protocol::Ft8)
        .iter()
        .any(|m| m.text == "W5AU <VP2V/WE9G> -10"));
}

#[tokio::test]
async fn active_non_slash_callsign_seeds_both_decoders() {
    let manager = pancetta_qso::QsoManager::new(pancetta_qso::QsoManagerConfig {
        our_callsign: "W5AU".into(),
        ..Default::default()
    });
    manager
        .respond_to_cq_manual("3E40CDW".into(), 500.0, None)
        .await
        .unwrap();
    let (_tx, rx) = tokio::sync::watch::channel(Some(manager));
    let (mut native, mut reference) = pair();
    seed_active_compound_partners(&mut native, &mut reference, &rx).await;
    for decoder in [&native, &reference] {
        assert!(decoder.learned_callsigns().contains(&"3E40CDW".to_string()));
    }
}
