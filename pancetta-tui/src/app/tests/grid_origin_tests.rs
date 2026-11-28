use super::tests::{fixture_app, fixture_view};
use super::*;
use pancetta_core::time::UtcTimestamp;

fn decode(call: &str, external: bool, grid: Option<&str>) -> DecodedMessageView {
    let mut view = fixture_view(call, -10);
    view.external = external;
    view.grid_square = grid.map(str::to_string);
    view.message = if grid.is_some() {
        format!("CQ {call} {}", grid.unwrap())
    } else {
        format!("K5ARH {call} RR73")
    };
    if grid.is_some() {
        view.distance = Some(2213.0);
        view.bearing = Some(64.0);
    }
    view
}

fn spot(call: &str, grid: Option<&str>) -> crate::tui_runner::CqdxSpotInfo {
    crate::tui_runner::CqdxSpotInfo {
        dx_call: call.into(),
        band: "20m".into(),
        mode: "FT8".into(),
        frequency_hz: 14_074_000,
        grid: grid.map(str::to_string),
        rarity_tier: "common".into(),
        reporter_count: 2,
        best_snr: Some(-10),
        confidence: 0.9,
        first_seen: UtcTimestamp::now().as_second(),
        last_seen: UtcTimestamp::now().as_second(),
        is_notable: false,
        notable_type: None,
        entity_name: "United States".into(),
        needed: false,
        atno: false,
    }
}

#[tokio::test]
async fn native_gridless_decode_drops_a_wsjtx_grid() {
    let mut app = fixture_app().await;
    app.add_decoded_message(decode("K1ABC", true, Some("FN31")))
        .await
        .unwrap();
    let row = &app.dx_stations["K1ABC"];
    assert_eq!(row.source, SpotSource::External);
    assert_eq!(row.grid_square.as_deref(), Some("FN31"));
    assert_eq!((row.distance, row.bearing), (Some(2213.0), Some(64.0)));
    app.add_decoded_message(decode("K1ABC", false, None))
        .await
        .unwrap();
    let row = &app.dx_stations["K1ABC"];
    assert_eq!(row.source, SpotSource::Local);
    assert_eq!(row.grid_square, None);
    assert_eq!((row.distance, row.bearing), (None, None));
    app.add_decoded_message(decode("K1ABC", false, Some("FN31")))
        .await
        .unwrap();
    let row = &app.dx_stations["K1ABC"];
    assert_eq!(row.grid_square.as_deref(), Some("FN31"));
    assert_eq!((row.distance, row.bearing), (Some(2213.0), Some(64.0)));
}

#[tokio::test]
async fn native_gridless_decode_drops_a_wsjtx_grid_from_an_external_network_row() {
    for spot_first in [false, true] {
        let mut app = fixture_app().await;
        if spot_first {
            app.merge_spot_groups(&[spot("K1ABC", Some("FN32"))]);
        }
        app.add_decoded_message(decode("K1ABC", true, Some("FN31")))
            .await
            .unwrap();
        if !spot_first {
            app.merge_spot_groups(&[spot("K1ABC", Some("FN32"))]);
        }
        assert_eq!(app.dx_stations["K1ABC"].source, SpotSource::ExternalNetwork);
        app.add_decoded_message(decode("K1ABC", false, None))
            .await
            .unwrap();
        let row = &app.dx_stations["K1ABC"];
        assert_eq!(row.source, SpotSource::Both);
        assert_eq!(row.grid_square, None);
    }
}

#[tokio::test]
async fn native_gridless_decode_keeps_a_network_spot_grid() {
    for with_external in [false, true] {
        let mut app = fixture_app().await;
        app.merge_spot_groups(&[spot("K1ABC", Some("FN31"))]);
        if with_external {
            app.add_decoded_message(decode("K1ABC", true, None))
                .await
                .unwrap();
        }
        app.add_decoded_message(decode("K1ABC", false, None))
            .await
            .unwrap();
        let row = &app.dx_stations["K1ABC"];
        assert_eq!(row.source, SpotSource::Both);
        assert_eq!(row.grid_square.as_deref(), Some("FN31"));
    }
}

#[tokio::test]
async fn external_and_native_gridless_decodes_keep_their_own_grid() {
    for external in [false, true] {
        let mut app = fixture_app().await;
        app.add_decoded_message(decode("K1ABC", external, Some("FN31")))
            .await
            .unwrap();
        app.add_decoded_message(decode("K1ABC", external, None))
            .await
            .unwrap();
        assert_eq!(
            app.dx_stations["K1ABC"].grid_square.as_deref(),
            Some("FN31")
        );
    }
}

#[tokio::test]
async fn refresh_dx_need_passes_no_grid_after_the_upgrade() {
    #[derive(Default)]
    struct Recording(std::sync::Mutex<Vec<Option<String>>>);
    impl crate::dx_need::DxNeedLookup for Recording {
        fn lookup_need(
            &self,
            _: &str,
            _: Option<&'static str>,
            grid: Option<&str>,
            _: Option<&str>,
            _: f64,
            _: Option<&str>,
        ) -> crate::dx_need::DxNeedStatus {
            self.0.lock().unwrap().push(grid.map(str::to_string));
            Default::default()
        }
    }
    let mut app = fixture_app().await;
    app.add_decoded_message(decode("K1ABC", true, Some("FN31")))
        .await
        .unwrap();
    app.add_decoded_message(decode("K1ABC", false, None))
        .await
        .unwrap();
    let lookup = Recording::default();
    app.refresh_dx_need(Some(&lookup));
    assert_eq!(*lookup.0.lock().unwrap(), vec![None]);
}
