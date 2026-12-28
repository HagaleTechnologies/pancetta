//! PAN-564 (I50): station health alerts. The Autonomous task's 250 ms timer
//! samples five health inputs ([`HealthSources::read`]), runs them through a
//! hold, recovery and dedupe state machine ([`HealthWatch`]) and sends each
//! lost or recovered event through `AlertDispatcher::on_health`, so the
//! three-failure pause and the webhook cap apply.
//!
//! Observe only: this module loads values and never stores to a TX-gate
//! input, never takes a lock the Hamlib loop or the TX worker shares, and
//! never clears, delays or changes a transmit mute. Every title and lead
//! sentence comes from the fixed table below; only a plain-words duration is
//! formatted in, so no URL, path, error text or callsign reaches a message.
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pancetta_core::time::UtcTimestamp;
use serde_json::{json, Value};

use crate::clock_skew::{ClockSkewShared, ClockStatus};
use crate::coordinator::hamlib::RigConnState;

/// How long a condition must stay healthy before its recovery is sent.
pub(crate) const HEALTH_RECOVERY_HOLD: Duration = Duration::from_secs(60);

/// The five station health conditions, in the order of every
/// `[HealthObs; 5]` observation array.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HealthCondition {
    RigLinkLost,
    RxAudioDead,
    TxAudioDead,
    ClockSkewed,
    PttOffUnconfirmed,
}

impl HealthCondition {
    pub(crate) const ALL: [Self; 5] = [
        Self::RigLinkLost,
        Self::RxAudioDead,
        Self::TxAudioDead,
        Self::ClockSkewed,
        Self::PttOffUnconfirmed,
    ];

    /// The `condition` name in logs and the webhook payload.
    pub(crate) fn slug(self) -> &'static str {
        match self {
            Self::RigLinkLost => "rig_link_lost",
            Self::RxAudioDead => "rx_audio_dead",
            Self::TxAudioDead => "tx_audio_dead",
            Self::ClockSkewed => "clock_skewed",
            Self::PttOffUnconfirmed => "ptt_off_unconfirmed",
        }
    }

    /// How long a fault must be seen before a lost event: 60 s, or at once
    /// for an unconfirmed PTT off.
    pub(crate) fn lost_hold(self) -> Duration {
        match self {
            Self::PttOffUnconfirmed => Duration::ZERO,
            _ => Duration::from_secs(60),
        }
    }

    fn index(self) -> usize {
        self as usize
    }
}

/// One observation of one condition. `Unknown` (an input pancetta cannot
/// judge) neither opens nor closes an alert.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HealthObs {
    Fault,
    Healthy,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HealthState {
    Lost,
    Recovered,
}

impl HealthState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Lost => "lost",
            Self::Recovered => "recovered",
        }
    }
}

/// A lost or recovered event. `down_secs` is how long the fault has lasted
/// (lost) or lasted in total (recovered), in whole seconds; a lost event sent
/// after the fault cleared counts only until health returned.
/// `began_secs_ago` is `Some` only on that late lost event: the seconds since
/// the fault began, which its `It began ... ago` uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HealthEvent {
    pub condition: HealthCondition,
    pub state: HealthState,
    pub down_secs: u64,
    pub began_secs_ago: Option<u64>,
}

impl HealthEvent {
    pub(crate) fn title(&self) -> &'static str {
        use HealthCondition::*;
        use HealthState::*;
        match (self.condition, self.state) {
            (RigLinkLost, Lost) => "Station alert: rig link lost",
            (RxAudioDead, Lost) => "Station alert: receive audio is dead",
            (TxAudioDead, Lost) => "Station alert: transmit audio is dead",
            (ClockSkewed, Lost) => "Station alert: clock is skewed",
            (PttOffUnconfirmed, Lost) => "Station alert: PTT may still be keyed",
            (RigLinkLost, Recovered) => "Station recovered: rig link is back",
            (RxAudioDead, Recovered) => "Station recovered: receive audio is working",
            (TxAudioDead, Recovered) => "Station recovered: transmit audio is working",
            (ClockSkewed, Recovered) => "Station recovered: clock is within 0.3 s",
            (PttOffUnconfirmed, Recovered) => "Station recovered: PTT off confirmed",
        }
    }

    fn lead(&self) -> &'static str {
        use HealthCondition::*;
        use HealthState::*;
        match (self.condition, self.state) {
            (RigLinkLost, Lost) => {
                "The rig has stopped answering CAT polls. Transmit is held until it answers."
            }
            (RxAudioDead, Lost) => {
                "No audio is arriving from the input device, so nothing is being decoded."
            }
            (TxAudioDead, Lost) => {
                "The output device has stopped calling back. Transmit is held until it does."
            }
            (ClockSkewed, Lost) => {
                "The station clock is off by 0.3 s or more against pool.ntp.org. FT8 needs it within 0.3 s."
            }
            (PttOffUnconfirmed, Lost) => {
                "The rig did not confirm PTT off. Check the radio now; it may still be transmitting."
            }
            (RigLinkLost, Recovered) => "The rig is answering CAT polls again.",
            (RxAudioDead, Recovered) => "Audio is arriving from the input device again.",
            (TxAudioDead, Recovered) => "The output device is calling back again.",
            (ClockSkewed, Recovered) => "The latest check against pool.ntp.org is within 0.3 s.",
            (PttOffUnconfirmed, Recovered) => "The rig confirmed PTT off.",
        }
    }

    /// The lead sentence, then `It began {d} ago.` or `It lasted {d}.`
    pub(crate) fn message(&self) -> String {
        match self.state {
            HealthState::Lost => {
                let began = plain_duration(self.began_secs_ago.unwrap_or(self.down_secs));
                format!("{} It began {began} ago.", self.lead())
            }
            HealthState::Recovered => {
                let lasted = plain_duration(self.down_secs);
                format!("{} It lasted {lasted}.", self.lead())
            }
        }
    }

    /// The webhook `health_alert` payload: exactly these nine keys.
    pub(crate) fn webhook_payload(&self, utc_time: UtcTimestamp) -> Value {
        json!({
            "type": "health_alert", "source": "pancetta", "version": 1,
            "utc_time": utc_time.to_rfc3339(),
            "condition": self.condition.slug(), "state": self.state.as_str(),
            "down_secs": self.down_secs,
            "title": self.title(), "message": self.message(),
        })
    }
}

