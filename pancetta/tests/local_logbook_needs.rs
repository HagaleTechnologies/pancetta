//! PAN-347: needed, ATNO, band-slot, mode and confirmed status come from the
//! local logbook (qsos.adi, through the index) while cqdx.io has not answered.
//! Each Gherkin scenario runs from an ADIF file through the index, the
//! lookup, the scorer and the rendered TUI.
use pancetta_core::time::UtcTimestamp;
use pancetta_lib::priority_evaluator::CachedStationLookup;
use pancetta_qso::async_database::QsoDatabase;
use pancetta_qso::priority::{PriorityScorer, PriorityWeights, WorkedStationLookup};
use pancetta_tui::{
    app::{ActivePanel, App},
    Config, DecodedMessageView,
};
use ratatui::{backend::TestBackend, Terminal};

/// ADIF text for `(call, mode, freq_mhz, extra_fields)`, one minute apart.
fn adif(records: &[(String, &str, f64, &str)]) -> String {
    let mut out = String::from("PAN-347 e2e log\n<ADIF_VER:5>3.1.4 <EOH>\n");
    for (i, (call, mode, freq, extra)) in records.iter().enumerate() {
        let freq = format!("{freq:.6}");
        let time = format!("{:02}{:02}00", (i / 60) % 24, i % 60);
        let date = format!(
            "2025{:02}{:02}",
            1 + (i / 1440) % 12,
            1 + (i / 60 / 24) % 28
        );
        out.push_str(&format!(
            "<CALL:{}>{call} <QSO_DATE:8>{date} <TIME_ON:6>{time} <MODE:{}>{mode} <FREQ:{}>{freq} {extra} <EOR>\n",
            call.len(),
            mode.len(),
            freq.len(),
        ));
    }
    out
}

/// Index `adif` from a file, seed the lookup the way the QSO task does, and
/// take cqdx.io down (configured, unreachable).
async fn offline_lookup(adif: &str) -> (tempfile::TempDir, CachedStationLookup) {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("qsos.adi");
    std::fs::write(&path, adif).unwrap();
    let db = QsoDatabase::replay_from_adif(":memory:", &path)
        .await
        .unwrap();
    let lookup = CachedStationLookup::new();
    lookup.set_home_entity(pancetta_core::dxcc::entity_for_callsign("K5ARH"));
    lookup.seed_worked_history(&db).await.unwrap();
    lookup.seed_display_history(&db).await;
    lookup.set_need_lists_loading();
    lookup.mark_need_lists_unavailable("connection refused", true);
    (tmp, lookup)
}

async fn decode(app: &mut App, lookup: &CachedStationLookup, call: &str, mhz: f64, mode: &str) {
    let hz = mhz * 1e6;
    let scorer = PriorityScorer::new(PriorityWeights::default(), Box::new(lookup.clone()));
    let explained = scorer.score_tiered_explained(call, None, -10, hz);
    let (needed, atno) = lookup.needed_atno_shown(call);
    app.add_decoded_message(DecodedMessageView {
        timestamp: UtcTimestamp::now(),
        frequency: mhz,
        mode: mode.into(),
        snr: -10,
        delta_time: 0.0,
        delta_freq: 1500.0,
        call_sign: Some(call.into()),
        grid_square: None,
        message: format!("CQ {call}"),
        distance: None,
        bearing: None,
        slot_parity: None,
        is_directed_at_us: false,
        worked_before: lookup.is_duplicate(call, hz),
        needed,
        atno,
        band_needed: lookup.is_dxcc_needed_on_band(call, hz),
        priority_score: Some(explained.score.as_display_u32()),
        priority_factors: Some(explained.factors),
        is_own_tx: false,
        external: false,
    })
    .await
    .unwrap();
    app.station_info.operating_frequency = mhz;
    app.refresh_dx_need(Some(lookup));
    app.active_panel = ActivePanel::DxHunter;
    app.clamp_dx_hunter_selection();
}

enum View {
    Hunter,
    BandActivity,
    Card,
    Overlay,
}

