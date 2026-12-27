use super::*;
use serde_json::json;

fn field(name: &str, value: &str) -> String {
    format!("<{name}:{}>{value}", value.len())
}
fn rec(
    call: &str,
    date: &str,
    band: &str,
    freq: &str,
    grid: &str,
    state: &str,
    extra: &str,
) -> String {
    format!(
        "{}{}{}{}{}{}{}<EOR>",
        field("CALL", call),
        field("QSO_DATE", date),
        field("BAND", band),
        field("FREQ", freq),
        field("GRIDSQUARE", grid),
        field("STATE", state),
        extra
    )
}
fn stats(text: &str, since: Option<jiff::civil::Date>) -> LogStats {
    let p = AdifProcessor::new();
    log_stats(&p, &p.parse_bytes(text.as_bytes()), since)
}
fn fixture() -> String {
    [
        rec(
            "K1ABC",
            "20260110",
            "20m",
            "",
            "FN42",
            "MA",
            "<QSL_RCVD:1>Y",
        ),
        rec("W5XYZ", "20260610", "20m", "", "EM12ab", "tx", ""),
        rec(
            "JA1AAA",
            "20260611",
            "20m",
            "",
            "PM95",
            "",
            "<lotw_qsl_rcvd:1>v",
        ),
        rec("DL1ZZZ", "20260612", "", "7.074", "JO62", "", ""),
    ]
    .concat()
}
#[test]
fn band_rows_count_qsos_calls_and_entities() {
    let s = stats(&fixture(), None);
    assert_eq!(s.total.qsos, 4);
    assert_eq!(s.bands[0].band, "40m");
    assert_eq!(s.bands[1].band, "20m");
    assert_eq!(s.bands[1].tally.entities.worked, 2);
    assert_eq!(s.bands[1].tally.qsos, 3);
}
#[test]
fn an_item_is_confirmed_when_any_qso_that_worked_it_is() {
    let seven = [
        rec("K1ABC", "20260110", "20m", "", "", "", "<QSL_RCVD:1>Y"),
        rec(
            "JA1AAA",
            "20260110",
            "20m",
            "",
            "",
            "",
            "<EQSL_QSL_RCVD:1>Y",
        ),
        rec("DL1ZZZ", "20260110", "40m", "", "", "", ""),
        rec(
            "DL2ZZZ",
            "20260110",
            "20m",
            "",
            "",
            "",
            "<LOTW_QSL_RCVD:1>V",
        ),
        rec("G4AAA", "20260110", "20m", "", "", "", "<QSL_RCVD:1>N"),
        rec("VK2AAA", "20260110", "20m", "", "", "", ""),
        rec("Q9QQQ", "20260110", "20m", "", "", "", ""),
    ]
    .concat();
    assert_eq!(
        stats(&seven, None).total.entities,
        Count {
            worked: 5,
            confirmed: 2
        }
    );
    let text = [
        rec("K1ABC", "20260110", "20m", "", "FN42", "MA", ""),
        rec(
            "K1ABC",
            "20260111",
            "40m",
            "",
            "FN42",
            "MA",
            "<QSL_RCVD:1>Y",
        ),
    ]
    .concat();
    let s = stats(&text, None);
    assert_eq!(
        s.total.entities,
        Count {
            worked: 1,
            confirmed: 1
        }
    );
    assert_eq!(s.bands[0].tally.entities.confirmed, 1);
    assert_eq!(s.bands[1].tally.entities.confirmed, 0);
}
#[test]
fn json_shape_is_stable() {
    let s = stats(&fixture(), None);
    assert_eq!(
        serde_json::to_value(&s).unwrap(),
        json!({"since":null,"unreadable":0,"total":{"qsos":4,"calls":4,"entities":{"worked":3,"confirmed":2},"grids":{"worked":4,"confirmed":2},"states":{"worked":2,"confirmed":1}},"unknown_band_qsos":0,"bands":[{"band":"40m","qsos":1,"calls":1,"entities":{"worked":1,"confirmed":0},"grids":{"worked":1,"confirmed":0},"states":{"worked":0,"confirmed":0}},{"band":"20m","qsos":3,"calls":3,"entities":{"worked":2,"confirmed":2},"grids":{"worked":3,"confirmed":2},"states":{"worked":2,"confirmed":1}}]})
    );
}
#[test]
fn since_is_an_inclusive_utc_date() {
    let d = jiff::civil::date(2026, 6, 10);
    let s = stats(&fixture(), Some(d));
    assert_eq!(s.total.qsos, 3);
    assert_eq!(s.bands[1].tally.qsos, 2);
    let boundary = ["20260531", "20260601", "20260602"]
        .iter()
        .map(|date| rec("K1ABC", date, "20m", "", "", "", ""))
        .collect::<String>();
    assert_eq!(
        stats(&boundary, Some(jiff::civil::date(2026, 6, 1)))
            .total
            .qsos,
        2
    );
}
#[test]
fn unreadable_records_are_skipped_like_export() {
    let text = format!(
        "{}<CALL:5>W1BAD<EOR><QSO_DATE:8>20260101<EOR><CALL:5>W5XY",
        fixture()
    );
    let p = AdifProcessor::new();
    let parsed = p.parse_bytes(text.as_bytes());
    let s = log_stats(&p, &parsed, None);
    let e = crate::adif_export::plan_export(&p, &parsed, &ExportFilter::default());
    assert_eq!(s.unreadable, e.unreadable);
    assert_eq!(s.total.qsos, 4);
}
#[test]
fn grids_count_the_first_four_characters_of_valid_locators() {
    let text = ["EM12ab", "em12", "FN", "FN3", "ZZ99", "ABCD", ""]
        .iter()
        .map(|g| rec("K1ABC", "20260110", "20m", "", g, "", ""))
        .collect::<String>();
    assert_eq!(stats(&text, None).total.grids.worked, 1);
}
#[test]
fn states_count_only_us_calls_with_a_valid_code() {
    let text = [
        ("K1ABC", "ma"),
        ("KH6XX", "HI"),
        ("KP4AA", "PR"),
        ("VE3AAA", "ON"),
        ("DL1ZZZ", "MA"),
        ("W1AW", "Mass"),
    ]
    .iter()
    .map(|(c, s)| rec(c, "20260110", "20m", "", "", s, ""))
    .collect::<String>();
    assert_eq!(stats(&text, None).total.states.worked, 3);
}
#[test]
fn band_comes_from_band_then_freq_and_unknown_counts_in_the_total_only() {
    let text = [
        rec("K1ABC", "20260110", "", "7.074", "", "", ""),
        rec("W5XYZ", "20260110", "", "0", "", "", ""),
    ]
    .concat();
    let s = stats(&text, None);
    assert_eq!(s.bands[0].band, "40m");
    assert_eq!(s.unknown_band_qsos, 1);
    assert_eq!(s.total.qsos, 2);
    assert!(s
        .text_lines()
        .iter()
        .any(|line| line == "1 QSO has no known band; counted in the total only."));
}
#[test]
fn bands_follow_band_order_then_name() {
    let text = ["70cm", "160m", "23cm", "20m"]
        .iter()
        .map(|b| rec("K1ABC", "20260110", b, "", "", "", ""))
        .collect::<String>();
    let s = stats(&text, None);
    assert_eq!(
        s.bands.iter().map(|b| b.band.as_str()).collect::<Vec<_>>(),
        vec!["160m", "20m", "70cm", "23cm"]
    );
}
#[test]
fn total_counts_across_bands_not_the_sum_of_rows() {
    let text = [
        rec("K1ABC", "20260110", "20m", "", "FN42", "MA", ""),
        rec(
            "K1ABC",
            "20260111",
            "40m",
            "",
            "FN42",
            "MA",
            "<QSL_RCVD:1>Y",
        ),
    ]
    .concat();
    let s = stats(&text, None);
    for count in [s.total.entities, s.total.grids, s.total.states] {
        assert_eq!(
            count,
            Count {
                worked: 1,
                confirmed: 1
            }
        );
    }
    for count in [
        s.bands[1].tally.entities,
        s.bands[1].tally.grids,
        s.bands[1].tally.states,
    ] {
        assert_eq!(
            count,
            Count {
                worked: 1,
                confirmed: 0
            }
        );
    }
}
#[test]
fn text_lines_pin_the_report_wording() {
    let with_unknown = [fixture(), rec("K1ABC", "20260110", "", "", "", "", "")].concat();
    let lines = stats(&with_unknown, None).text_lines();
    assert_eq!(
        lines[2],
        "1 QSO has no known band; counted in the total only."
    );
    let s = stats(&fixture(), None);
    assert_eq!(
        s.text_lines()[0],
        "40m: 1 QSO, 1 call, 1 entity (0 confirmed), 1 grid (0 confirmed), 0 states (0 confirmed)"
    );
    assert_eq!(s.text_lines()[1],"20m: 3 QSOs, 3 calls, 2 entities (2 confirmed), 3 grids (2 confirmed), 2 states (1 confirmed)");
}
