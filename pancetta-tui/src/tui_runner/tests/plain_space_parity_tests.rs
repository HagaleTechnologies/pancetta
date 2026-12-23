// PAN-571: the plain front end's `call N` sends exactly what Space sends in
// the full-screen TUI for the same station, because both take
// `App::space_outcome`. Each test feeds the same coordinator messages to a
// test `TuiRunner` and to a `PlainFrontEnd`, selects DL1ABC in the TUI with
// the cursor keys and presses Space, types `call 3` in the plain front end,
// and compares the commands' `Debug` text and the status words.
use super::key_tests::{key, make_runner};
use super::*;
use crate::app::{ActivePanel, ActiveQsoBanner, DecodedMessageView};
use crate::plain::{InputEvent, PlainFrontEnd};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use pancetta_core::time::UtcTimestamp;
use std::sync::atomic::AtomicU64;

fn view(call: &str, message: &str, snr: i32) -> DecodedMessageView {
    DecodedMessageView {
        timestamp: UtcTimestamp::now(),
        frequency: 14.074,
        mode: "FT8".to_string(),
        snr,
        delta_time: 0.1,
        delta_freq: 1234.0,
        call_sign: Some(call.to_string()),
        grid_square: None,
        message: message.to_string(),
        distance: None,
        bearing: None,
        slot_parity: Some(pancetta_core::slot::SlotParity::Even),
        is_directed_at_us: false,
        worked_before: false,
        needed: false,
        atno: false,
        band_needed: false,
        priority_score: None,
        priority_factors: None,
        is_own_tx: false,
        external: false,
    }
}

fn banner(call: &str) -> ActiveQsoBanner {
    ActiveQsoBanner {
        their_callsign: call.into(),
        state: "Waiting Report".into(),
        started_at: UtcTimestamp::now(),
        frequency_hz: 1500.0,
        tx_parity: None,
        last_tx_text: None,
        last_tx_at: None,
        last_rx_text: None,
        last_rx_at: None,
        snr_rx: None,
        report_sent: None,
        report_received: None,
        exchange_count: 0,
        qso_id: format!("{call}-id"),
        initiated_by: "Manual".into(),
        ladder_labels: vec![],
        ladder_ours: vec![],
        ladder_index: 0,
        now_line: String::new(),
        next_line: String::new(),
        call_count: 0,
        max_calls: 0,
        watchdog_deadline: None,
        dx_last_activity: None,
        hound: false,
        pending_freq_drift_hz: None,
        pending_freq_drift_since: None,
    }
}

struct Twin {
    runner: TuiRunner,
    tui_cmds: Receiver<TuiCommand>,
    tui_app: Arc<RwLock<App>>,
    plain: PlainFrontEnd<SharedOut>,
    out: SharedOut,
    plain_cmds: Receiver<TuiCommand>,
    now: Instant,
}

impl Twin {
    async fn new() -> Self {
        let (runner, tui_cmds, tui_app) = make_runner().await;
        let (plain_tx, plain_cmds) = crossbeam_channel::unbounded();
        let plain_app = App::new(Config::default(), None).await.unwrap();
        let out = SharedOut::default();
        let plain = PlainFrontEnd::new(
            plain_app,
            out.clone(),
            plain_tx,
            Arc::new(AtomicU64::new(0)),
            None,
        );
        let mut twin = Self {
            runner,
            tui_cmds,
            tui_app,
            plain,
            out,
            plain_cmds,
            now: Instant::now(),
        };
        // Both on 20 m FT8 with no rig readback, as the external-decode
        // tests set it up.
        {
            let mut a = twin.tui_app.write().await;
            a.station_info.operating_frequency = 14.074;
            a.station_info.mode = "FT8".to_string();
            a.radio_frequency = None;
        }
        let a = twin.plain.app_mut();
        a.station_info.operating_frequency = 14.074;
        a.station_info.mode = "FT8".to_string();
        a.radio_frequency = None;
        twin
    }

    async fn our_call(&self) -> String {
        self.tui_app.read().await.station_info.call_sign.clone()
    }

    /// The same message to both front ends.
    async fn feed(&mut self, message: TuiMessage) {
        self.runner.handle_message(message.clone()).await.unwrap();
        self.plain.on_message(message, self.now).await;
    }

    /// JA1XYZ and EA4XYZ first, then `dl1abc`, flushed: DL1ABC is item 3.
    async fn hear_dl1abc_as_item_3(&mut self, dl1abc: DecodedMessageView) {
        self.feed(TuiMessage::DecodedMessage(view(
            "JA1XYZ",
            "CQ JA1XYZ PM95",
            -14,
        )))
        .await;
        self.feed(TuiMessage::DecodedMessage(view(
            "EA4XYZ",
            "CQ EA4XYZ IN80",
            -15,
        )))
        .await;
        self.feed(TuiMessage::DecodedMessage(dl1abc)).await;
        self.now += Duration::from_millis(1500);
        self.plain.tick(self.now);
        assert_eq!(self.plain.station_number("DL1ABC"), Some(3));
    }