fn render(app: &mut App, view: View, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|f| match view {
            View::Hunter => {
                pancetta_tui::ui::dx_hunter::render_dx_hunter(f, f.area(), app).unwrap()
            }
            View::BandActivity => {
                pancetta_tui::ui::band_activity::render_band_activity(f, f.area(), app).unwrap()
            }
            View::Card => {
                pancetta_tui::ui::station_card::render_station_card(f, f.area(), app).unwrap()
            }
            View::Overlay => pancetta_tui::ui::why::render_why_overlay(f, f.area(), app),
        })
        .unwrap();
    let buf = terminal.backend().buffer();
    (0..height)
        .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn row_of<'a>(screen: &'a str, call: &str) -> &'a str {
    screen
        .lines()
        .find(|l| l.contains(call))
        .unwrap_or_else(|| panic!("no row for {call}:\n{screen}"))
}

/// 400 QSOs across 20 entities, all on 20 m FT8.
fn four_hundred_qsos() -> String {
    let prefixes = [
        "JA1", "DL1", "G4", "F5", "I1", "EA1", "VE3", "VK2", "PY2", "LU1", "ZS1", "UA3", "SM5",
        "OH2", "OZ1", "LA1", "ON4", "PA3", "HB9", "SP5",
    ];
    let records: Vec<(String, &str, f64, &str)> = prefixes
        .iter()
        .flat_map(|p| {
            (0..20u8).map(move |j| (format!("{p}A{}", (b'A' + j) as char), "FT8", 14.074, ""))
        })
        .collect();
    assert_eq!(records.len(), 400);
    adif(&records)
}

#[tokio::test]
async fn needed_dxcc_works_offline() {
    let (_tmp, lookup) = offline_lookup(&four_hundred_qsos()).await;
    let mut app = App::new(Config::default(), None).await.unwrap();
    decode(&mut app, &lookup, "ZL1ABC", 14.074, "FT8").await;

    let hunter = render(&mut app, View::Hunter, 220, 12);
    let row = row_of(&hunter, "ZL1ABC");
    assert!(row.contains("!ZL1ABC"), "{row}");
    assert!(row.contains("all-time new entity (local logbook)"), "{row}");

    let band = render(&mut app, View::BandActivity, 120, 12);
    assert!(row_of(&band, "ZL1ABC").contains("!ZL1ABC"), "{band}");

    let card = render(&mut app, View::Card, 130, 6);
    assert!(card.contains("ATNO\u{2605}"), "{card}");

    let overlay = render(&mut app, View::Overlay, 120, 40);
    assert!(
        overlay.lines().any(|l| l.contains("all-time new entity")
            && l.contains("yes")
            && l.contains("local logbook")),
        "{overlay}"
    );
    for screen in [&hunter, &card, &overlay] {
        assert!(!screen.contains("CQDX NEEDS UNKNOWN"), "{screen}");
    }
}

#[tokio::test]
async fn band_slot_and_mode_are_tracked() {
    let (_tmp, lookup) = offline_lookup(&adif(&[("DL1ABC".into(), "FT8", 14.074, "")])).await;

    // 40 m FT4: new band-slot and new mode.
    let mut app = App::new(Config::default(), None).await.unwrap();
    decode(&mut app, &lookup, "DL1XYZ", 7.0475, "FT4").await;
    let hunter = render(&mut app, View::Hunter, 220, 12);
    let row = row_of(&hunter, "DL1XYZ");
    assert!(row.contains("\u{25b2}DL1XYZ"), "{row}");
    assert!(row.contains("new entity on 40M; new mode FT4"), "{row}");

    // 20 m FT4: band worked, mode not.
    let mut app = App::new(Config::default(), None).await.unwrap();
    decode(&mut app, &lookup, "DL1XYZ", 14.080, "FT4").await;
    let hunter = render(&mut app, View::Hunter, 220, 12);
    let row = row_of(&hunter, "DL1XYZ");
    assert!(!row.contains("\u{25b2}DL1XYZ"), "{row}");
    assert!(row.contains("new mode FT4"), "{row}");

    // 40 m FT8: band new, mode worked.
    let mut app = App::new(Config::default(), None).await.unwrap();
    decode(&mut app, &lookup, "DL1XYZ", 7.074, "FT8").await;
    let hunter = render(&mut app, View::Hunter, 220, 12);
    let row = row_of(&hunter, "DL1XYZ");
    assert!(row.contains("\u{25b2}DL1XYZ"), "{row}");
    assert!(!row.contains("new mode"), "{row}");
}

