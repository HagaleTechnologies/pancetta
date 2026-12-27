// PAN-577. grid_bearing at north, south and across the date line.
use super::*;

#[test]
fn due_north_is_zero_and_due_south_is_180() {
    assert_eq!(grid_bearing("FN31", "FN32").unwrap(), 0.0);
    assert!((grid_bearing("FN32", "FN31").unwrap() - 180.0).abs() < 1e-9);
}

#[test]
fn just_west_of_north_stays_below_360_and_just_east_is_above_zero() {
    let west = grid_bearing("EM10mm", "EN10lm").unwrap();
    assert!(
        (359.0..360.0).contains(&west),
        "EM10mm -> EN10lm should sit just west of north: {west}"
    );
    assert!((west - 359.6352).abs() < 1e-3, "{west}");

    let east = grid_bearing("EM10mm", "EN10nm").unwrap();
    assert!(
        (0.0..1.0).contains(&east),
        "EM10mm -> EN10nm should sit just east of north: {east}"
    );
    assert!((east - 0.3648).abs() < 1e-3, "{east}");
}

#[test]
fn date_line_short_path_goes_the_short_way() {
    let cases = [
        ("RQ55", "AQ55", 80.3124),
        ("AQ55", "RQ55", 279.6876),
        ("BL11", "RF70", 203.2909),
        ("PM95", "BP51", 35.7733),
    ];
    for (home, remote, expected) in cases {
        let bearing = grid_bearing(home, remote).unwrap();
        assert!(
            (bearing - expected).abs() < 1e-3,
            "{home} -> {remote}: {bearing} vs {expected}"
        );
    }
}

#[test]
fn every_bearing_is_in_zero_to_360() {
    for a in b'A'..=b'R' {
        for b in b'A'..=b'R' {
            let field = format!("{}{}", a as char, b as char);
            let bearing = grid_bearing("EM10", &field)
                .unwrap_or_else(|e| panic!("{field} should parse: {e}"));
            assert!(
                (0.0..360.0).contains(&bearing),
                "EM10 -> {field}: {bearing}"
            );
        }
    }
}
