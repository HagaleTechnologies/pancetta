//! PAN-630: a repeated R-report in the coordinator's decode order.
//!
//! The decode loop hands each decode to the QSO manager
//! (`process_message_with_parity`) and then to the answer-callers fallback
//! (`maybe_answer_caller`). While the contact we sent RR73 to is still open,
//! the partner's repeated R-report re-sends RR73 on that contact, and the
//! fallback opens no sibling contact.
use super::*;
use pancetta_config::UnattendedPolicy;
use pancetta_core::{slot::SlotParity, time::UtcTimestamp, TxPolicy};
use pancetta_qso::{states::MessageType as Mt, QsoEvent, QsoManager, QsoManagerConfig};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicUsize};
use std::sync::{Arc, RwLock};

const OUR: &str = "W5AU";
const FREQ: f64 = 1500.0;

#[derive(Clone)]
struct PinnedClock(Arc<std::sync::Mutex<UtcTimestamp>>);
impl PinnedClock {
    fn new() -> Self {
        Self(Arc::new(std::sync::Mutex::new(
            pancetta_core::time::slot_grid_origin(),
        )))
    }
    fn now(&self) -> UtcTimestamp {
        *self.0.lock().unwrap()
    }
    fn advance_secs(&self, secs: i64) {
        *self.0.lock().unwrap() += jiff::SignedDuration::from_secs(secs);
    }
    fn source(&self) -> pancetta_core::time::UtcClock {
        let clock = self.clone();
        Arc::new(move || clock.now())
    }
}

fn drain(rx: &mut tokio::sync::broadcast::Receiver<QsoEvent>) -> Vec<QsoEvent> {
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    events
}

struct Station {
    manager: QsoManager,
    bus: MessageBus,
    tx_policy: AtomicU8,
    fox_mode: AtomicBool,
    fox_cap: AtomicUsize,
    fox_admitted: RwLock<std::collections::HashSet<String>>,
}

impl Station {
    fn new(clock: &PinnedClock) -> Self {
        let mut manager = QsoManager::new(QsoManagerConfig {
            our_callsign: OUR.into(),
            our_grid: Some("EM12".into()),
            ..Default::default()
        });
        manager.set_slot_clock(pancetta_core::SlotClock::without_step_detection(
            clock.source(),
            Arc::new(AtomicI64::new(15_000_000_000)),
        ));
        Self {
            manager,
            bus: MessageBus::new(1000).unwrap(),
            tx_policy: AtomicU8::new(TxPolicy::Full.as_u8()),
            fox_mode: AtomicBool::new(false),
            fox_cap: AtomicUsize::new(1),
            fox_admitted: RwLock::new(Default::default()),
        }
    }

    /// One decode in the decode loop's order: the QSO manager first, then
    /// the answer-callers fallback with room for 4 contacts.
    async fn decode(&self, text: &str) {
        let msg = pancetta_qso::utils::parse_ft8_message(text, OUR).unwrap();
        self.manager
            .process_message_with_parity(
                msg.clone(),
                text.to_string(),
                FREQ,
                Some(-7.0),
                Some(SlotParity::Even),
            )
            .await
            .unwrap();
        maybe_answer_caller(
            &msg,
            OUR,
            FREQ,
            Some(SlotParity::Even),
            -7.0,
            &self.manager,
            &self.tx_policy,
            UnattendedPolicy::Off,
            true,
            4,
            &self.bus,
            &self.fox_mode,
            &self.fox_cap,
            &self.fox_admitted,
        )
        .await;
    }
}

#[tokio::test]
async fn repeat_in_the_decode_loop_resends_on_the_same_contact() {
    let clock = PinnedClock::new();
    let st = Station::new(&clock);
    let mut rx = st.manager.subscribe();

    let qso_id = st.manager.start_cq(FREQ, None, false, None).await.unwrap();
    clock.advance_secs(15);
    st.decode("W5AU K1ABC FN31").await;
    clock.advance_secs(30);
    st.decode("W5AU K1ABC R-12").await;
    let _ = drain(&mut rx);
    assert!(matches!(
        st.manager.get_qso(qso_id).await.unwrap().state,
        pancetta_qso::QsoState::WaitingForConfirmation { .. }
    ));

    // K1ABC missed our RR73 and repeats its R-report; the decoder hands us
    // two copies of it.
    clock.advance_secs(30);
    st.decode("W5AU K1ABC R-12").await;
    st.decode("W5AU K1ABC R-12").await;

    let sends: Vec<(pancetta_qso::QsoId, Mt)> = drain(&mut rx)
        .into_iter()
        .filter_map(|event| match event {
            QsoEvent::MessageToSend {
                qso_id, message, ..
            } => Some((qso_id, message)),
            _ => None,
        })
        .collect();
    assert_eq!(
        sends,
        vec![(
            qso_id,
            Mt::FinalConfirmation {
                to_station: "K1ABC".into(),
                from_station: OUR.into(),
            }
        )],
        "one RR73 re-send, on the original contact"
    );
    let active = st.manager.get_active_qsos().await;
    assert_eq!(active.len(), 1, "no sibling contact opens");
    assert_eq!(active[0].0, qso_id);
}