#[tokio::test]
async fn confirmed_status_is_distinct_from_worked() {
    let (_tmp, lookup) = offline_lookup(&adif(&[
        ("DL1ABC".into(), "FT8", 14.074, ""),
        ("JA1ABC".into(), "FT8", 14.074, "<LOTW_QSL_RCVD:1>Y"),
    ]))
    .await;

    let mut app = App::new(Config::default(), None).await.unwrap();
    decode(&mut app, &lookup, "DL1XYZ", 14.074, "FT8").await;
    let card = render(&mut app, View::Card, 130, 6);
    assert!(card.contains("worked-unconfirmed"), "{card}");
    let overlay = render(&mut app, View::Overlay, 120, 40);
    assert!(
        overlay.contains("Local logbook (all bands, not scored)"),
        "{overlay}"
    );
    assert!(
        overlay
            .lines()
            .any(|l| l.contains("entity") && l.contains("worked-unconfirmed")),
        "{overlay}"
    );

    let mut app = App::new(Config::default(), None).await.unwrap();
    decode(&mut app, &lookup, "JA1XYZ", 14.074, "FT8").await;
    let card = render(&mut app, View::Card, 130, 6);
    assert!(card.contains(" confirmed"), "{card}");
    assert!(!card.contains("worked-unconfirmed"), "{card}");
}

#[tokio::test]
async fn unconfirmed_policy_renders_needed_then_confirmed() {
    let text = adif(&[("DL1ABC".into(), "FT8", 14.074, "")]);
    let (tmp, lookup) = offline_lookup(&text).await;
    lookup.set_needed_means(pancetta_config::NeededMeans::Unconfirmed);
    let mut app = App::new(Config::default(), None).await.unwrap();
    decode(&mut app, &lookup, "DL1XYZ", 14.074, "FT8").await;
    let hunter = render(&mut app, View::Hunter, 220, 12);
    let row = row_of(&hunter, "DL1XYZ");
    assert!(
        row.contains("+▲DL1XYZ") && !row.contains("!DL1XYZ"),
        "{row}"
    );
    assert!(row.contains("unconfirmed entity on 20M"), "{row}");
    assert!(!row.contains("new entity"), "{row}");
    let card = render(&mut app, View::Card, 130, 6);
    assert!(card.contains(" needed"), "{card}");
    let overlay = render(&mut app, View::Overlay, 140, 45);
    assert!(
        overlay.contains("Needed policy: unconfirmed (local logbook)"),
        "{overlay}"
    );
    assert!(overlay.contains("Local logbook (all bands)"), "{overlay}");
    assert!(
        overlay.lines().any(|l| l.contains("entity needed on band")
            && l.contains("yes")
            && l.contains("local logbook")),
        "{overlay}"
    );
    assert!(
        overlay
            .lines()
            .any(|l| l.contains("all-time new entity") && l.contains("no")),
        "{overlay}"
    );

    let home = tmp.path().join("home");
    let logdir = home.join(".pancetta");
    std::fs::create_dir_all(&logdir).unwrap();
    let local_adif = logdir.join("qsos.adi");
    std::fs::write(&local_adif, &text).unwrap();
    let dbpath = logdir.join("qso.db");
    let stale = QsoDatabase::replay_from_adif(&dbpath, &local_adif)
        .await
        .unwrap();
    stale.close().await;
    let report = tmp.path().join("lotw.adi");
    std::fs::write(
        &report,
        adif(&[(
            "DL1ABC".into(),
            "FT8",
            14.074,
            "<LOTW_QSL_RCVD:1>Y <LOTW_QSLRDATE:8>20261111",
        )]),
    )
    .unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_pancetta"))
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .arg("import-confirmations")
        .arg(&report)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rebuilt =
        match pancetta_lib::coordinator::prepare_local_qso_index(&local_adif, &dbpath).await {
            pancetta_lib::coordinator::LocalIndex::Ready(db) => db,
            _ => panic!("confirmation import must rebuild a ready index"),
        };
    let lookup = CachedStationLookup::new();
    lookup.set_needed_means(pancetta_config::NeededMeans::Unconfirmed);
    lookup.seed_worked_history(&rebuilt).await.unwrap();
    lookup.seed_display_history(&rebuilt).await;
    let mut app = App::new(Config::default(), None).await.unwrap();
    decode(&mut app, &lookup, "DL1XYZ", 14.074, "FT8").await;
    let hunter = render(&mut app, View::Hunter, 220, 12);
    let row = row_of(&hunter, "DL1XYZ");
    assert!(
        !row.contains("+▲DL1XYZ") && !row.contains("+DL1XYZ"),
        "{row}"
    );
    assert!(row.contains("no award need"), "{row}");
    let card = render(&mut app, View::Card, 130, 6);
    assert!(card.contains(" confirmed"), "{card}");
    let overlay = render(&mut app, View::Overlay, 140, 45);
    assert!(
        overlay
            .lines()
            .any(|l| l.contains("entity needed on band") && l.contains("no")),
        "{overlay}"
    );
}

