//! The `Action` every TUI key resolves to (PAN-327).
//!
//! `keymap::resolve` maps a key event to exactly one `Action` through the
//! chords on the `KEYBINDINGS` rows; `TuiRunner::handle_key_event` then runs
//! `match action`. Each variant's doc names the key and the legacy behaviour.
//! Dialog chords and character-entry rules resolve through the same enum.

/// One operator intent a key press can trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Shift+Q: halt the station without exiting (PAN-113, any modifiers).
    EmergencyStop,
    /// `q`: open the quit-confirm modal.
    OpenQuitConfirm,
    /// `?`: toggle the help overlay.
    ToggleHelp,
    /// `d`: open the audio device picker.
    OpenDevicePicker,
    /// `i`: open the rig config form and re-enumerate serial ports.
    OpenRigPicker,
    /// Shift+W: open the watchlist modal, pre-filled from DX Hunter.
    OpenWatchlistModal,
    /// Shift+E: open the never-call modal, pre-filled from the focused row
    /// (PAN-589). Add only; it never removes an entry.
    OpenNeverCallModal,
    /// Shift+F: open the dial-frequency / split modal.
    OpenFreqModal,
    /// `o`: open the TX-audio-offset modal.
    OpenOffsetModal,
    /// `/`: enter compose (free-text TX) mode.
    EnterCompose,
    /// Enter on Band Activity or QSO Status: hint toward compose.
    ComposeHint,
    /// Shift+D: open the diagnostics overlay at the newest event.
    OpenDiagnostics,
    /// Shift+S: open the station-health overlay.
    OpenHealth,
    /// Shift+R: open the Recent-QSOs overlay at the newest entry.
    OpenRecentQsos,
    /// `w`, or Enter on DX Hunter: open the Why overlay.
    OpenWhy,
    /// Esc while the operator-stop banner shows: clear it.
    ClearStopBanner,
    /// Esc while zoomed and no stop banner: clear zoom.
    ClearZoom,
    /// `z`: toggle zoom of the focused panel.
    ToggleZoom,
    /// `!`: acknowledge visible yellow readiness warnings (PAN-89).
    AckReadiness,
    /// Tab: clear zoom and focus the next panel.
    NextPanel,
    /// Shift+Tab: focus the previous panel (zoom kept).
    PrevPanel,
    /// Up on QSO Status: move the QSO cursor up.
    QsoCursorUp,
    /// Down on QSO Status: move the QSO cursor down.
    QsoCursorDown,
    /// Up elsewhere: previous list item (Callers re-clamps).
    ListUp,
    /// Down elsewhere: next list item (Callers re-clamps).
    ListDown,
    /// Home / `<` / `,`: jump to newest (realtime).
    JumpNewest,
    /// End / `>` / `.`: jump to oldest.
    JumpOldest,
    /// PgUp: page the focused list up.
    ListPageUp,
    /// PgDn: page the focused list down.
    ListPageDown,
    /// `1`: focus Band Activity.
    FocusBandActivity,
    /// `2`: focus QSO Status.
    FocusQsoStatus,
    /// `3`: focus Callers.
    FocusCallers,
    /// `4`: focus DX Hunter.
    FocusDxHunter,
    /// `5`: focus TX Placement.
    FocusTxPlacement,
    /// `v`: cycle the active view forward.
    CycleViewForward,
    /// `V`: cycle the active view backward.
    CycleViewBack,
    /// Left on Callers: previous reply step.
    PrevReplyStep,
    /// Right on Callers: next reply step.
    NextReplyStep,
    /// Left on TxPlacement: previous ranked slice.
    PlacementCursorLeft,
    /// Right on TxPlacement: next ranked slice.
    PlacementCursorRight,
    /// `[` / Left elsewhere: TX offset -50 Hz (floor 200).
    TxOffsetDown,
    /// `]` / Right elsewhere: TX offset +50 Hz (cap 2900).
    TxOffsetUp,
    /// `=`: band up (reverts split).
    BandUp,
    /// `-` / `_`: band down (reverts split).
    BandDown,
    /// `c`: start CQ at the current TX offset.
    StartCq,
    /// `s`: stop CQ.
    StopCq,
    /// `h`: halt the current TX.
    HaltTx,
    /// `p`: toggle PTT (refused while TX is Disabled).
    TogglePtt,
    /// Shift+T: toggle a tune carrier (refused while TX is Disabled).
    ToggleTune,
    /// `t`: find and hold the best TX offset.
    FindClearOffset,
    /// `u`: force a TX-offset nudge in Auto (PAN-72).
    NudgeTxOffset,
    /// `f`: toggle TX-frequency mode Hold / Auto.
    ToggleTxFreqMode,
    /// `g`: cycle the TX policy.
    CycleTxPolicy,
    /// `G`: save the receive gain preset for this band.
    SaveGainPreset,
    /// `a`: toggle autonomous mode (clears the stop banner).
    ToggleAutonomous,
    /// Shift+P: pause / resume autonomous.
    ToggleAutonomousPause,
    /// Shift+M: cycle the operating mode.
    CycleOperatingMode,
    /// `e`: cycle the decode-effort preset.
    CycleDecodeEffort,
    /// Shift+H on DX Hunter: engage Hound on the selected station.
    EngageHound,
    /// Shift+H elsewhere: hint to focus DX Hunter.
    HoundFocusHint,
    /// Shift+X: toggle Fox mode.
    ToggleFoxMode,
    /// `r` on QSO Status: re-send the selected QSO's last TX.
    ResendLastTx,
    /// `r` elsewhere: hint to focus QSO Status.
    ResendFocusHint,
    /// bare `k`: abort the selected QSO (PAN-21).
    AbortSelectedQso,
    /// Space: call or reply to the selected station.
    CallOrReplySelected,
    /// Enter on Callers: reply at the shown step.
    ReplyToSelectedCaller,
    /// Enter on TxPlacement: park at the selected slice.
    ParkAtPlacement,
    /// `m`: toggle monitoring.
    ToggleMonitoring,
    /// `x`: arm, then confirm, clearing decodes.
    ClearDecodes,
    /// OutOfBandAck Enter, OutOfBandAck Esc: ack out of band.
    AckOutOfBand,
    /// QuitConfirm Char('y'), QuitConfirm Char('Y'), QuitConfirm Enter: confirm quit.
    ConfirmQuit,
    /// QuitConfirm Char('n'), QuitConfirm Char('N'), QuitConfirm Esc, QuitConfirm Char('q'): cancel quit.
    CancelQuit,
    /// Help Up: help scroll up.
    HelpScrollUp,
    /// Help Down: help scroll down.
    HelpScrollDown,
    /// Help PageUp: help page up.
    HelpPageUp,
    /// Help PageDown: help page down.
    HelpPageDown,
    /// Help Home: help top.
    HelpTop,
    /// Help End: help bottom.
    HelpBottom,
    /// DevicePicker Esc: cancel device picker.
    CancelDevicePicker,
    /// DevicePicker Tab, DevicePicker BackTab: device picker switch list.
    DevicePickerSwitchList,
    /// DevicePicker Up: device picker up.
    DevicePickerUp,
    /// DevicePicker Down: device picker down.
    DevicePickerDown,
    /// DevicePicker Enter: apply devices.
    ApplyDevices,
    /// RigBookmarkName Esc: cancel bookmark name.
    CancelBookmarkName,
    /// RigBookmarkName Backspace: bookmark name backspace.
    BookmarkNameBackspace,
    /// RigBookmarkName character input: bookmark name char.
    BookmarkNameChar(char),
    /// RigBookmarkName Enter: save bookmark.
    SaveBookmark,
    /// RigBookmarkList Esc: cancel bookmark list.
    CancelBookmarkList,
    /// RigBookmarkList Up: bookmark list up.
    BookmarkListUp,
    /// RigBookmarkList Down: bookmark list down.
    BookmarkListDown,
    /// RigBookmarkList Enter: load bookmark.
    LoadBookmark,
    /// RigBookmarkList Char('x'): delete bookmark.
    DeleteBookmark,
    /// RigForm Esc: cancel rig picker.
    CancelRigPicker,
    /// RigForm Tab: rig next field.
    RigNextField,
    /// RigForm Up: rig field up.
    RigFieldUp,
    /// RigForm Down: rig field down.
    RigFieldDown,
    /// RigForm Backspace: rig model backspace.
    RigModelBackspace,
    /// RigForm character input: rig model char.
    RigModelChar(char),
    /// RigForm F(2): open bookmark list.
    OpenBookmarkList,
    /// RigForm F(3): start bookmark name.
    StartBookmarkName,
    /// RigForm Enter: apply rig.
    ApplyRig,
    /// WatchlistModal Esc: close watchlist modal.
    CloseWatchlistModal,
    /// WatchlistModal Backspace: watchlist backspace.
    WatchlistBackspace,
    /// WatchlistModal character input: watchlist char.
    WatchlistChar(char),
    /// WatchlistModal Enter: submit watchlist.
    SubmitWatchlist,
    /// NeverCallModal Esc: close never-call modal (PAN-589).
    CloseNeverCallModal,
    /// NeverCallModal Backspace: never-call backspace.
    NeverCallBackspace,
    /// NeverCallModal character input: never-call char.
    NeverCallChar(char),
    /// NeverCallModal Enter: submit never-call entry.
    SubmitNeverCall,
    /// FreqModal Esc: cancel freq modal.
    CancelFreqModal,
    /// FreqModal Tab, FreqModal BackTab: freq modal switch field.
    FreqModalSwitchField,
    /// FreqModal character input: freq modal char.
    FreqModalChar(char),
    /// FreqModal Backspace: freq modal backspace.
    FreqModalBackspace,
    /// FreqModal Enter: submit freq modal.
    SubmitFreqModal,
    /// OffsetModal Esc: cancel offset modal.
    CancelOffsetModal,
    /// OffsetModal character input: offset modal char.
    OffsetModalChar(char),
    /// OffsetModal Backspace: offset modal backspace.
    OffsetModalBackspace,
    /// OffsetModal Enter: submit offset modal.
    SubmitOffsetModal,
    /// Compose Esc: cancel compose.
    CancelCompose,
    /// Compose Enter: send compose.
    SendCompose,
    /// Compose Backspace: compose backspace.
    ComposeBackspace,
    /// Compose character input: compose char.
    ComposeChar(char),
    /// Diagnostics Esc, Diagnostics Char('D'): close diagnostics.
    CloseDiagnostics,
    /// Diagnostics Up: diagnostics up.
    DiagnosticsUp,
    /// Diagnostics Down: diagnostics down.
    DiagnosticsDown,
    /// Health Esc, Health Char('S'): close health.
    CloseHealth,
    /// Health Up: health scroll up.
    HealthScrollUp,
    /// Health Down: health scroll down.
    HealthScrollDown,
    /// Health PageUp: health page up.
    HealthPageUp,
    /// Health PageDown: health page down.
    HealthPageDown,
    /// Health Home: health top.
    HealthTop,
    /// Health End: health bottom.
    HealthBottom,
    /// RecentQsos Esc, RecentQsos Char('R'): close recent qsos.
    CloseRecentQsos,
    /// RecentQsos Up: recent qsos up.
    RecentQsosUp,
    /// RecentQsos Down: recent qsos down.
    RecentQsosDown,
    /// Why Esc, Why Char('w'): close why.
    CloseWhy,
    /// Why Up: why up.
    WhyUp,
    /// Why Down: why down.
    WhyDown,
    /// Shift+L: look up the focused callsign on QRZ.
    LookupSelectedStation,
    /// `{` with the waterfall focused: lower its display gain 1 dB (PAN-389).
    WaterfallGainDown,
    /// `}` with the waterfall focused: raise its display gain 1 dB (PAN-389).
    WaterfallGainUp,
    /// `b` with the waterfall focused: next waterfall palette (PAN-389).
    CycleWaterfallPaletteForward,
    /// `B` with the waterfall focused: previous waterfall palette (PAN-389).
    CycleWaterfallPaletteBack,
    /// `{`, `}`, `b` or `B` with another panel focused: explain that the
    /// waterfall must be focused first (PAN-389).
    WaterfallFocusHint,
    /// F7: lower TX audio drive by 1 dB.
    TxDriveDown,
    /// F8: raise TX audio drive by 1 dB.
    TxDriveUp,
    /// F9: toggle the selected band between automatic and manual TX drive.
    ToggleTxDriveMode,
    /// Shift+C: calibrate this band with a keyed carrier.
    CalibrateTxDrive,
    /// `n` with Band Activity focused: cycle the display filter preset
    /// all → needed → not worked → CQ only (PAN-566).
    CycleBandFilter,
    /// `Shift+N` with Band Activity focused: open the filter-text prompt (PAN-566).
    OpenBandFilterPrompt,
    /// `Esc` with a Band Activity filter on: clear preset and text (PAN-566).
    ClearBandFilter,
    /// `n` or `Shift+N` with another panel focused: explain that Band
    /// Activity must be focused first (PAN-566).
    BandFilterFocusHint,
    /// A typed character in the Band Activity filter prompt (PAN-566).
    BandFilterChar(char),
    /// Backspace in the Band Activity filter prompt (PAN-566).
    BandFilterBackspace,
    /// Enter in the Band Activity filter prompt: close it, keep the text (PAN-566).
    KeepBandFilterText,
    /// Esc in the Band Activity filter prompt: close it and restore the text
    /// and cursor from when it opened (PAN-566).
    CancelBandFilterPrompt,
    /// Shift+Y: open the PSKReporter heard-by view (PAN-569).
    OpenHeardBy,
    /// HeardBy Esc, HeardBy Char('Y'): close the heard-by view.
    CloseHeardBy,
    /// HeardBy Up: scroll the heard-by rows up.
    HeardByUp,
    /// HeardBy Down: scroll the heard-by rows down.
    HeardByDown,
    /// `n` with DX Hunter focused: show or hide rows for stations only
    /// cqdx.io or the DX cluster reported, for the session (PAN-590).
    ToggleNetworkSpots,
    /// Shift+J: open the CQ modifier prompt (PAN-573).
    OpenCqModifierPrompt,
    /// A typed character in the CQ modifier prompt (PAN-573).
    CqModifierChar(char),
    /// Backspace in the CQ modifier prompt (PAN-573).
    CqModifierBackspace,
    /// Enter in the CQ modifier prompt: validate and keep the text, or clear
    /// the modifier when blank (PAN-573).
    KeepCqModifierText,
    /// Esc in the CQ modifier prompt: close it, stored modifier unchanged
    /// (PAN-573).
    CancelCqModifierPrompt,
}

