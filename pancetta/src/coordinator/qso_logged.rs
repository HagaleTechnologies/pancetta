//! Live per-destination QSO upload observations for rig-api v1.5.
use std::collections::VecDeque;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use pancetta_core::time::UtcTimestamp;
use pancetta_dx::upload_outbox::UploadDestination;
use pancetta_protocol::QsoLoggedState;
use pancetta_tui::upload_status::UploadState;

use crate::message_bus::{ComponentId, MessageBus, MessageType};

use super::remote_gateway;

pub(super) const QSO_LOGGED_DEDUP_CAPACITY: usize = 1_000;

/// The `qsoLogged` destination name another repository reads from a fixed
/// list (clublog, qrz, eqsl, cqdx, lotw). `None` means the destination is
/// never named in the frame (PAN-570: Wavelog). No wildcard arm, so the next
/// destination is a compile error until someone decides.
pub(super) fn wire_destination(destination: UploadDestination) -> Option<&'static str> {
    match destination {
        UploadDestination::ClubLog => Some("clublog"),
        UploadDestination::QrzLogbook => Some("qrz"),
        UploadDestination::Eqsl => Some("eqsl"),
        UploadDestination::Cqdx => Some("cqdx"),
        UploadDestination::Lotw => Some("lotw"),
        UploadDestination::Wavelog => None,
    }
}

pub(super) fn wire_state(state: UploadState) -> Option<QsoLoggedState> {
    match state {
        UploadState::Pending => Some(QsoLoggedState::Queued),
        UploadState::Accepted => Some(QsoLoggedState::Uploaded),
        UploadState::Rejected | UploadState::Failed => Some(QsoLoggedState::Held),
        UploadState::Unknown => None,
    }
}

#[derive(Clone)]
pub(super) struct QsoLoggedChange {
    pub qso_id: String,
    pub destination: UploadDestination,
    pub state: QsoLoggedState,
    pub remote_id: Option<String>,
    pub at: UtcTimestamp,
}

impl QsoLoggedChange {
    pub fn new(
        qso_id: String,
        destination: UploadDestination,
        state: QsoLoggedState,
        remote_id: Option<String>,
    ) -> Self {
        Self {
            qso_id,
            destination,
            state,
            remote_id,
            at: UtcTimestamp::now(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct QsoLoggedRelay {
    bus: MessageBus,
    display_feed_enabled: Arc<AtomicBool>,
    last_sent: Arc<Mutex<VecDeque<((String, UploadDestination), QsoLoggedState)>>>,
}

impl QsoLoggedRelay {
    pub fn new(bus: MessageBus, display_feed_enabled: Arc<AtomicBool>) -> Self {
        Self {
            bus,
            display_feed_enabled,
            last_sent: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    pub(super) async fn send(&self, change: QsoLoggedChange) {
        if !self
            .display_feed_enabled
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        // PAN-570: a destination outside the frame's fixed name list never
        // reaches the gateway.
        if wire_destination(change.destination).is_none() {
            return;
        }
        let key = (change.qso_id.clone(), change.destination);
        {
            let mut seen = self
                .last_sent
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(index) = seen.iter().position(|(prior, _)| *prior == key) {
                if seen[index].1 == change.state {
                    return;
                }
                seen.remove(index);
            }
            seen.push_back((key, change.state));
            if seen.len() > QSO_LOGGED_DEDUP_CAPACITY {
                seen.pop_front();
            }
        }
        remote_gateway::relay_to_gateway(
            &self.bus,
            &self.display_feed_enabled,
            ComponentId::Qso,
            MessageType::QsoUploadState {
                qso_id: change.qso_id,
                destination: change.destination,
                state: change.state,
                remote_id: change.remote_id,
                at: change.at,
            },
        )
        .await;
    }
}

#[cfg(test)]
#[path = "qso_logged/tests/qso_logged_relay_tests.rs"]
mod qso_logged_relay_tests;