#[tokio::test]
async fn confirmation_on_other_band_keeps_band_need() {
    let (_tmp, lookup) = offline_lookup(&adif(&[(
        "DL1ABC".into(),
        "FT4",
        7.0475,
        "<LOTW_QSL_RCVD:1>V",
    )]))
    .await;
    lookup.set_needed_means(pancetta_config::NeededMeans::Unconfirmed);
    let mut app = App::new(Config::default(), None).await.unwrap();
    decode(&mut app, &lookup, "DL1XYZ", 14.074, "FT8").await;
    assert_eq!(lookup.needed_atno_shown("DL1XYZ"), (false, false));
    let hunter = render(&mut app, View::Hunter, 220, 12);
    let row = row_of(&hunter, "DL1XYZ");
    assert!(row.contains("▲DL1XYZ"), "{row}");
    assert!(row.contains("unconfirmed entity on 20M"), "{row}");
    assert!(
        !row.contains("all-time new") && !row.contains("new entity"),
        "{row}"
    );
    let overlay = render(&mut app, View::Overlay, 140, 45);
    assert!(
        overlay
            .lines()
            .any(|l| l.contains("entity needed on band") && l.contains("yes")),
        "{overlay}"
    );
}

#[tokio::test]
async fn unconfirmed_policy_preserves_unknown_and_empty_states() {
    use pancetta_tui::readiness::{readiness_items, NeedListHealth, StationReadiness};
    let lookup = CachedStationLookup::new();
    lookup.set_needed_means(pancetta_config::NeededMeans::Unconfirmed);
    let mut app = App::new(Config::default(), None).await.unwrap();
    decode(&mut app, &lookup, "DL1XYZ", 0.0, "FT8").await;
    let hunter = render(&mut app, View::Hunter, 220, 12);
    assert!(
        hunter.contains("maybe needed entity (cqdx list not loaded)"),
        "{hunter}"
    );
    app.station_readiness = Some(StationReadiness {
        cqdx_dxcc_needs: NeedListHealth::Unavailable {
            error: "offline".into(),
            retrying: true,
        },
        ..Default::default()
    });
    assert!(readiness_items(&app)
        .iter()
        .any(|i| i.label.contains("CQDX NEEDS UNKNOWN")));
    let (_tmp, lookup) = offline_lookup(&adif(&[])).await;
    lookup.set_needed_means(pancetta_config::NeededMeans::Unconfirmed);
    let mut app = App::new(Config::default(), None).await.unwrap();
    decode(&mut app, &lookup, "DL1XYZ", 14.074, "FT8").await;
    let hunter = render(&mut app, View::Hunter, 220, 12);
    assert!(hunter.contains("!DL1XYZ"), "{hunter}");
    assert!(
        hunter.contains("all-time new entity (local logbook)"),
        "{hunter}"
    );
    app.station_readiness = Some(StationReadiness {
        cqdx_dxcc_needs: NeedListHealth::LocalLogbook {
            error: "offline".into(),
            retrying: true,
        },
        ..Default::default()
    });
    assert!(readiness_items(&app)
        .iter()
        .any(|i| i.label.contains("NEEDS FROM LOCAL LOGBOOK")));
}