impl Action {
    /// Every variant once, in declaration order (`ALL[i].ordinal() == i`).
    pub const ALL: [Action; 166] = [
        Action::EmergencyStop,
        Action::OpenQuitConfirm,
        Action::ToggleHelp,
        Action::OpenDevicePicker,
        Action::OpenRigPicker,
        Action::OpenWatchlistModal,
        Action::OpenNeverCallModal,
        Action::OpenFreqModal,
        Action::OpenOffsetModal,
        Action::EnterCompose,
        Action::ComposeHint,
        Action::OpenDiagnostics,
        Action::OpenHealth,
        Action::OpenRecentQsos,
        Action::OpenWhy,
        Action::ClearStopBanner,
        Action::ClearZoom,
        Action::ToggleZoom,
        Action::AckReadiness,
        Action::NextPanel,
        Action::PrevPanel,
        Action::QsoCursorUp,
        Action::QsoCursorDown,
        Action::ListUp,
        Action::ListDown,
        Action::JumpNewest,
        Action::JumpOldest,
        Action::ListPageUp,
        Action::ListPageDown,
        Action::FocusBandActivity,
        Action::FocusQsoStatus,
        Action::FocusCallers,
        Action::FocusDxHunter,
        Action::FocusTxPlacement,
        Action::CycleViewForward,
        Action::CycleViewBack,
        Action::PrevReplyStep,
        Action::NextReplyStep,
        Action::PlacementCursorLeft,
        Action::PlacementCursorRight,
        Action::TxOffsetDown,
        Action::TxOffsetUp,
        Action::BandUp,
        Action::BandDown,
        Action::StartCq,
        Action::StopCq,
        Action::HaltTx,
        Action::TogglePtt,
        Action::ToggleTune,
        Action::FindClearOffset,
        Action::NudgeTxOffset,
        Action::ToggleTxFreqMode,
        Action::CycleTxPolicy,
        Action::SaveGainPreset,
        Action::ToggleAutonomous,
        Action::ToggleAutonomousPause,
        Action::CycleOperatingMode,
        Action::CycleDecodeEffort,
        Action::EngageHound,
        Action::HoundFocusHint,
        Action::ToggleFoxMode,
        Action::ResendLastTx,
        Action::ResendFocusHint,
        Action::AbortSelectedQso,
        Action::CallOrReplySelected,
        Action::ReplyToSelectedCaller,
        Action::ParkAtPlacement,
        Action::ToggleMonitoring,
        Action::ClearDecodes,
        Action::AckOutOfBand,
        Action::ConfirmQuit,
        Action::CancelQuit,
        Action::HelpScrollUp,
        Action::HelpScrollDown,
        Action::HelpPageUp,
        Action::HelpPageDown,
        Action::HelpTop,
        Action::HelpBottom,
        Action::CancelDevicePicker,
        Action::DevicePickerSwitchList,
        Action::DevicePickerUp,
        Action::DevicePickerDown,
        Action::ApplyDevices,
        Action::CancelBookmarkName,
        Action::BookmarkNameBackspace,
        Action::BookmarkNameChar('a'),
        Action::SaveBookmark,
        Action::CancelBookmarkList,
        Action::BookmarkListUp,
        Action::BookmarkListDown,
        Action::LoadBookmark,
        Action::DeleteBookmark,
        Action::CancelRigPicker,
        Action::RigNextField,
        Action::RigFieldUp,
        Action::RigFieldDown,
        Action::RigModelBackspace,
        Action::RigModelChar('a'),
        Action::OpenBookmarkList,
        Action::StartBookmarkName,
        Action::ApplyRig,
        Action::CloseWatchlistModal,
        Action::WatchlistBackspace,
        Action::WatchlistChar('a'),
        Action::SubmitWatchlist,
        Action::CloseNeverCallModal,
        Action::NeverCallBackspace,
        Action::NeverCallChar('a'),
        Action::SubmitNeverCall,
        Action::CancelFreqModal,
        Action::FreqModalSwitchField,
        Action::FreqModalChar('a'),
        Action::FreqModalBackspace,
        Action::SubmitFreqModal,
        Action::CancelOffsetModal,
        Action::OffsetModalChar('a'),
        Action::OffsetModalBackspace,
        Action::SubmitOffsetModal,
        Action::CancelCompose,
        Action::SendCompose,
        Action::ComposeBackspace,
        Action::ComposeChar('a'),
        Action::CloseDiagnostics,
        Action::DiagnosticsUp,
        Action::DiagnosticsDown,
        Action::CloseHealth,
        Action::HealthScrollUp,
        Action::HealthScrollDown,
        Action::HealthPageUp,
        Action::HealthPageDown,
        Action::HealthTop,
        Action::HealthBottom,
        Action::CloseRecentQsos,
        Action::RecentQsosUp,
        Action::RecentQsosDown,
        Action::CloseWhy,
        Action::WhyUp,
        Action::WhyDown,
        Action::LookupSelectedStation,
        Action::WaterfallGainDown,
        Action::WaterfallGainUp,
        Action::CycleWaterfallPaletteForward,
        Action::CycleWaterfallPaletteBack,
        Action::WaterfallFocusHint,
        Action::TxDriveDown,
        Action::TxDriveUp,
        Action::ToggleTxDriveMode,
        Action::CalibrateTxDrive,
        Action::CycleBandFilter,
        Action::OpenBandFilterPrompt,
        Action::ClearBandFilter,
        Action::BandFilterFocusHint,
        Action::BandFilterChar('a'),
        Action::BandFilterBackspace,
        Action::KeepBandFilterText,
        Action::CancelBandFilterPrompt,
        Action::OpenHeardBy,
        Action::CloseHeardBy,
        Action::HeardByUp,
        Action::HeardByDown,
        Action::ToggleNetworkSpots,
        Action::OpenCqModifierPrompt,
        Action::CqModifierChar('a'),
        Action::CqModifierBackspace,
        Action::KeepCqModifierText,
        Action::CancelCqModifierPrompt,
    ];