    /// Select DL1ABC in Band Activity with the cursor keys, press Space, and
    /// return every command it sent plus the status line.
    async fn press_space_on_dl1abc(&mut self) -> (Vec<String>, String) {
        {
            let mut a = self.tui_app.write().await;
            a.active_panel = ActivePanel::BandActivity;
            a.band_activity_scroll = 0;
            a.pin_band_activity_selection();
        }
        for _ in 0..10 {
            let selected = self
                .tui_app
                .read()
                .await
                .get_selected_station()
                .map(|(call, _, _)| call);
            if selected.as_deref() == Some("DL1ABC") {
                break;
            }
            self.runner
                .handle_key_event(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE))
                .await
                .unwrap();
        }
        assert_eq!(
            self.tui_app.read().await.focused_callsign().as_deref(),
            Some("DL1ABC"),
            "the TUI cursor must rest on DL1ABC"
        );
        while self.tui_cmds.try_recv().is_ok() {}
        self.runner.handle_key_event(key(' ')).await.unwrap();
        let commands = self.tui_cmds.try_iter().map(|c| format!("{c:?}")).collect();
        let status = self.tui_app.read().await.status_message();
        (commands, status)
    }

    /// Type `call 3` and return every command it sent plus the new output.
    fn type_call_3(&mut self) -> (Vec<String>, String) {
        while self.plain_cmds.try_recv().is_ok() {}
        let before = self.output().len();
        self.plain.on_input(InputEvent::Line("call 3".to_string()));
        let commands = self
            .plain_cmds
            .try_iter()
            .map(|c| format!("{c:?}"))
            .collect();
        let out = self.output()[before..].to_string();
        (commands, out)
    }

    fn output(&self) -> String {
        String::from_utf8(self.out.0.lock().unwrap().clone()).unwrap()
    }
}

/// A captured stdout the test can read while the front end still owns it.
#[derive(Clone, Default)]
struct SharedOut(Arc<std::sync::Mutex<Vec<u8>>>);

impl Write for SharedOut {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The same station, Space in the TUI and `call 3` in plain mode: the same
/// commands, and the plain line is the TUI's status line folded to ASCII.
async fn assert_parity(twin: &mut Twin) -> (Vec<String>, String) {
    let (tui_commands, tui_status) = twin.press_space_on_dl1abc().await;
    let (plain_commands, plain_out) = twin.type_call_3();
    assert_eq!(
        plain_commands, tui_commands,
        "call 3 must send what Space sends"
    );
    let folded = crate::plain::text::fold(&tui_status);
    assert!(
        plain_out.contains(&folded),
        "plain output {plain_out:?} must read the TUI status {folded:?}"
    );
    (tui_commands, tui_status)
}

#[tokio::test]
async fn call_n_sends_what_space_sends_for_a_cq_row() {
    let mut twin = Twin::new().await;
    twin.hear_dl1abc_as_item_3(view("DL1ABC", "CQ DL1ABC JO31", -7))
        .await;
    let (commands, status) = assert_parity(&mut twin).await;
    assert_eq!(commands.len(), 1);
    assert!(commands[0].starts_with("CallStation"), "{commands:?}");
    assert!(commands[0].contains("DL1ABC"));
    assert_eq!(status, "Calling DL1ABC...");
}

#[tokio::test]
async fn call_n_sends_what_space_sends_for_a_station_calling_us() {
    let mut twin = Twin::new().await;
    let ours = twin.our_call().await;
    let mut caller = view("DL1ABC", &format!("{ours} DL1ABC -09"), -8);
    caller.is_directed_at_us = true;
    twin.hear_dl1abc_as_item_3(caller).await;
    let (commands, status) = assert_parity(&mut twin).await;
    assert_eq!(commands.len(), 1);
    assert!(commands[0].starts_with("RespondToCaller"), "{commands:?}");
    assert!(commands[0].contains("DL1ABC"));
    assert!(status.starts_with("Replying "), "{status}");
}

#[tokio::test]
async fn call_n_refuses_an_engaged_station_like_space() {
    let mut twin = Twin::new().await;
    twin.hear_dl1abc_as_item_3(view("DL1ABC", "CQ DL1ABC JO31", -7))
        .await;
    twin.feed(TuiMessage::ActiveQsosUpdate {
        qsos: vec![banner("DL1ABC")],
        pending_calls: vec![],
    })
    .await;
    let (commands, status) = assert_parity(&mut twin).await;
    assert!(commands.is_empty(), "{commands:?}");
    assert_eq!(
        status,
        "DL1ABC already has an active QSO \u{2014} cancel it first"
    );
    assert!(twin
        .output()
        .contains("DL1ABC already has an active QSO - cancel it first\n"));
}

#[tokio::test]
async fn call_n_refuses_an_external_row_from_another_dial_like_space() {
    let mut twin = Twin::new().await;
    // A same-host WSJT-X heard DL1ABC on 40 m while pancetta is on 20 m.
    let mut ext = view("DL1ABC", "CQ DL1ABC JO31", -7);
    ext.frequency = 7.074;
    ext.external = true;
    twin.hear_dl1abc_as_item_3(ext).await;
    let (commands, status) = assert_parity(&mut twin).await;
    assert!(commands.is_empty(), "{commands:?}");
    assert_eq!(
        status,
        "Can't work DL1ABC. WSJT-X heard it on 40m FT8. Pancetta is on 20m FT8."
    );
}