// PAN-399: mirror the bridge's cqdx-only spot verdict, not the local display verdict.
fn cqdx_spot(
    call: &str,
    entity_name: &str,
    lookup: &CachedStationLookup,
) -> pancetta_tui::tui_runner::CqdxSpotInfo {
    let (needed, atno) = lookup.display_needed_atno(call);
    pancetta_tui::tui_runner::CqdxSpotInfo {
        dx_call: call.into(),
        band: "20m".into(),
        mode: "FT8".into(),
        frequency_hz: 14_075_500,
        grid: None,
        rarity_tier: "rare".into(),
        reporter_count: 3,
        best_snr: Some(-12),
        confidence: 0.9,
        first_seen: UtcTimestamp::now().as_second(),
        last_seen: UtcTimestamp::now().as_second(),
        is_notable: false,
        notable_type: None,
        entity_name: entity_name.into(),
        needed,
        atno,
    }
}

fn assert_mark_agrees(app: &mut App, call: &str) -> (bool, pancetta_qso::priority::PriorityTier) {
    use pancetta_qso::priority::PriorityTier;
    let tier = PriorityTier::from_display_u32(app.dx_stations[call].priority_score);
    let screen = render(app, View::Hunter, 220, 12);
    let row = row_of(&screen, call);
    let marked = row.contains(&format!("!{call}"));
    assert_eq!(marked, tier == PriorityTier::Atno, "{row}");
    assert_eq!(marked, row.contains("all-time new entity"), "{row}");
    if marked {
        assert!(
            !row.contains(&format!("+{call}")) && !row.contains(&format!("▲{call}")),
            "{row}"
        );
    }
    (marked, tier)
}

#[tokio::test]
async fn network_only_spot_uses_confirmation_verdict() {
    use pancetta_qso::priority::{NeedSource, PriorityTier};
    let (_tmp, lookup) = offline_lookup(&four_hundred_qsos()).await;
    lookup.set_needed_means(pancetta_config::NeededMeans::Unconfirmed);
    lookup.update_needed_dxcc(["VK".into()].into_iter().collect());
    let spot = cqdx_spot("ZL1ABC", "New Zealand", &lookup);
    assert_eq!((spot.needed, spot.atno), (false, false));
    assert_eq!(lookup.display_needed_atno("ZL1ABC"), (false, false));
    let mut app = App::new(Config::default(), None).await.unwrap();
    app.show_network_spots = true;
    app.station_info.operating_frequency = 14.074;
    app.merge_spot_groups(&[spot]);
    app.refresh_dx_need(Some(&lookup));
    app.active_panel = ActivePanel::DxHunter;
    app.clamp_dx_hunter_selection();
    let station = &app.dx_stations["ZL1ABC"];
    assert_eq!((station.needed, station.atno), (false, false));
    assert_eq!(
        PriorityTier::from_display_u32(station.priority_score),
        PriorityTier::Atno
    );
    assert_eq!(
        station.network_rank.unwrap().factors.unwrap().need_source,
        NeedSource::LocalLogbook
    );
    let hunter = render(&mut app, View::Hunter, 220, 12);
    let row = row_of(&hunter, "ZL1ABC");
    assert!(
        row.contains("!ZL1ABC")
            && row.contains("all-time new entity (local logbook); network spot only"),
        "{row}"
    );
    assert!(render(&mut app, View::Card, 150, 8).contains("all-time new entity (local logbook)"));
    assert!(
        render(&mut app, View::Overlay, 150, 40).contains("all-time new entity (local logbook)")
    );
}