    /// Position in [`Action::ALL`]. Exhaustive with no `_` arm, so a new
    /// variant fails to compile until it gets an ordinal, and the
    /// `all_lists_every_variant_once` test fails until `ALL` lists it.
    pub const fn ordinal(self) -> usize {
        match self {
            Action::EmergencyStop => 0,
            Action::OpenQuitConfirm => 1,
            Action::ToggleHelp => 2,
            Action::OpenDevicePicker => 3,
            Action::OpenRigPicker => 4,
            Action::OpenWatchlistModal => 5,
            Action::OpenNeverCallModal => 6,
            Action::OpenFreqModal => 7,
            Action::OpenOffsetModal => 8,
            Action::EnterCompose => 9,
            Action::ComposeHint => 10,
            Action::OpenDiagnostics => 11,
            Action::OpenHealth => 12,
            Action::OpenRecentQsos => 13,
            Action::OpenWhy => 14,
            Action::ClearStopBanner => 15,
            Action::ClearZoom => 16,
            Action::ToggleZoom => 17,
            Action::AckReadiness => 18,
            Action::NextPanel => 19,
            Action::PrevPanel => 20,
            Action::QsoCursorUp => 21,
            Action::QsoCursorDown => 22,
            Action::ListUp => 23,
            Action::ListDown => 24,
            Action::JumpNewest => 25,
            Action::JumpOldest => 26,
            Action::ListPageUp => 27,
            Action::ListPageDown => 28,
            Action::FocusBandActivity => 29,
            Action::FocusQsoStatus => 30,
            Action::FocusCallers => 31,
            Action::FocusDxHunter => 32,
            Action::FocusTxPlacement => 33,
            Action::CycleViewForward => 34,
            Action::CycleViewBack => 35,
            Action::PrevReplyStep => 36,
            Action::NextReplyStep => 37,
            Action::PlacementCursorLeft => 38,
            Action::PlacementCursorRight => 39,
            Action::TxOffsetDown => 40,
            Action::TxOffsetUp => 41,
            Action::BandUp => 42,
            Action::BandDown => 43,
            Action::StartCq => 44,
            Action::StopCq => 45,
            Action::HaltTx => 46,
            Action::TogglePtt => 47,
            Action::ToggleTune => 48,
            Action::CalibrateTxDrive => 147,
            Action::CycleBandFilter => 148,
            Action::OpenBandFilterPrompt => 149,
            Action::ClearBandFilter => 150,
            Action::BandFilterFocusHint => 151,
            Action::BandFilterChar(_) => 152,
            Action::BandFilterBackspace => 153,
            Action::KeepBandFilterText => 154,
            Action::CancelBandFilterPrompt => 155,
            Action::FindClearOffset => 49,
            Action::NudgeTxOffset => 50,
            Action::ToggleTxFreqMode => 51,
            Action::CycleTxPolicy => 52,
            Action::SaveGainPreset => 53,
            Action::ToggleAutonomous => 54,
            Action::ToggleAutonomousPause => 55,
            Action::LookupSelectedStation => 138,
            Action::CycleOperatingMode => 56,
            Action::CycleDecodeEffort => 57,
            Action::EngageHound => 58,
            Action::HoundFocusHint => 59,
            Action::ToggleFoxMode => 60,
            Action::ResendLastTx => 61,
            Action::ResendFocusHint => 62,
            Action::AbortSelectedQso => 63,
            Action::CallOrReplySelected => 64,
            Action::ReplyToSelectedCaller => 65,
            Action::ParkAtPlacement => 66,
            Action::ToggleMonitoring => 67,
            Action::ClearDecodes => 68,
            Action::AckOutOfBand => 69,
            Action::ConfirmQuit => 70,
            Action::CancelQuit => 71,
            Action::HelpScrollUp => 72,
            Action::HelpScrollDown => 73,
            Action::HelpPageUp => 74,
            Action::HelpPageDown => 75,
            Action::HelpTop => 76,
            Action::HelpBottom => 77,
            Action::CancelDevicePicker => 78,
            Action::DevicePickerSwitchList => 79,
            Action::DevicePickerUp => 80,
            Action::DevicePickerDown => 81,
            Action::ApplyDevices => 82,
            Action::CancelBookmarkName => 83,
            Action::BookmarkNameBackspace => 84,
            Action::BookmarkNameChar(_) => 85,
            Action::SaveBookmark => 86,
            Action::CancelBookmarkList => 87,
            Action::BookmarkListUp => 88,
            Action::BookmarkListDown => 89,
            Action::LoadBookmark => 90,
            Action::DeleteBookmark => 91,
            Action::CancelRigPicker => 92,
            Action::RigNextField => 93,
            Action::RigFieldUp => 94,
            Action::RigFieldDown => 95,
            Action::RigModelBackspace => 96,
            Action::RigModelChar(_) => 97,
            Action::OpenBookmarkList => 98,
            Action::StartBookmarkName => 99,
            Action::ApplyRig => 100,
            Action::CloseWatchlistModal => 101,
            Action::WatchlistBackspace => 102,
            Action::WatchlistChar(_) => 103,
            Action::SubmitWatchlist => 104,
            Action::CloseNeverCallModal => 105,
            Action::NeverCallBackspace => 106,
            Action::NeverCallChar(_) => 107,
            Action::SubmitNeverCall => 108,
            Action::CancelFreqModal => 109,
            Action::FreqModalSwitchField => 110,
            Action::FreqModalChar(_) => 111,
            Action::FreqModalBackspace => 112,
            Action::SubmitFreqModal => 113,
            Action::CancelOffsetModal => 114,
            Action::OffsetModalChar(_) => 115,
            Action::OffsetModalBackspace => 116,
            Action::SubmitOffsetModal => 117,
            Action::CancelCompose => 118,
            Action::SendCompose => 119,
            Action::ComposeBackspace => 120,
            Action::ComposeChar(_) => 121,
            Action::CloseDiagnostics => 122,
            Action::DiagnosticsUp => 123,
            Action::DiagnosticsDown => 124,
            Action::CloseHealth => 125,
            Action::HealthScrollUp => 126,
            Action::HealthScrollDown => 127,
            Action::HealthPageUp => 128,
            Action::HealthPageDown => 129,
            Action::HealthTop => 130,
            Action::HealthBottom => 131,
            Action::CloseRecentQsos => 132,
            Action::RecentQsosUp => 133,
            Action::RecentQsosDown => 134,
            Action::CloseWhy => 135,
            Action::WhyUp => 136,
            Action::WhyDown => 137,
            Action::WaterfallGainDown => 139,
            Action::WaterfallGainUp => 140,
            Action::CycleWaterfallPaletteForward => 141,
            Action::CycleWaterfallPaletteBack => 142,
            Action::WaterfallFocusHint => 143,
            Action::TxDriveDown => 144,
            Action::TxDriveUp => 145,
            Action::ToggleTxDriveMode => 146,
            Action::OpenHeardBy => 156,
            Action::CloseHeardBy => 157,
            Action::HeardByUp => 158,
            Action::HeardByDown => 159,
            Action::ToggleNetworkSpots => 160,
            Action::OpenCqModifierPrompt => 161,
            Action::CqModifierChar(_) => 162,
            Action::CqModifierBackspace => 163,
            Action::KeepCqModifierText => 164,
            Action::CancelCqModifierPrompt => 165,
        }
    }

