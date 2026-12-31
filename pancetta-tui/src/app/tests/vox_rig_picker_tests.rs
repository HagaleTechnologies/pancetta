// PAN-618: the live rig picker offers VOX after CM108, and a VOX bookmark
// saves from the form and loads back into it.
use super::*;
use pancetta_config::rig::{PttMethod, RigBookmark};

/// One more Down after CM108 selects VOX (shown as `VOX`); the form's
/// method saves into a bookmark, and loading that bookmark restores VOX.
#[test]
fn rig_picker_round_trips_a_vox_bookmark() {
    let mut state = RigSelectionState {
        model: "FTdx10".to_string(),
        available_ports: vec!["COM3".to_string()],
        selected_baud_idx: 3, // 38400
        selected_ptt_idx: 4,  // CM108
        active_field: RigField::Ptt,
        ..Default::default()
    };
    assert_eq!(state.selected_ptt(), PttMethod::Cm108);
    state.move_down();
    assert_eq!(state.selected_ptt_idx, 5);
    assert_eq!(state.selected_ptt(), PttMethod::Vox);
    assert_eq!(crate::presentation::ptt_label(&state.selected_ptt()), "VOX");
    // VOX is the last choice: Down stays on it.
    state.move_down();
    assert_eq!(state.selected_ptt(), PttMethod::Vox);

    // F3 builds the bookmark from these form getters.
    let saved = RigBookmark {
        name: "Vox".to_string(),
        model: state.model.clone(),
        port: state.selected_port(),
        baud_rate: state.selected_baud(),
        ptt_method: state.selected_ptt(),
    };
    assert_eq!(saved.ptt_method, PttMethod::Vox);

    let mut reloaded = RigSelectionState {
        model: "Unchanged".to_string(),
        selected_ptt_idx: 1, // Cat
        bookmarks: vec![saved],
        ..Default::default()
    };
    assert_eq!(reloaded.load_bookmark(0), Ok(()));
    assert_eq!(reloaded.model, "FTdx10");
    assert_eq!(reloaded.selected_port(), "COM3");
    assert_eq!(reloaded.selected_baud(), 38400);
    assert_eq!(reloaded.selected_ptt_idx, 5);
    assert_eq!(reloaded.selected_ptt(), PttMethod::Vox);
}