#[tokio::test]
async fn network_only_spot_refresh_tracks_logbook_and_keeps_selection() {
    use pancetta_qso::priority::PriorityTier;
    let (_tmp, lookup) = offline_lookup(&four_hundred_qsos()).await;
    lookup.set_needed_means(pancetta_config::NeededMeans::Unconfirmed);
    let mut app = App::new(Config::default(), None).await.unwrap();
    app.show_network_spots = true;
    app.station_info.operating_frequency = 14.074;
    let mut spot = cqdx_spot("ZL1ABC", "New Zealand", &lookup);
    spot.needed = true;
    spot.atno = true;
    app.merge_spot_groups(&[spot]);
    app.refresh_dx_need(Some(&lookup));
    app.clamp_dx_hunter_selection();
    let mut notable = cqdx_spot("JA1XYZ", "Japan", &lookup);
    notable.is_notable = true;
    app.merge_spot_groups(&[notable]);
    app.refresh_dx_need(Some(&lookup));
    app.clamp_dx_hunter_selection();
    assert_eq!(app.selected_dx_hunter_row().unwrap().call_sign, "ZL1ABC");
    lookup.record_worked("ZL1ABC", "20M");
    app.refresh_dx_need(Some(&lookup));
    app.clamp_dx_hunter_selection();
    let row = row_of(&render(&mut app, View::Hunter, 220, 12), "ZL1ABC").to_string();
    assert!(
        row.contains("+ZL1ABC") && row.contains("needed entity (local logbook)"),
        "{row}"
    );
    assert_eq!(
        PriorityTier::from_display_u32(app.dx_stations["ZL1ABC"].priority_score),
        PriorityTier::PerBandDxccNew
    );
    assert_eq!(app.selected_dx_hunter_row().unwrap().call_sign, "ZL1ABC");
    let (_confirmed_tmp, confirmed) = offline_lookup(&adif(&[(
        "ZL1ABC".into(),
        "FT8",
        14.074,
        "<LOTW_QSL_RCVD:1>Y",
    )]))
    .await;
    confirmed.set_needed_means(pancetta_config::NeededMeans::Unconfirmed);
    app.refresh_dx_need(Some(&confirmed));
    app.clamp_dx_hunter_selection();
    let row = row_of(&render(&mut app, View::Hunter, 220, 12), "ZL1ABC").to_string();
    assert!(
        !row.contains("+ZL1ABC") && !row.contains("!ZL1ABC"),
        "{row}"
    );
    assert_eq!(
        PriorityTier::from_display_u32(app.dx_stations["ZL1ABC"].priority_score),
        PriorityTier::Standard
    );
    assert_eq!(
        (
            app.dx_stations["ZL1ABC"].needed,
            app.dx_stations["ZL1ABC"].atno
        ),
        (true, true)
    );
    assert_eq!(app.displayed_dx_stations()[0].call_sign, "JA1XYZ");
    assert_eq!(app.selected_dx_hunter_row().unwrap().call_sign, "ZL1ABC");
}

#[tokio::test]
async fn network_only_spot_falls_back_to_cqdx_and_preserves_mixed_ranking() {
    use pancetta_qso::priority::{NeedSource, PriorityTier};
    let (_tmp, lookup) = offline_lookup(&four_hundred_qsos()).await;
    lookup.update_needed_dxcc(["ZL".into()].into_iter().collect());
    lookup.update_needed_atno(["ZL".into()].into_iter().collect());
    let mut app = App::new(Config::default(), None).await.unwrap();
    app.station_info.operating_frequency = 14.074;
    app.merge_spot_groups(&[cqdx_spot("ZL1ABC", "New Zealand", &lookup)]);
    app.refresh_dx_need(Some(&lookup));
    assert_eq!(
        PriorityTier::from_display_u32(app.dx_stations["ZL1ABC"].priority_score),
        PriorityTier::Atno
    );
    assert_eq!(
        app.dx_stations["ZL1ABC"]
            .network_rank
            .unwrap()
            .factors
            .unwrap()
            .need_source,
        NeedSource::Cqdx
    );
    lookup.set_needed_means(pancetta_config::NeededMeans::Unconfirmed);
    lookup.update_needed_dxcc(["VK".into()].into_iter().collect());
    app.refresh_dx_need(Some(&lookup));
    assert_eq!(
        app.dx_stations["ZL1ABC"]
            .network_rank
            .unwrap()
            .factors
            .unwrap()
            .need_source,
        NeedSource::LocalLogbook
    );
    app.refresh_dx_need(None);
    assert_eq!(
        app.dx_stations["ZL1ABC"]
            .network_rank
            .unwrap()
            .factors
            .unwrap()
            .need_source,
        NeedSource::Cqdx
    );
    app.refresh_dx_need(Some(&lookup));
    assert_eq!(
        app.dx_stations["ZL1ABC"]
            .network_rank
            .unwrap()
            .factors
            .unwrap()
            .need_source,
        NeedSource::LocalLogbook
    );
    decode(&mut app, &lookup, "ZL1ABC", 14.074, "FT8").await;
    assert!(app.dx_stations["ZL1ABC"].local_rank.is_some());
    assert_eq!(
        app.dx_stations["ZL1ABC"]
            .network_rank
            .unwrap()
            .factors
            .unwrap()
            .need_source,
        NeedSource::Cqdx
    );
}

