//! PAN-571: the plain front end's session: typed commands, the commands
//! they send, and the lines they print (scripted input, captured output).

use super::*;
use crate::app::{ActiveQsoBanner, AutonomousStatus, PendingCallBanner};
use crate::readiness::{StationReadiness, TxMuteCause};
use crossbeam_channel::unbounded;
use pancetta_core::time::UtcTimestamp;

pub(super) type Fe = PlainFrontEnd<Vec<u8>>;

/// A front end over a default App, with its command receiver and the
/// presence atomic.
pub(super) async fn front_end() -> (Fe, Receiver<TuiCommand>, Arc<AtomicU64>) {
    let app = App::new(Config::default(), None).await.unwrap();
    let (tx, rx) = unbounded();
    let presence = Arc::new(AtomicU64::new(0));
    (
        PlainFrontEnd::new(app, Vec::new(), tx, presence.clone(), None),
        rx,
        presence,
    )
}

/// A decode fixture: `message` from `call` at `snr`.
pub(super) fn decode(message: &str, call: &str, snr: i32) -> DecodedMessageView {
    DecodedMessageView {
        timestamp: UtcTimestamp::now(),
        frequency: 14.074,
        mode: "FT8".to_string(),
        snr,
        delta_time: 0.1,
        delta_freq: 1500.0,
        call_sign: Some(call.to_string()),
        grid_square: None,
        message: message.to_string(),
        distance: None,
        bearing: None,
        slot_parity: None,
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

/// An active-QSO banner fixture.
pub(super) fn banner(call: &str, state: &str, ladder_index: usize) -> ActiveQsoBanner {
    ActiveQsoBanner {
        their_callsign: call.into(),
        state: state.into(),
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
        ladder_labels: vec![
            "grid".into(),
            "report".into(),
            "R-report".into(),
            "RR73".into(),
            "73".into(),
        ],
        ladder_ours: vec![true, false, true, false, true],
        ladder_index,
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

/// Everything printed so far, as lines.
pub(super) fn lines(fe: Fe) -> Vec<String> {
    String::from_utf8(fe.into_output())
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect()
}

/// Feed decodes as one burst, then flush the period.
pub(super) async fn feed_period(fe: &mut Fe, decodes: Vec<DecodedMessageView>) {
    let t0 = Instant::now();
    for d in decodes {
        fe.on_message(TuiMessage::DecodedMessage(d), t0).await;
    }
    fe.tick(t0 + FLUSH_GAP);
}

fn type_line(fe: &mut Fe, line: &str) {
    fe.on_input(InputEvent::Line(line.to_string()));
}

fn drain(rx: &Receiver<TuiCommand>) -> Vec<String> {
    rx.try_iter().map(|c| format!("{c:?}")).collect()
}

#[tokio::test]
async fn stop_sends_stop_tx_and_prints_transmit_stopped() {
    let (mut fe, rx, _) = front_end().await;
    fe.on_message(TuiMessage::TxStatus { active: true }, Instant::now())
        .await;
    type_line(&mut fe, "stop");
    let sent: Vec<TuiCommand> = rx.try_iter().collect();
    assert!(matches!(sent.first(), Some(TuiCommand::StopTx)), "{sent:?}");
    assert_eq!(sent.len(), 1);
    let out = lines(fe);
    let i = out.iter().position(|l| l == "transmit started").unwrap();
    assert_eq!(out[i + 1], "transmit stopped");
    assert_eq!(
        out.len(),
        i + 2,
        "no estop hint without an active QSO: {out:?}"
    );
}

#[tokio::test]
async fn stop_with_an_active_qso_adds_the_estop_hint() {
    let (mut fe, rx, _) = front_end().await;
    fe.on_message(
        TuiMessage::ActiveQsosUpdate {
            qsos: vec![banner("DL1ABC", "Calling", 0)],
            pending_calls: vec![],
        },
        Instant::now(),
    )
    .await;
    type_line(&mut fe, "stop");
    assert!(matches!(rx.try_recv(), Ok(TuiCommand::StopTx)));
    let out = lines(fe);
    let n = out.len();
    assert_eq!(out[n - 2], "transmit stopped");
    assert_eq!(
        out[n - 1],
        "an active QSO can transmit again next period. Type estop to stop everything."
    );
}

#[tokio::test]
async fn estop_sends_operator_emergency_stop() {
    let (mut fe, rx, _) = front_end().await;
    type_line(&mut fe, "estop");
    assert!(matches!(
        rx.try_recv(),
        Ok(TuiCommand::OperatorEmergencyStop)
    ));
    assert!(rx.try_recv().is_err());
    let out = lines(fe);
    assert_eq!(
        out.last().unwrap(),
        "emergency stop sent: transmit disabled, autonomous off, all QSOs cancelled"
    );
}

#[tokio::test]
async fn stdin_eof_sends_stop_tx_then_quit_and_returns() {
    let (fe, rx, _) = front_end().await;
    let mut fe = fe;
    let (_msg_tx, msg_rx) = unbounded::<TuiMessage>();
    let input = spawn_input_reader(std::io::Cursor::new(Vec::<u8>::new()));
    let shutdown = AtomicBool::new(false);
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        run_loop(&mut fe, &msg_rx, &input, &shutdown),
    )
    .await
    .expect("the loop ends at end of input");
    assert!(result.is_ok());
    let sent: Vec<TuiCommand> = rx.try_iter().collect();
    assert!(
        matches!(sent.as_slice(), [TuiCommand::StopTx, TuiCommand::Quit]),
        "{sent:?}"
    );
    let out = lines(fe);
    let n = out.len();
    assert_eq!(
        &out[n - 3..],
        ["end of input", "transmit stopped", "exiting"]
    );
}

#[tokio::test]
async fn quit_sends_stop_tx_then_quit() {
    let (mut fe, rx, _) = front_end().await;
    type_line(&mut fe, "quit");
    assert!(fe.is_done());
    let sent: Vec<TuiCommand> = rx.try_iter().collect();
    assert!(
        matches!(sent.as_slice(), [TuiCommand::StopTx, TuiCommand::Quit]),
        "{sent:?}"
    );
    let out = lines(fe);
    let n = out.len();
    assert_eq!(&out[n - 2..], ["transmit stopped", "exiting"]);
}

/// A writer that always fails.
struct Broken;
impl Write for Broken {
    fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("closed"))
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Err(std::io::Error::other("closed"))
    }
}

#[tokio::test]
async fn output_write_failure_halts_and_quits() {
    let app = App::new(Config::default(), None).await.unwrap();
    let (tx, rx) = unbounded();
    let mut fe = PlainFrontEnd::new(app, Broken, tx, Arc::new(AtomicU64::new(0)), None);
    fe.on_input(InputEvent::Line("help".to_string()));
    assert!(fe.is_done());
    let sent: Vec<TuiCommand> = rx.try_iter().collect();
    assert!(
        matches!(sent.as_slice(), [TuiCommand::StopTx, TuiCommand::Quit]),
        "{sent:?}"
    );
}

#[tokio::test]
async fn scripted_session_sends_only_tui_commands() {
    let (mut fe, rx, _) = front_end().await;
    feed_period(&mut fe, vec![decode("CQ DL1ABC JO31", "DL1ABC", -7)]).await;
    for line in [
        "help", "list", "needed", "call 1", "cq", "stop", "estop", "band 40m", "status", "quiet",
        "all", "", "fly", "call", "call 99", "quit",
    ] {
        type_line(&mut fe, line);
    }
    let sent: Vec<TuiCommand> = rx.try_iter().collect();
    assert!(!sent.is_empty());
    for c in &sent {
        assert!(
            matches!(
                c,
                TuiCommand::CallStation { .. }
                    | TuiCommand::RespondToCaller { .. }
                    | TuiCommand::CallNetworkSpot { .. }
                    | TuiCommand::StartCq { .. }
                    | TuiCommand::StopTx
                    | TuiCommand::OperatorEmergencyStop
                    | TuiCommand::SetFrequency { .. }
                    | TuiCommand::Quit
            ),
            "unexpected command {c:?}"
        );
        assert!(!matches!(c, TuiCommand::RequestStatus));
    }
}

#[tokio::test]
async fn cq_sends_start_cq_at_the_tx_offset() {
    let (mut fe, rx, _) = front_end().await;
    fe.app_mut().tx_frequency_offset = 1234.0;
    type_line(&mut fe, "cq");
    match rx.try_recv() {
        Ok(TuiCommand::StartCq {
            frequency_offset,
            modifier,
        }) => {
            assert_eq!(frequency_offset, 1234.0);
            // PAN-573: no plain command sets a modifier, so it is always None.
            assert_eq!(modifier, None);
        }
        other => panic!("expected StartCq, got {other:?}"),
    }
}

#[tokio::test]
async fn band_20m_switches_like_the_band_keys_and_sends_set_frequency() {
    let (mut fe, rx, _) = front_end().await;
    let forty = fe.app().band_index_by_name("40M").unwrap();
    fe.app_mut().select_band(forty);
    fe.app_mut().split_tx_hz = 700;
    feed_period(&mut fe, vec![decode("CQ DL1ABC JO31", "DL1ABC", -7)]).await;
    assert!(!fe.app().decoded_messages.is_empty());

    // The twin: what the TUI's band-up key does from 40M to 20M (two
    // presses: 40M, 30M, 20M).
    let mut twin = App::new(Config::default(), None).await.unwrap();
    twin.select_band(forty);
    twin.band_up();
    let twin_dial = twin.band_up();
    twin.split_tx_hz = 0;

    type_line(&mut fe, "band 20m");
    match rx.try_recv() {
        Ok(TuiCommand::SetFrequency { vfo, frequency }) => {
            assert_eq!(vfo, 0);
            assert_eq!(frequency, 14_074_000);
            assert_eq!(frequency, twin_dial);
        }
        other => panic!("expected SetFrequency, got {other:?}"),
    }
    assert_eq!(fe.app().split_tx_hz, 0);
    assert!(fe.app().decoded_messages.is_empty(), "live lists cleared");
    assert_eq!(fe.app().current_band_index, twin.current_band_index);
    let out = lines(fe);
    assert_eq!(
        out.last().unwrap(),
        "band 20M, 14.074 MHz, FT8. Station numbers start again."
    );
}

#[tokio::test]
async fn band_change_resets_station_numbers() {
    let (mut fe, rx, _) = front_end().await;
    feed_period(
        &mut fe,
        vec![
            decode("CQ JA1XYZ PM95", "JA1XYZ", -14),
            decode("CQ DL1ABC JO31", "DL1ABC", -7),
        ],
    )
    .await;
    assert_eq!(fe.station_number("DL1ABC"), Some(2));
    type_line(&mut fe, "band 40m");
    assert!(matches!(rx.try_recv(), Ok(TuiCommand::SetFrequency { .. })));
    assert_eq!(fe.station_number("DL1ABC"), None);
    feed_period(&mut fe, vec![decode("CQ DL1ABC JO31", "DL1ABC", -7)]).await;
    assert_eq!(fe.station_number("DL1ABC"), Some(1));
    type_line(&mut fe, "band 40m");
    assert!(rx.try_recv().is_err(), "the current band sends nothing");
    let out = lines(fe);
    assert_eq!(out.last().unwrap(), "already on 40M");
}

#[tokio::test]
async fn status_reads_band_policy_readiness_qsos_and_counts() {
    let (mut fe, rx, _) = front_end().await;
    let now = Instant::now();
    fe.on_message(
        TuiMessage::TxPolicyUpdate {
            policy: pancetta_core::TxPolicy::Full,
        },
        now,
    )
    .await;
    fe.on_message(
        TuiMessage::StationReadiness(StationReadiness {
            tx_mute_causes: vec![TxMuteCause::RigDisconnected, TxMuteCause::AudioOutputDead],
            ..Default::default()
        }),
        now,
    )
    .await;
    fe.on_message(
        TuiMessage::ActiveQsosUpdate {
            qsos: vec![banner("DL1ABC", "Waiting Report", 1)],
            pending_calls: vec![],
        },
        now,
    )
    .await;
    let mut caller = decode("K5ARH W1AW FN31", "W1AW", -3);
    caller.is_directed_at_us = true;
    let mut needed = decode("CQ JA1XYZ PM95", "JA1XYZ", -12);
    needed.needed = true;
    feed_period(
        &mut fe,
        vec![caller, needed, decode("CQ EA4XYZ IN80", "EA4XYZ", -15)],
    )
    .await;
    let before = lines_len(&fe);
    type_line(&mut fe, "status");
    assert!(rx.try_recv().is_err(), "status sends no command");
    let out = lines(fe);
    assert_eq!(
        &out[before..],
        [
            "band 20M, 14.074 MHz, FT8",
            "transmit policy full, autonomous off, not transmitting",
            "transmit held: rig disconnected, audio output stopped",
            "QSO with DL1ABC: Waiting Report",
            "last decode period: 3 decoded, 1 needed, 1 calling you",
            "output quiet",
        ]
    );
}

fn lines_len(fe: &Fe) -> usize {
    // Count lines without consuming the front end.
    let bytes: &Vec<u8> = fe_output(fe);
    bytes.iter().filter(|b| **b == b'\n').count()
}

fn fe_output(fe: &Fe) -> &Vec<u8> {
    &fe.out
}

#[tokio::test]
async fn status_before_any_snapshot_reads_the_waiting_states() {
    let (mut fe, _rx, _) = front_end().await;
    type_line(&mut fe, "status");
    let out = lines(fe);
    assert!(
        out.contains(&"transmit check pending".to_string()),
        "{out:?}"
    );
    assert!(out.contains(&"no active QSO".to_string()), "{out:?}");
    assert!(out.contains(&"no decodes yet".to_string()), "{out:?}");
}

#[tokio::test]
async fn help_lists_every_command() {
    let (mut fe, rx, _) = front_end().await;
    type_line(&mut fe, "help");
    assert!(rx.try_recv().is_err());
    let out = lines(fe);
    for word in [
        "help:",
        "list:",
        "needed:",
        "call N:",
        "cq:",
        "stop:",
        "estop:",
        "band 20m:",
        "status:",
        "quiet:",
        "all:",
        "quit:",
    ] {
        assert!(
            out.iter().any(|l| l.starts_with(word)),
            "missing {word}: {out:?}"
        );
    }
    assert_eq!(out.len(), 12);
    assert_eq!(out[0], "help: read this list.");
}

#[tokio::test]
async fn list_and_needed_read_recent_stations_with_their_numbers() {
    let (mut fe, _rx, _) = front_end().await;
    type_line(&mut fe, "list");
    type_line(&mut fe, "needed");
    let mut caller = decode("K5ARH W1AW FN31", "W1AW", -3);
    caller.is_directed_at_us = true;
    let mut ja = decode("CQ JA1XYZ PM95", "JA1XYZ", -12);
    ja.needed = true;
    feed_period(
        &mut fe,
        vec![ja, decode("CQ EA4XYZ IN80", "EA4XYZ", -15), caller],
    )
    .await;
    type_line(&mut fe, "list");
    type_line(&mut fe, "needed");
    let out = lines(fe);
    assert_eq!(out[0], "no stations heard yet");
    assert_eq!(out[1], "no needed stations heard recently");
    let i = out
        .iter()
        .position(|l| l.starts_with("3. K5ARH W1AW"))
        .unwrap();
    // The period flush read the caller and the needed station; then `list`.
    let list_start = out[i + 1..]
        .iter()
        .position(|l| l.starts_with("3. K5ARH W1AW"))
        .unwrap()
        + i
        + 1;
    assert!(out[list_start].contains("calling you"));
    assert!(out[list_start + 1].starts_with("1. CQ JA1XYZ PM95"));
    assert!(out[list_start + 2].starts_with("2. CQ EA4XYZ IN80"));
    assert_eq!(
        out[list_start + 3],
        "3 stations heard recently. Type call and a number to call one."
    );
    assert!(out[list_start + 4].starts_with("1. CQ JA1XYZ PM95"));
    assert_eq!(out.len(), list_start + 5);
}

#[tokio::test]
async fn list_caps_at_twenty_station_lines() {
    let (mut fe, _rx, _) = front_end().await;
    let decodes: Vec<_> = (0..25)
        .map(|i| {
            let call = format!("K{i}ABC");
            decode(&format!("CQ {call} EM12"), &call, -10)
        })
        .collect();
    feed_period(&mut fe, decodes).await;
    type_line(&mut fe, "list");
    let out = lines(fe);
    let n = out.len();
    assert_eq!(out[n - 2], "and 5 more not read.");
    assert_eq!(
        out[n - 1],
        "25 stations heard recently. Type call and a number to call one."
    );
}

#[tokio::test]
async fn input_errors_print_their_guidance() {
    let (mut fe, rx, _) = front_end().await;
    for line in ["call", "call 99", "fly", "band 21m", ""] {
        type_line(&mut fe, line);
    }
    assert!(rx.try_recv().is_err());
    let out = lines(fe);
    let n = out.len();
    assert_eq!(
        &out[n - 4..],
        [
            "type call and a station number, for example call 3",
            "no station 99. Type list to hear the station numbers.",
            "unknown command: fly. Type help for the list of commands.",
            "unknown band 21m. Bands: 160m 80m 60m 40m 30m 20m 17m 15m 12m 10m 6m 2m",
        ]
    );
}

#[tokio::test]
async fn alert_bell_prints_alert_not_bel() {
    let (mut fe, _rx, _) = front_end().await;
    fe.on_message(TuiMessage::AlertBell, Instant::now()).await;
    let bytes = fe.into_output();
    assert!(!bytes.contains(&0x07));
    assert_eq!(String::from_utf8(bytes).unwrap(), "alert\n");
}

#[tokio::test]
async fn shutdown_flag_ends_the_loop_and_prints_exiting() {
    let (mut fe, rx, _) = front_end().await;
    let (_msg_tx, msg_rx) = unbounded::<TuiMessage>();
    let (_in_tx, in_rx) = unbounded::<InputEvent>();
    let shutdown = AtomicBool::new(true);
    run_loop(&mut fe, &msg_rx, &in_rx, &shutdown).await.unwrap();
    assert!(rx.try_recv().is_err());
    let out = lines(fe);
    assert_eq!(
        out.first().unwrap(),
        "pancetta plain mode. Type help for the list of commands."
    );
    assert_eq!(out.last().unwrap(), "exiting");
}

#[tokio::test]
async fn pending_calls_and_autonomous_changes_print_once() {
    let (mut fe, _rx, _) = front_end().await;
    let now = Instant::now();
    let update = TuiMessage::ActiveQsosUpdate {
        qsos: vec![],
        pending_calls: vec![PendingCallBanner {
            callsign: "DL1ABC".into(),
            dx_parity: None,
            waited_secs: 0,
        }],
    };
    fe.on_message(update.clone(), now).await;
    fe.on_message(update, now).await;
    let status = AutonomousStatus::default();
    fe.on_message(TuiMessage::AutonomousStatusUpdate(status.clone()), now)
        .await;
    fe.on_message(TuiMessage::AutonomousStatusUpdate(status), now)
        .await;
    let out = lines(fe);
    assert_eq!(out, ["call to DL1ABC queued", "autonomous off"]);
}

#[tokio::test]
async fn stop_never_claims_a_stop_the_closed_channel_refused() {
    let (mut fe, rx, _) = front_end().await;
    drop(rx);
    type_line(&mut fe, "stop");
    let out = lines(fe);
    assert_eq!(
        out.last().unwrap(),
        "could not stop transmit: command channel closed"
    );
    assert!(!out.iter().any(|l| l == "transmit stopped"));
}