/// A duration in plain words: `under a minute`, `1 minute`, `N minutes`
/// (under 2 h) or `N hours`.
pub(crate) fn plain_duration(secs: u64) -> String {
    match secs {
        0..=59 => "under a minute".into(),
        60..=119 => "1 minute".into(),
        120..=7199 => format!("{} minutes", secs / 60),
        _ => format!("{} hours", secs / 3600),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WatchState {
    Idle,
    /// A fault seen continuously since `since`, not yet sent.
    Pending {
        since: Instant,
    },
    /// A lost event for a fault that began at `since` came due and was
    /// refused. It stays due until admitted, even after the fault clears;
    /// `healthy_since` is when health returned, while it has held since.
    Due {
        since: Instant,
        healthy_since: Option<Instant>,
    },
    /// A lost event was sent for a fault that began at `since`.
    Open {
        since: Instant,
    },
    /// An open alert, healthy continuously since `healthy_since`.
    Recovering {
        since: Instant,
        healthy_since: Instant,
    },
}

#[derive(Clone, Copy, Debug)]
struct ConditionWatch {
    state: WatchState,
    last_lost_sent: Option<Instant>,
}

/// PAN-564: the per-condition hold, recovery and dedupe state machine. Time
/// is injected as `now`, so tests drive it without sleeping.
#[derive(Debug)]
pub(crate) struct HealthWatch {
    conditions: [ConditionWatch; 5],
}

impl HealthWatch {
    pub(crate) fn new() -> Self {
        Self {
            conditions: [ConditionWatch {
                state: WatchState::Idle,
                last_lost_sent: None,
            }; 5],
        }
    }

    /// Whether a lost alert for `condition` was sent and not yet recovered.
    #[cfg(test)]
    pub(crate) fn is_open(&self, condition: HealthCondition) -> bool {
        matches!(
            self.conditions[condition.index()].state,
            WatchState::Open { .. } | WatchState::Recovering { .. }
        )
    }

    /// Advances every condition by one observation and returns the events
    /// `admit` accepted. A due event `admit` refuses stays due and is judged
    /// again on the next call; it is never dropped. A lost event still due
    /// when the fault clears is sent once admitted, with `down_secs` counted
    /// only until health returned, and its recovery follows 60 s after that
    /// send if health holds throughout.
    pub(crate) fn observe(
        &mut self,
        now: Instant,
        obs: [HealthObs; 5],
        dedupe: Duration,
        admit: &mut dyn FnMut(&HealthEvent) -> bool,
    ) -> Vec<HealthEvent> {
        let mut events = vec![];
        for condition in HealthCondition::ALL {
            let watch = &mut self.conditions[condition.index()];
            let observed = obs[condition.index()];
            watch.state = match (watch.state, observed) {
                (WatchState::Idle, HealthObs::Fault) => WatchState::Pending { since: now },
                (WatchState::Idle, _) => WatchState::Idle,
                (WatchState::Pending { since }, HealthObs::Fault) => WatchState::Pending { since },
                // Health or an input pancetta cannot judge cancels a fault
                // that has not come due yet.
                (WatchState::Pending { .. }, _) => WatchState::Idle,
                (
                    WatchState::Due {
                        since,
                        healthy_since,
                    },
                    HealthObs::Healthy,
                ) => WatchState::Due {
                    since,
                    healthy_since: Some(healthy_since.unwrap_or(now)),
                },
                (WatchState::Due { since, .. }, HealthObs::Fault | HealthObs::Unknown) => {
                    WatchState::Due {
                        since,
                        healthy_since: None,
                    }
                }
                (WatchState::Open { since }, HealthObs::Healthy) => WatchState::Recovering {
                    since,
                    healthy_since: now,
                },
                (WatchState::Open { since }, _) => WatchState::Open { since },
                (WatchState::Recovering { since, .. }, HealthObs::Fault | HealthObs::Unknown) => {
                    WatchState::Open { since }
                }
                (state @ WatchState::Recovering { .. }, HealthObs::Healthy) => state,
            };
            // A zero hold is judged on the tick the fault is first seen.
            if let WatchState::Pending { since } = watch.state {
                let held = now.saturating_duration_since(since) >= condition.lost_hold();
                let deduped = watch
                    .last_lost_sent
                    .is_none_or(|sent| now.saturating_duration_since(sent) >= dedupe);
                if held && deduped {
                    watch.state = WatchState::Due {
                        since,
                        healthy_since: None,
                    };
                }
            }
            match watch.state {
                WatchState::Due {
                    since,
                    healthy_since,
                } => {
                    let began_ago = now.saturating_duration_since(since).as_secs();
                    let event = HealthEvent {
                        condition,
                        state: HealthState::Lost,
                        down_secs: healthy_since
                            .map_or(began_ago, |h| h.saturating_duration_since(since).as_secs()),
                        began_secs_ago: healthy_since.map(|_| began_ago),
                    };
                    if admit(&event) {
                        watch.state = match healthy_since {
                            Some(healthy_since) => WatchState::Recovering {
                                since,
                                healthy_since,
                            },
                            None => WatchState::Open { since },
                        };
                        watch.last_lost_sent = Some(now);
                        events.push(event);
                    }
                }
                WatchState::Recovering {
                    since,
                    healthy_since,
                } => {
                    // The hold also counts from the lost event's send, so a
                    // late lost event is never followed within 60 s by its
                    // recovery (each is a separate, unordered POST).
                    let hold_from = watch
                        .last_lost_sent
                        .map_or(healthy_since, |sent| sent.max(healthy_since));
                    if now.saturating_duration_since(hold_from) >= HEALTH_RECOVERY_HOLD {
                        let event = HealthEvent {
                            condition,
                            state: HealthState::Recovered,
                            down_secs: healthy_since.saturating_duration_since(since).as_secs(),
                            began_secs_ago: None,
                        };
                        if admit(&event) {
                            watch.state = WatchState::Idle;
                            events.push(event);
                        }
                    }
                }
                WatchState::Idle | WatchState::Pending { .. } | WatchState::Open { .. } => {}
            }
        }
        events
    }
}

/// PAN-564: read-only handles to the five health inputs. Exposes only
/// [`HealthSources::read`], which loads; it never stores.
pub(crate) struct HealthSources {
    rig_conn_state: Arc<AtomicU8>,
    health_audio_alive: Arc<AtomicBool>,
    audio_output_alive: Arc<AtomicBool>,
    clock_skew: ClockSkewShared,
    ptt_off_unconfirmed: Arc<AtomicBool>,
    /// `false` under `--no-audio`, where the receive flag stays `false`.
    rx_monitored: bool,
}

impl HealthSources {
    pub(crate) fn from_coordinator(c: &super::super::ApplicationCoordinator) -> Self {
        Self {
            rig_conn_state: c.rig_conn_state.clone(),
            health_audio_alive: c.health_audio_alive.clone(),
            audio_output_alive: c.audio_output_alive.clone(),
            clock_skew: c.clock_skew.clone(),
            ptt_off_unconfirmed: c.ptt_off_unconfirmed.clone(),
            rx_monitored: !c.no_audio,
        }
    }

    /// One observation per condition, in [`HealthCondition::ALL`] order.
    pub(crate) fn read(&self) -> [HealthObs; 5] {
        let flag = |alive: bool| {
            if alive {
                HealthObs::Healthy
            } else {
                HealthObs::Fault
            }
        };
        let rig = match RigConnState::from_u8(self.rig_conn_state.load(Ordering::Acquire)) {
            RigConnState::PollingFailed => HealthObs::Fault,
            RigConnState::Connected => HealthObs::Healthy,
            RigConnState::NotConnected => HealthObs::Unknown,
        };
        let rx = if self.rx_monitored {
            flag(self.health_audio_alive.load(Ordering::Acquire))
        } else {
            HealthObs::Unknown
        };
        let tx = flag(self.audio_output_alive.load(Ordering::Acquire));
        let clock = match self.clock_skew.status() {
            ClockStatus::Skewed => HealthObs::Fault,
            ClockStatus::InSpec => HealthObs::Healthy,
            ClockStatus::NotMonitored
            | ClockStatus::Pending
            | ClockStatus::Unreachable
            | ClockStatus::Rechecking => HealthObs::Unknown,
        };
        let ptt = if self.ptt_off_unconfirmed.load(Ordering::Acquire) {
            HealthObs::Fault
        } else {
            HealthObs::Healthy
        };
        [rig, rx, tx, clock, ptt]
    }
}

#[cfg(test)]
#[path = "health/tests/health_watch_tests.rs"]
mod health_watch_tests;

#[cfg(test)]
#[path = "health/tests/health_message_tests.rs"]
mod health_message_tests;

#[cfg(test)]
#[path = "health/tests/health_sources_tests.rs"]
mod health_sources_tests;
