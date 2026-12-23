// PAN-571: `select_band` gives the plain front end's `band 40m` exactly the
// effects of the TUI's band keys (`band_up` / `band_down`).
use super::tests::{fixture_app, fixture_view};
use super::*;

async fn app_on(band: &str) -> App {
    let mut app = fixture_app().await;
    let idx = app.band_index_by_name(band).expect("band configured");
    if app.current_band_index != idx {
        app.select_band(idx);
    }
    assert_eq!(app.config.bands.bands[app.current_band_index].name, band);
    app.add_decoded_message(fixture_view("DL1ABC", -7))
        .await
        .unwrap();
    app
}

#[tokio::test]
async fn select_band_matches_band_up_effects() {
    // From 20M, `band 40m` lands on the 40M FT8 dial.
    let mut from_20 = app_on("20M").await;
    let i40 = from_20.band_index_by_name("40M").unwrap();
    assert_eq!(from_20.select_band(i40), 7_074_000);
    assert!(from_20.decoded_messages.is_empty());
    assert_eq!(from_20.commanded_dial.map(|(hz, _)| hz), Some(7_074_000));

    // Twins one band above 40M: `select_band(40M)` and `band_down()` agree on
    // every effect the band keys have.
    let mut chosen = app_on("30M").await;
    let mut keyed = app_on("30M").await;
    let seq_before = chosen.dial_command_seq;
    assert_eq!(keyed.dial_command_seq, seq_before);

    let chosen_dial = chosen.select_band(i40);
    let keyed_dial = keyed.band_down();
    assert_eq!(chosen_dial, 7_074_000);
    assert_eq!(keyed_dial, chosen_dial);
    assert_eq!(chosen.current_band_index, keyed.current_band_index);
    assert_eq!(
        chosen.station_info.operating_frequency,
        keyed.station_info.operating_frequency
    );
    assert!(chosen.decoded_messages.is_empty());
    assert!(keyed.decoded_messages.is_empty());
    assert_eq!(chosen.dx_stations.len(), keyed.dx_stations.len());
    assert_eq!(
        chosen.commanded_dial.map(|(hz, _)| hz),
        keyed.commanded_dial.map(|(hz, _)| hz)
    );
    assert_eq!(chosen.commanded_dial.map(|(hz, _)| hz), Some(7_074_000));
    assert_eq!(chosen.dial_command_seq, seq_before.wrapping_add(1));
    assert_eq!(keyed.dial_command_seq, chosen.dial_command_seq);
    let mut chosen_cache: Vec<_> = chosen.band_cache.keys().cloned().collect();
    let mut keyed_cache: Vec<_> = keyed.band_cache.keys().cloned().collect();
    chosen_cache.sort();
    keyed_cache.sort();
    assert_eq!(chosen_cache, keyed_cache);
    assert_eq!(chosen_cache, vec!["30M".to_string()]);
}

#[tokio::test]
async fn band_index_by_name_is_case_insensitive() {
    let app = fixture_app().await;
    let i20 = app.band_index_by_name("20M").expect("20M configured");
    assert_eq!(app.config.bands.bands[i20].name, "20M");
    assert_eq!(app.band_index_by_name("20m"), Some(i20));
    assert_eq!(app.band_index_by_name("21m"), None);
    assert_eq!(app.band_index_by_name(""), None);
}
