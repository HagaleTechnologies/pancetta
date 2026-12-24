// PAN-590. `[ui.dx_hunter] show_network_spots` reaches the TUI's config
// (which seeds `App` for both the TUI and `--plain`).
use super::*;
use crate::coordinator::session_state::SessionRecord;

#[test]
fn tui_ui_config_carries_show_network_spots() {
    let mut ui = pancetta_config::ui::UiConfig::default();
    let tui = tui_ui_config(&ui, &SessionRecord::default());
    assert!(
        !tui.dx_hunter.show_network_spots,
        "the default config keeps network-only rows hidden"
    );

    ui.dx_hunter.show_network_spots = true;
    let tui = tui_ui_config(&ui, &SessionRecord::default());
    assert!(tui.dx_hunter.show_network_spots);
}