#[tokio::test]
async fn local_atno_keeps_its_mark_after_a_cqdx_spot_refresh() {
    let (_tmp, lookup) = offline_lookup(&four_hundred_qsos()).await;
    let mut app = App::new(Config::default(), None).await.unwrap();
    decode(&mut app, &lookup, "ZL1ABC", 14.074, "FT8").await;
    let spot = cqdx_spot("ZL1ABC", "New Zealand", &lookup);
    assert_eq!((spot.needed, spot.atno), (false, false));
    app.merge_spot_groups(&[spot]);
    app.refresh_dx_need(Some(&lookup));
    let row = &app.dx_stations["ZL1ABC"];
    assert_eq!((row.needed, row.atno), (false, false));
    assert!(!row.network_rank.unwrap().factors.unwrap().atno);
    assert!(assert_mark_agrees(&mut app, "ZL1ABC").0);
    let hunter = render(&mut app, View::Hunter, 220, 12);
    assert!(row_of(&hunter, "ZL1ABC").contains("all-time new entity (local logbook)"));
    assert!(render(&mut app, View::BandActivity, 120, 12).contains("!ZL1ABC"));
    assert!(render(&mut app, View::Card, 130, 6).contains("ATNO★"));
}

#[tokio::test]
async fn unconfirmed_local_atno_keeps_its_mark_after_a_cqdx_spot_refresh() {
    let (_tmp, lookup) = offline_lookup(&four_hundred_qsos()).await;
    lookup.set_needed_means(pancetta_config::NeededMeans::Unconfirmed);
    lookup.update_needed_dxcc(["ZL".into()].into_iter().collect());
    assert_eq!(lookup.display_needed_atno("ZL1ABC"), (true, false));
    assert_eq!(lookup.needed_atno_shown("ZL1ABC"), (true, true));
    let mut app = App::new(Config::default(), None).await.unwrap();
    decode(&mut app, &lookup, "ZL1ABC", 14.074, "FT8").await;
    app.merge_spot_groups(&[cqdx_spot("ZL1ABC", "New Zealand", &lookup)]);
    app.refresh_dx_need(Some(&lookup));
    assert!(assert_mark_agrees(&mut app, "ZL1ABC").0);
    assert!(render(&mut app, View::Hunter, 220, 12).contains("all-time new entity (local logbook)"));
    assert!(render(&mut app, View::BandActivity, 120, 12).contains("!ZL1ABC"));
    assert!(render(&mut app, View::Card, 130, 6).contains("ATNO★"));
}

