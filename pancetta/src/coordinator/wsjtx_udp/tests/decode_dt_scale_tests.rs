use super::*;
use crate::coordinator::wsjtx_dt::test_support::{backend_decodes, synthesized_ft8_window};
#[test]
fn punctual_station_sends_zero_on_either_backend() {
    for (_, d) in backend_decodes(&synthesized_ft8_window("CQ DL1ABC JO31", 1450.0, 0.5)) {
        if d.text != "CQ DL1ABC JO31" {
            continue;
        }
        let OutMsg::Decode { delta_time, .. } =
            decode_to_msg(&d, pancetta_config::OperatingMode::Ft8).unwrap()
        else {
            panic!()
        };
        assert!(delta_time.abs() <= 0.1);
    }
}
