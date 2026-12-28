//! Live terminal QSO observations for the rig-api display feed.
use super::remote_gateway;
use crate::message_bus::{ComponentId, MessageBus, MessageType};
use pancetta_core::time::UtcTimestamp;
use pancetta_protocol::QsoEndedOutcome;
use pancetta_qso::QsoFailureReason;
use std::sync::atomic::AtomicBool;

pub(super) fn wire_outcome(reason: &QsoFailureReason) -> QsoEndedOutcome {
    use QsoFailureReason::*;
    match reason {
        Timeout => QsoEndedOutcome::TimedOut,
        UserCancelled | Superseded | ControlTransferred => QsoEndedOutcome::Aborted,
        SignalLost
        | Duplicate
        | InvalidCallsign
        | FrequencyConflict
        | StationQrt
        | ProtocolError(_)
        | SupervisorRestart
        | ComponentCrash(_)
        | MessageUnencodable(_)
        | CloseNotAired
        | NeverCall => QsoEndedOutcome::Failed,
    }
}

pub(super) fn failure_reason_name(reason: &QsoFailureReason) -> &'static str {
    use QsoFailureReason::*;
    match reason {
        Timeout => "Timeout",
        SignalLost => "SignalLost",
        Duplicate => "Duplicate",
        InvalidCallsign => "InvalidCallsign",
        FrequencyConflict => "FrequencyConflict",
        UserCancelled => "UserCancelled",
        Superseded => "Superseded",
        StationQrt => "StationQrt",
        ProtocolError(_) => "ProtocolError",
        SupervisorRestart => "SupervisorRestart",
        ComponentCrash(_) => "ComponentCrash",
        MessageUnencodable(_) => "MessageUnencodable",
        ControlTransferred => "ControlTransferred",
        CloseNotAired => "CloseNotAired",
        NeverCall => "NeverCall",
    }
}

pub(crate) struct QsoEndedChange {
    pub qso_id: String,
    pub their_callsign: String,
    pub outcome: QsoEndedOutcome,
    pub reason: Option<String>,
    pub at: UtcTimestamp,
}

impl QsoEndedChange {
    pub fn completed(qso_id: String, their_callsign: String) -> Self {
        Self {
            qso_id,
            their_callsign,
            outcome: QsoEndedOutcome::Completed,
            reason: None,
            at: UtcTimestamp::now(),
        }
    }

    pub fn failed(qso_id: String, their_callsign: String, reason: &QsoFailureReason) -> Self {
        Self {
            qso_id,
            their_callsign,
            outcome: wire_outcome(reason),
            reason: Some(failure_reason_name(reason).into()),
            at: UtcTimestamp::now(),
        }
    }
}

pub(crate) async fn send(
    bus: &MessageBus,
    display_feed_enabled: &AtomicBool,
    change: QsoEndedChange,
) {
    remote_gateway::relay_to_gateway(
        bus,
        display_feed_enabled,
        ComponentId::Qso,
        MessageType::QsoEnded {
            qso_id: change.qso_id,
            their_callsign: change.their_callsign,
            outcome: change.outcome,
            reason: change.reason,
            at: change.at,
        },
    )
    .await;
}

#[cfg(test)]
#[path = "qso_ended/tests/qso_ended_tests.rs"]
mod qso_ended_tests;