#[tokio::test]
async fn atno_mark_agrees_with_the_displayed_score() {
    use pancetta_qso::priority::PriorityTier;
    // C3 and C3b: a higher network ATNO rank survives a subsequent local decode.
    // PAN-495: the local log must not hold the entity; a worked entity is never ATNO.
    {
        let (_tmp, lookup) = offline_lookup(&adif(&[("JA1ABC".into(), "FT8", 14.074, "")])).await;
        lookup.set_needed_means(pancetta_config::NeededMeans::Unconfirmed);
        lookup.update_needed_dxcc(["DL".into()].into_iter().collect());
        lookup.update_needed_atno(["DL".into()].into_iter().collect());
        let mut app = App::new(Config::default(), None).await.unwrap();
        decode(&mut app, &lookup, "DL1XYZ", 14.074, "FT8").await;
        app.merge_spot_groups(&[cqdx_spot("DL1XYZ", "Germany", &lookup)]);
        app.refresh_dx_need(Some(&lookup));
        assert!(assert_mark_agrees(&mut app, "DL1XYZ").0);
        decode(&mut app, &lookup, "DL1XYZ", 14.074, "FT8").await;
        assert!(assert_mark_agrees(&mut app, "DL1XYZ").0);
    }
    // C4 and C5: network-only rows use the current local confirmation verdict.
    for (call, entity, log, prefix, atno) in [
        ("ZL1ABC", "New Zealand", four_hundred_qsos(), "ZL", true),
        (
            "DL1XYZ",
            "Germany",
            adif(&[("DL1ABC".into(), "FT8", 14.074, "")]),
            "DL",
            false,
        ),
    ] {
        let (_tmp, lookup) = offline_lookup(&log).await;
        lookup.set_needed_means(pancetta_config::NeededMeans::Unconfirmed);
        lookup.update_needed_dxcc([prefix.into()].into_iter().collect());
        if atno {
            lookup.update_needed_atno([prefix.into()].into_iter().collect());
        }
        let mut app = App::new(Config::default(), None).await.unwrap();
        // PAN-590: a network-only row shows only with network spots on.
        app.show_network_spots = true;
        app.station_info.operating_frequency = 14.074;
        app.merge_spot_groups(&[cqdx_spot(call, entity, &lookup)]);
        app.refresh_dx_need(Some(&lookup));
        let (marked, tier) = assert_mark_agrees(&mut app, call);
        assert_eq!(marked, atno);
        assert_eq!(
            tier,
            if atno {
                PriorityTier::Atno
            } else {
                PriorityTier::PerBandDxccNew
            }
        );
        let hunter = render(&mut app, View::Hunter, 220, 12);
        assert!(hunter.contains(if atno { "!ZL1ABC" } else { "+DL1XYZ" }));
    }
    // C6: agreement under default policy with loaded cqdx lists.
    {
        let (_tmp, lookup) = offline_lookup(&four_hundred_qsos()).await;
        lookup.update_needed_dxcc(["ZL".into()].into_iter().collect());
        lookup.update_needed_atno(["ZL".into()].into_iter().collect());
        let mut app = App::new(Config::default(), None).await.unwrap();
        decode(&mut app, &lookup, "ZL1ABC", 14.074, "FT8").await;
        app.merge_spot_groups(&[cqdx_spot("ZL1ABC", "New Zealand", &lookup)]);
        app.refresh_dx_need(Some(&lookup));
        assert!(assert_mark_agrees(&mut app, "ZL1ABC").0);
    }
    // C7: re-ranking after working the station removes the stale ATNO mark.
    {
        let (_tmp, lookup) = offline_lookup(&four_hundred_qsos()).await;
        lookup.set_needed_means(pancetta_config::NeededMeans::Unconfirmed);
        let mut app = App::new(Config::default(), None).await.unwrap();
        decode(&mut app, &lookup, "ZL1ABC", 14.074, "FT8").await;
        lookup.record_worked("ZL1ABC", "20M");
        let scorer = PriorityScorer::new(PriorityWeights::default(), Box::new(lookup.clone()));
        let explained = scorer.score_tiered_explained("ZL1ABC", None, -10, 14_074_000.0);
        app.refresh_local_rank(
            "ZL1ABC",
            explained.score.as_display_u32(),
            explained.factors,
        );
        app.refresh_dx_need(Some(&lookup));
        assert!(!assert_mark_agrees(&mut app, "ZL1ABC").0);
        assert!(render(&mut app, View::Hunter, 220, 12).contains("+▲ZL1ABC"));
    }
}