    /// Actions that can key the transmitter (PAN-112 tier A plus `u`, Space
    /// and Callers Enter). Every Main-scope chord for one of these must
    /// refuse Ctrl and Alt (`Mods::NoCtrlAlt` or `Mods::Bare`). Exhaustive
    /// with no `_` arm, so a new variant must be classified before it compiles.
    pub const fn starts_tx(self) -> bool {
        match self {
            Action::StartCq
            | Action::TogglePtt
            | Action::ToggleTune
            | Action::CalibrateTxDrive
            | Action::NudgeTxOffset
            | Action::CycleTxPolicy
            | Action::ToggleAutonomous
            | Action::EngageHound
            | Action::ToggleFoxMode
            | Action::ResendLastTx
            | Action::CallOrReplySelected
            | Action::ReplyToSelectedCaller
            | Action::SendCompose => true,
            Action::EmergencyStop
            | Action::OpenQuitConfirm
            | Action::ToggleHelp
            | Action::OpenDevicePicker
            | Action::OpenRigPicker
            | Action::OpenWatchlistModal
            | Action::OpenNeverCallModal
            | Action::OpenFreqModal
            | Action::OpenOffsetModal
            | Action::EnterCompose
            | Action::ComposeHint
            | Action::OpenDiagnostics
            | Action::OpenHealth
            | Action::OpenRecentQsos
            | Action::OpenWhy
            | Action::ClearStopBanner
            | Action::ClearZoom
            | Action::ToggleZoom
            | Action::AckReadiness
            | Action::NextPanel
            | Action::PrevPanel
            | Action::QsoCursorUp
            | Action::QsoCursorDown
            | Action::ListUp
            | Action::ListDown
            | Action::JumpNewest
            | Action::JumpOldest
            | Action::ListPageUp
            | Action::ListPageDown
            | Action::FocusBandActivity
            | Action::FocusQsoStatus
            | Action::FocusCallers
            | Action::FocusDxHunter
            | Action::FocusTxPlacement
            | Action::CycleViewForward
            | Action::CycleViewBack
            | Action::PrevReplyStep
            | Action::NextReplyStep
            | Action::PlacementCursorLeft
            | Action::PlacementCursorRight
            | Action::TxOffsetDown
            | Action::TxOffsetUp
            | Action::BandUp
            | Action::BandDown
            | Action::StopCq
            | Action::HaltTx
            | Action::FindClearOffset
            | Action::ToggleTxFreqMode
            | Action::SaveGainPreset
            | Action::ToggleAutonomousPause
            | Action::LookupSelectedStation
            | Action::CycleOperatingMode
            | Action::CycleDecodeEffort
            | Action::HoundFocusHint
            | Action::ResendFocusHint
            | Action::AbortSelectedQso
            | Action::ParkAtPlacement
            | Action::ToggleMonitoring
            | Action::ClearDecodes
            | Action::AckOutOfBand
            | Action::ConfirmQuit
            | Action::CancelQuit
            | Action::HelpScrollUp
            | Action::HelpScrollDown
            | Action::HelpPageUp
            | Action::HelpPageDown
            | Action::HelpTop
            | Action::HelpBottom
            | Action::CancelDevicePicker
            | Action::DevicePickerSwitchList
            | Action::DevicePickerUp
            | Action::DevicePickerDown
            | Action::ApplyDevices
            | Action::CancelBookmarkName
            | Action::BookmarkNameBackspace
            | Action::BookmarkNameChar(_)
            | Action::SaveBookmark
            | Action::CancelBookmarkList
            | Action::BookmarkListUp
            | Action::BookmarkListDown
            | Action::LoadBookmark
            | Action::DeleteBookmark
            | Action::CancelRigPicker
            | Action::RigNextField
            | Action::RigFieldUp
            | Action::RigFieldDown
            | Action::RigModelBackspace
            | Action::RigModelChar(_)
            | Action::OpenBookmarkList
            | Action::StartBookmarkName
            | Action::ApplyRig
            | Action::CloseWatchlistModal
            | Action::WatchlistBackspace
            | Action::WatchlistChar(_)
            | Action::SubmitWatchlist
            | Action::CloseNeverCallModal
            | Action::NeverCallBackspace
            | Action::NeverCallChar(_)
            | Action::SubmitNeverCall
            | Action::CancelFreqModal
            | Action::FreqModalSwitchField
            | Action::FreqModalChar(_)
            | Action::FreqModalBackspace
            | Action::SubmitFreqModal
            | Action::CancelOffsetModal
            | Action::OffsetModalChar(_)
            | Action::OffsetModalBackspace
            | Action::SubmitOffsetModal
            | Action::CancelCompose
            | Action::ComposeBackspace
            | Action::ComposeChar(_)
            | Action::CloseDiagnostics
            | Action::DiagnosticsUp
            | Action::DiagnosticsDown
            | Action::CloseHealth
            | Action::HealthScrollUp
            | Action::HealthScrollDown
            | Action::HealthPageUp
            | Action::HealthPageDown
            | Action::HealthTop
            | Action::HealthBottom
            | Action::CloseRecentQsos
            | Action::RecentQsosUp
            | Action::RecentQsosDown
            | Action::CloseWhy
            | Action::WhyUp
            | Action::WhyDown
            | Action::WaterfallGainDown
            | Action::WaterfallGainUp
            | Action::CycleWaterfallPaletteForward
            | Action::CycleWaterfallPaletteBack
            | Action::WaterfallFocusHint
            | Action::TxDriveDown
            | Action::TxDriveUp
            | Action::ToggleTxDriveMode
            | Action::CycleBandFilter
            | Action::OpenBandFilterPrompt
            | Action::ClearBandFilter
            | Action::BandFilterFocusHint
            | Action::BandFilterChar(_)
            | Action::BandFilterBackspace
            | Action::KeepBandFilterText
            | Action::CancelBandFilterPrompt
            | Action::OpenHeardBy
            | Action::CloseHeardBy
            | Action::HeardByUp
            | Action::HeardByDown
            | Action::ToggleNetworkSpots
            | Action::OpenCqModifierPrompt
            | Action::CqModifierChar(_)
            | Action::CqModifierBackspace
            | Action::KeepCqModifierText
            | Action::CancelCqModifierPrompt => false,
        }
    }
}
