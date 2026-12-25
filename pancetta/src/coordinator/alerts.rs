//! Decode alerts run inside the supervised Autonomous task, including manual mode.
//! HTTP deliveries never hold up decode admission or TX decisions.
//! PAN-563: the same dispatcher raises called-me alerts (a decode addressed
//! to `[station].callsign`) and logged-contact alerts (one per
//! `QsoCompleted`), per target, through the same dedupe, failure pause and
//! webhook cap.
//! Webhook POSTs are capped at `alerts.webhook.max_per_minute` in any rolling
//! 60 s; alerts over the cap are held and coalesced into one summary POST
//! (PAN-361).
//! Station health alerts (PAN-564, I50) go through the same dispatcher, so
//! the failure pause and the webhook cap apply to them too.
pub(super) mod health;

use pancetta_core::time::UtcTimestamp;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pancetta_config::alerts::{AlertsConfig, DxTier};
use pancetta_qso::{PriorityScorer, PriorityTier};
use serde_json::{json, Value};
use tracing::{info, warn};

use crate::priority_evaluator::{CachedStationLookup, NeedListAvailability, NeedStatus};

pub(super) fn priority_tier(tier: DxTier) -> PriorityTier {
    match tier {
        DxTier::Atno => PriorityTier::Atno,
        DxTier::PerBandDxccNew => PriorityTier::PerBandDxccNew,
        DxTier::SpecialStation => PriorityTier::SpecialStation,
        DxTier::PerBandGridNew => PriorityTier::PerBandGridNew,
        DxTier::Standard => PriorityTier::Standard,
        DxTier::Suspect => PriorityTier::Suspect,
    }
}

fn tier_name(tier: PriorityTier) -> &'static str {
    match tier {
        PriorityTier::Atno => "atno",
        PriorityTier::PerBandDxccNew => "per_band_dxcc_new",
        PriorityTier::SpecialStation => "special_station",
        PriorityTier::PerBandGridNew => "per_band_grid_new",
        PriorityTier::Standard => "standard",
        PriorityTier::Suspect => "suspect",
    }
}

#[derive(Default)]
struct DeliveryState {
    failures: u8,
    paused_until: Option<Instant>,
}
impl DeliveryState {
    fn available(&self, now: Instant) -> bool {
        self.paused_until.is_none_or(|until| now >= until)
    }
    fn finish(&mut self, success: bool, now: Instant) {
        if success {
            self.failures = 0;
            self.paused_until = None;
        } else {
            self.failures += 1;
            if self.failures >= 3 {
                self.failures = 0;
                self.paused_until = Some(now + Duration::from_secs(300));
                warn!(target: "pancetta::alerts", "alert target paused for five minutes after three failures");
            }
        }
    }
}

/// PAN-563: which trigger raised an alert. Part of the dedupe key, so a tier
/// or pin alert never hides a later call to us (or the reverse) for
/// `dedupe_secs`. `Logged` is never put in the dedupe map: logged-contact
/// alerts dedupe once per contact through `logged_seen`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum AlertKind {
    Decode,
    Called,
    Logged,
}

/// (channel, kind, subject callsign, band). Channel 0 is the bell, 1 ntfy,
/// 2 the webhook.
type DedupeKey = (usize, AlertKind, String, String);

/// PAN-563: QSO ids remembered for the once-per-contact rule.
const LOGGED_SEEN_MAX: usize = 256;

/// PAN-563: the held-summary rank of called-me and logged-contact alerts,
/// ahead of every tier (ATNO is 1).
const PERSONAL_ALERT_RANK: u8 = 0;

/// PAN-361: the rolling window `alerts.webhook.max_per_minute` counts
/// webhook POST admissions in, summaries included.
const WEBHOOK_RATE_WINDOW: Duration = Duration::from_secs(60);
/// PAN-361: held alerts listed in one summary; `count` covers the rest, so
/// held state stays bounded under a flood of distinct calls.
const SUMMARY_LIST_MAX: usize = 20;

/// PAN-361: webhook alerts held over the per-minute cap, waiting for one
/// summary POST. Each listed entry is (tier rank, arrival sequence, payload).
/// PAN-563: called-me and logged-contact payloads are held with rank 0 and
/// keep their `type` inside a summary; `decode_alert` entries lose it.
/// PAN-564: a `health_alert` is held at rank 0 too, so routine pins never
/// evict it. When every listed entry is already rank 0, it is refused rather
/// than dropped, and the health watch offers it again.
#[derive(Default)]
struct HeldAlerts {
    count: u64,
    seq: u64,
    listed: Vec<(u8, u64, Value)>,
}
impl HeldAlerts {
    /// Counts every held alert and lists at most `SUMMARY_LIST_MAX`. Once the
    /// list is full, a new alert replaces the least rare, latest entry only if
    /// it is strictly rarer, so routine pins never push out an ATNO. Returns
    /// whether the alert is listed. PAN-564: with `must_list`, an alert that
    /// cannot be listed is not counted either, so the caller can offer it
    /// again instead of losing it.
    fn hold(&mut self, tier_rank: u8, payload: Value, must_list: bool) -> bool {
        let full = self.listed.len() >= SUMMARY_LIST_MAX;
        let replace = if full {
            self.listed
                .iter()
                .enumerate()
                .max_by_key(|(_, (rank, seq, _))| (*rank, *seq))
                .filter(|(_, (rank, _, _))| tier_rank < *rank)
                .map(|(index, _)| index)
        } else {
            None
        };
        let listed = !full || replace.is_some();
        if !listed && must_list {
            return false;
        }
        self.count += 1;
        self.seq += 1;
        let entry = (tier_rank, self.seq, payload);
        match replace {
            Some(index) => self.listed[index] = entry,
            None if listed => self.listed.push(entry),
            None => {}
        }
        listed
    }

    /// One held alert posts as itself; two or more post as a
    /// `decode_alert_summary` listing the rarest first, then in arrival order.
    /// PAN-564: a listed entry keeps its `type` unless it is a
    /// `decode_alert`, so a `health_alert` stays recognisable.
    fn body(self, max_per_minute: u32) -> Value {
        let HeldAlerts {
            count, mut listed, ..
        } = self;
        if count == 1 {
            if let Some((_, _, payload)) = listed.pop() {
                return payload;
            }
        }
        listed.sort_by_key(|(rank, seq, _)| (*rank, *seq));
        let alerts: Vec<Value> = listed
            .into_iter()
            .map(|(_, _, mut payload)| {
                if let Some(fields) = payload.as_object_mut() {
                    // PAN-563: only `decode_alert` entries lose their `type`,
                    // so a held call to us or logged contact stays readable.
                    if fields.get("type").and_then(Value::as_str) == Some("decode_alert") {
                        fields.remove("type");
                    }
                    for key in ["source", "version"] {
                        fields.remove(key);
                    }
                }
                payload
            })
            .collect();
        json!({
            "type": "decode_alert_summary", "source": "pancetta", "version": 1,
            "utc_time": UtcTimestamp::now().to_rfc3339(),
            "count": count, "window_secs": WEBHOOK_RATE_WINDOW.as_secs(),
            "max_per_minute": max_per_minute, "alerts": alerts,
        })
    }
}

/// PAN-361: what `AlertDispatcher::webhook_admit` did with a payload.
#[derive(Debug, PartialEq, Eq)]
enum WebhookAdmission {
    /// Counted against the cap; post it now.
    Post,
    /// Held for the summary `flush_due` sends.
    Held,
    /// PAN-564: over the cap with `must_list` and a full summary list of
    /// entries at least as rare. Neither held nor counted.
    Refused,
}

// PAN-361: the resolve-time guard lives in `target_guard` (shared with the
// Wavelog upload client, PAN-570); the webhook names stay for its tests.
#[cfg(test)]
pub(super) use super::target_guard::public_addrs;
pub(super) use super::target_guard::{system_lookup, TargetLookup as WebhookLookup};

/// PAN-563: whether `message` is a plain 73. A standard (i3=1/2) frame
/// says so in `standard_type`. The native i3=4 parser (compound or
/// nonstandard callsign) never sets `standard_type` and keeps the 73 in
/// `contest_exchange` instead, as `ft8_message_to_qso_type` notes.
fn is_plain_73(message: &pancetta_ft8::Ft8Message) -> bool {
    use pancetta_ft8::message::StandardMessageType;
    match message.standard_type {
        Some(kind) => kind == StandardMessageType::Final73,
        None => message.contest_exchange.as_deref() == Some("73"),
    }
}

/// PAN-361: whether the webhook client applies the resolve-time guard.
fn webhook_guard_applies(webhook: &pancetta_config::alerts::WebhookAlertConfig) -> bool {
    !webhook.allow_private_targets
}

/// PAN-361: the client webhook POSTs use. Without `allow_private_targets`
/// its resolver keeps only public addresses and it ignores proxy
/// environment variables, because a proxy would resolve the target itself
/// and bypass the guard. ntfy keeps the shared client (decision 1).
fn webhook_client(
    webhook: &pancetta_config::alerts::WebhookAlertConfig,
    lookup: WebhookLookup,
) -> reqwest::Result<reqwest::Client> {
    super::target_guard::guard_builder(
        AlertDispatcher::http_builder(),
        !webhook_guard_applies(webhook),
        lookup,
    )
    .build()
}

pub(super) struct AlertDispatcher {
    config: AlertsConfig,
    client: reqwest::Client,
    /// PAN-361: webhook POSTs only; see [`webhook_client`].
    webhook_client: reqwest::Client,
    scorer: PriorityScorer,
    lookup: CachedStationLookup,
    tui: bool,
    /// (cqdx list loaded, local logbook available) at the last log line.
    available: Option<(bool, bool)>,
    dedupe: HashMap<DedupeKey, Instant>,
    /// PAN-563: `[station].callsign`, trimmed; empty when unset or `N0CALL`,
    /// so no decode is ever called-me.
    our_callsign: String,
    /// PAN-563: the last `LOGGED_SEEN_MAX` QSO ids a logged-contact alert
    /// was considered for, oldest first.
    logged_seen: VecDeque<String>,
    delivery: [Arc<Mutex<DeliveryState>>; 2],
    /// PAN-361: admission times of webhook POSTs within `WEBHOOK_RATE_WINDOW`.
    webhook_sent: VecDeque<Instant>,
    /// PAN-361: webhook alerts held over the cap for one summary.
    webhook_held: HeldAlerts,
}
impl AlertDispatcher {
    fn http_builder() -> reqwest::ClientBuilder {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
    }

    pub(super) fn new(
        mut config: AlertsConfig,
        lookup: CachedStationLookup,
        weights: pancetta_qso::priority::PriorityWeights,
        tui: bool,
        our_callsign: &str,
    ) -> anyhow::Result<Self> {
        // PAN-361: re-check the webhook target, so a config that reached the
        // station without validation still never posts to a private or
        // plaintext target. Only the webhook channel turns off: an `Err` here
        // would fail the whole Autonomous task (its caller uses `?`) over a
        // notification target. The URL is never logged; it can carry secrets.
        if config.webhook.enabled && !config.webhook.allow_private_targets {
            if let Some(reason) = config.webhook.restricted_target() {
                warn!(target: "pancetta::alerts", "webhook alerts disabled: alerts.webhook.url {reason}; set alerts.webhook.allow_private_targets = true to accept it");
                config.webhook.enabled = false;
            }
        }
        // PAN-563: an unset station callsign never matches a decode.
        let our_callsign = our_callsign.trim();
        let our_callsign = if our_callsign.eq_ignore_ascii_case("N0CALL") {
            String::new()
        } else {
            our_callsign.to_string()
        };
        let called_on = (config.bell.enabled && config.bell.on_called)
            || (config.ntfy.enabled && config.ntfy.on_called)
            || (config.webhook.enabled && config.webhook.on_called);
        if called_on && our_callsign.is_empty() {
            warn!(target: "pancetta::alerts", "called-me alerts are on but [station].callsign is not set; none will fire");
        }
        let webhook_client = webhook_client(&config.webhook, system_lookup())?;
        Ok(Self {
            config,
            client: Self::http_builder().build()?,
            webhook_client,
            scorer: PriorityScorer::new(weights, Box::new(lookup.clone())),
            lookup,
            tui,
            available: None,
            dedupe: HashMap::new(),
            our_callsign,
            logged_seen: VecDeque::new(),
            delivery: std::array::from_fn(|_| Arc::new(Mutex::new(DeliveryState::default()))),
            webhook_sent: VecDeque::new(),
            webhook_held: HeldAlerts::default(),
        })
    }

    /// PAN-361: drops admissions older than `WEBHOOK_RATE_WINDOW` and says
    /// whether another webhook POST fits under `max_per_minute`.
    fn webhook_has_room(&mut self, now: Instant) -> bool {
        self.webhook_sent
            .retain(|sent| now.saturating_duration_since(*sent) < WEBHOOK_RATE_WINDOW);
        // `.max(1)` guards an unvalidated zero.
        self.webhook_sent.len() < self.config.webhook.max_per_minute.max(1) as usize
    }

    /// Whether delivery target `channel` (1 ntfy, 2 webhook) is not paused
    /// after three failures.
    fn target_available(&self, channel: usize, now: Instant) -> bool {
        self.delivery[channel - 1]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .available(now)
    }

    /// PAN-361: at most `max_per_minute` webhook POSTs in any rolling 60 s.
    /// `Post`: the POST is counted and goes out now. `Held`: over the cap,
    /// or while older alerts are already held, the payload is held for one
    /// summary that `flush_due` sends, so no new alert overtakes an older
    /// summary. `Refused` (only with `must_list`, PAN-564): the summary list
    /// is full of entries at least as rare, so the payload is not held.
    fn webhook_admit(
        &mut self,
        now: Instant,
        rank: u8,
        payload: &Value,
        must_list: bool,
    ) -> WebhookAdmission {
        if self.webhook_held.count > 0 || !self.webhook_has_room(now) {
            if self.webhook_held.count == 0 {
                info!(target: "pancetta::alerts", "webhook alerts over {} per minute; holding further alerts for one summary", self.config.webhook.max_per_minute);
            }
            if self.webhook_held.hold(rank, payload.clone(), must_list) || !must_list {
                return WebhookAdmission::Held;
            }
            return WebhookAdmission::Refused;
        }
        self.webhook_sent.push_back(now);
        WebhookAdmission::Post
    }

    /// PAN-564: whether any enabled ntfy or webhook target has `on_health`.
    pub(super) fn health_enabled(&self) -> bool {
        (self.config.ntfy.enabled && self.config.ntfy.on_health)
            || (self.config.webhook.enabled && self.config.webhook.on_health)
    }

    /// PAN-564: sends one health event to every enabled target with
    /// `on_health` that is not paused. Returns whether any target posted or
    /// held it (the event counts as sent) and the detached HTTP tasks. A
    /// webhook event the full summary list refuses is not held, so with no
    /// other target it is not sent and the watch offers it again. The bell
    /// never rings for a health alert.
    pub(super) fn on_health(
        &mut self,
        now: Instant,
        event: &health::HealthEvent,
    ) -> (bool, Vec<tokio::task::JoinHandle<()>>) {
        let mut tasks = vec![];
        let mut raised = vec![];
        if self.config.ntfy.enabled && self.config.ntfy.on_health && self.target_available(1, now) {
            tasks.push(deliver(
                self.client.clone(),
                self.config.ntfy.server.clone(),
                json!({
                    "topic": self.config.ntfy.topic,
                    "title": event.title(),
                    "message": event.message(),
                }),
                self.delivery[0].clone(),
                "ntfy",
            ));
            raised.push("ntfy");
        }
        if self.config.webhook.enabled
            && self.config.webhook.on_health
            && self.target_available(2, now)
        {
            let payload = event.webhook_payload(UtcTimestamp::now());
            match self.webhook_admit(now, 0, &payload, true) {
                WebhookAdmission::Post => {
                    tasks.push(deliver(
                        self.webhook_client.clone(),
                        self.config.webhook.url.clone(),
                        payload,
                        self.delivery[1].clone(),
                        "webhook",
                    ));
                    raised.push("webhook");
                }
                WebhookAdmission::Held => raised.push("webhook_held"),
                // Every listed entry is rank 0 already: not held, so the
                // watch keeps the event due and offers it again.
                WebhookAdmission::Refused => {}
            }
        }
        if !raised.is_empty() {
            info!(target: "pancetta::alerts", condition = %event.condition.slug(), state = %event.state.as_str(), down_secs = event.down_secs, channels = %raised.join(","), "health alert");
        }
        (!raised.is_empty(), tasks)
    }

    /// PAN-564: one health observation, from the Autonomous task's 250 ms
    /// timer. Does nothing, and does not call `read`, unless a target has
    /// `on_health`. `now` is injected so tests drive the holds without
    /// sleeping. Observe only: `read` loads health inputs, nothing here
    /// writes a TX-gate input.
    pub(super) fn observe_health(
        &mut self,
        watch: &Mutex<health::HealthWatch>,
        read: impl FnOnce() -> [health::HealthObs; 5],
        now: Instant,
    ) -> Vec<tokio::task::JoinHandle<()>> {
        if !self.health_enabled() {
            return vec![];
        }
        let dedupe = Duration::from_secs(self.config.dedupe_secs);
        let mut tasks = vec![];
        let mut watch = watch
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        watch.observe(now, read(), dedupe, &mut |event| {
            let (admitted, sent) = self.on_health(now, event);
            tasks.extend(sent);
            admitted
        });
        tasks
    }

    /// PAN-361: posts the webhook alerts held over the per-minute cap, once
    /// the rolling window has room, as one `decode_alert_summary` (or as a
    /// plain `decode_alert` when only one was held). Called from the
    /// Autonomous task's 250 ms slot-poll timer, so a quiet band still
    /// flushes. Never posts while the webhook target is paused: a pause
    /// delays the summary, it never drops it.
    pub(super) fn flush_due(&mut self, now: Instant) -> Option<tokio::task::JoinHandle<()>> {
        if self.webhook_held.count == 0 || !self.webhook_has_room(now) {
            return None;
        }
        let available = self.delivery[1]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .available(now);
        if !available {
            return None;
        }
        let held = std::mem::take(&mut self.webhook_held);
        let count = held.count;
        self.webhook_sent.push_back(now);
        info!(target: "pancetta::alerts", held = count, "webhook alert summary");
        Some(deliver(
            self.webhook_client.clone(),
            self.config.webhook.url.clone(),
            held.body(self.config.webhook.max_per_minute),
            self.delivery[1].clone(),
            "webhook",
        ))
    }

    /// Returns bell admission and detached single-attempt HTTP tasks.
    pub(super) fn on_decode(
        &mut self,
        decoded: &pancetta_ft8::DecodedMessage,
        live_dial: u64,
        pins: &[String],
    ) -> (bool, Vec<tokio::task::JoinHandle<()>>) {
        if !(self.config.bell.enabled || self.config.ntfy.enabled || self.config.webhook.enabled)
            || super::is_stale_band_decode(decoded.captured_dial_hz, live_dial)
        {
            return (false, vec![]);
        }
        let Some(call) = decoded.message.from_callsign.as_deref() else {
            return (false, vec![]);
        };
        let call = call.trim_matches(['<', '>']).to_uppercase();
        if call.is_empty() || call == "..." {
            return (false, vec![]);
        }
        let pinned = pins.iter().any(|p| p.eq_ignore_ascii_case(&call));
        let cq = pancetta_qso::autonomous::is_cq_message(&decoded.text);
        let dial = decoded.captured_dial_hz.unwrap_or(live_dial) as f64;
        let band = pancetta_qso::utils::frequency_to_band(dial).to_lowercase();
        let scored = self.scorer.score_tiered_explained(
            &call,
            decoded.message.grid_square.as_deref(),
            decoded.snr_db as i8,
            dial,
        );
        let loaded = matches!(
            self.lookup.dxcc_need_list(),
            NeedListAvailability::Loaded { .. }
        );
        let local = self.lookup.local_log_available();
        if self.available != Some((loaded, local)) {
            self.available = Some((loaded, local));
            if !loaded && local {
                info!(target: "pancetta::alerts", "cqdx need list unavailable; tier alerts use the local logbook");
            } else if !loaded {
                info!(target: "pancetta::alerts", "cqdx need list unavailable; tier alerts limited to local per-band evidence");
            } else {
                info!(target: "pancetta::alerts", "cqdx need list available for tier alerts");
            }
        }
        // Unknown needed-list fallback is a scoring heuristic, never evidence for an alert.
        // PAN-347: a local logbook verdict is evidence, like a loaded cqdx list.
        let mut tier = scored.score.tier;
        if tier == PriorityTier::PerBandDxccNew
            && self.lookup.dxcc_need_verdict(&call).0 == NeedStatus::Unknown
            && !scored.factors.dxcc_new_on_band
        {
            tier = if scored.factors.notable || scored.factors.special_event_callsign {
                PriorityTier::SpecialStation
            } else if scored.factors.grid_new_on_band {
                PriorityTier::PerBandGridNew
            } else {
                PriorityTier::Standard
            };
        }
        let payload = json!({
            "type": "decode_alert", "source": "pancetta", "version": 1,
            "utc_time": UtcTimestamp::try_from(decoded.timestamp).expect("system time is within jiff's range").to_rfc3339(),
            "callsign": call,
            "entity": pancetta_core::dxcc::entity_for_callsign(&call).unwrap_or("unknown entity"),
            "band": band, "audio_offset_hz": decoded.frequency_offset,
            "snr_db": decoded.snr_db, "tier": tier_name(tier),
            "tier_rank": 6 - tier as u8,
            "trigger": if pinned { "watchlist" } else { "tier" }, "watchlisted": pinned,
        });
        let now = Instant::now();
        let window = Duration::from_secs(self.config.dedupe_secs);
        self.dedupe
            .retain(|_, seen| now.duration_since(*seen) < window);
        let entity = pancetta_core::dxcc::entity_for_callsign(&call).unwrap_or("unknown entity");
        let decode_ntfy = json!({
            "topic": self.config.ntfy.topic,
            "title": format!("Decode alert: {} - {}", call, if tier == PriorityTier::Atno { "all-time new entity" } else { tier_name(tier) }),
            "message": format!("{} ({}) {} on {} at {} Hz, SNR {}", call, entity, if cq { "CQ" } else { "heard" }, band, decoded.frequency_offset, decoded.snr_db),
        });
        // PAN-563: decided once per decode from typed fields only.
        let called = self.called_me(decoded, &call);
        let called_alert = called.then(|| {
            let payload = json!({
                "type": "called_me_alert", "source": "pancetta", "version": 1,
                "utc_time": UtcTimestamp::try_from(decoded.timestamp).expect("system time is within jiff's range").to_rfc3339(),
                "callsign": call, "entity": entity,
                "band": band, "audio_offset_hz": decoded.frequency_offset,
                "snr_db": decoded.snr_db, "text": decoded.text,
            });
            let ntfy = json!({
                "topic": self.config.ntfy.topic,
                "title": format!("{call} is calling you"),
                "message": format!("{} ({}) called you on {} at {} Hz, SNR {}: {}", call, entity, band, decoded.frequency_offset, decoded.snr_db, decoded.text),
            });
            (payload, ntfy)
        });
        let channels = [
            (
                self.config.bell.enabled && self.tui,
                self.config.bell.min_tier,
                self.config.bell.on_called,
            ),
            (
                self.config.ntfy.enabled,
                self.config.ntfy.min_tier,
                self.config.ntfy.on_called,
            ),
            (
                self.config.webhook.enabled,
                self.config.webhook.min_tier,
                self.config.webhook.on_called,
            ),
        ];
        let mut bell = false;
        let mut tasks = vec![];
        let mut raised = vec![];
        let mut called_raised = vec![];
        for (channel, (enabled, min_tier, on_called)) in channels.into_iter().enumerate() {
            if !enabled {
                continue;
            }
            // PAN-563 D5: a call to us on a target with `on_called` is
            // handled as a called-me alert only, even when deduped.
            if let (true, Some((called_payload, called_ntfy))) = (on_called, &called_alert) {
                let key = (channel, AlertKind::Called, call.clone(), band.clone());
                if let Some(label) = self.raise(
                    channel,
                    Some(key),
                    PERSONAL_ALERT_RANK,
                    called_payload,
                    called_ntfy,
                    now,
                    &mut bell,
                    &mut tasks,
                ) {
                    called_raised.push(label);
                }
                continue;
            }
            if !(pinned || cq && tier >= priority_tier(min_tier)) {
                continue;
            }
            let key = (channel, AlertKind::Decode, call.clone(), band.clone());
            if let Some(label) = self.raise(
                channel,
                Some(key),
                6 - tier as u8,
                &payload,
                &decode_ntfy,
                now,
                &mut bell,
                &mut tasks,
            ) {
                raised.push(label);
            }
        }
        if !raised.is_empty() {
            info!(target: "pancetta::alerts", callsign = %call, tier = tier_name(tier), trigger = %payload["trigger"], band = %band, offset_hz = decoded.frequency_offset, entity = %payload["entity"], channels = %raised.join(","), "decode alert");
        }
        if !called_raised.is_empty() {
            info!(target: "pancetta::alerts", callsign = %call, band = %band, offset_hz = decoded.frequency_offset, snr_db = decoded.snr_db, entity = %entity, channels = %called_raised.join(","), "called-me alert");
        }
        (bell, tasks)
    }

    /// PAN-563: whether `decoded` is addressed to our callsign, decided by
    /// the shared [`pancetta_core::callsign::decode_directed_at_us`]
    /// predicate on the typed destination (compound and resolved hashed
    /// forms match; `<...>` never does). A plain 73 needs no reply, so it is
    /// not a call; our own frame is never a call to us. `sender` is the
    /// trimmed, upper-cased sender `on_decode` already checked.
    fn called_me(&self, decoded: &pancetta_ft8::DecodedMessage, sender: &str) -> bool {
        use pancetta_core::callsign::{callsigns_match, decode_directed_at_us};
        !self.our_callsign.is_empty()
            && decode_directed_at_us(decoded.message.to_callsign.as_deref(), &self.our_callsign)
            && !is_plain_73(&decoded.message)
            && !callsigns_match(sender, &self.our_callsign)
    }

    /// PAN-563: raises a logged-contact alert on each target with
    /// `on_logged`, once per contact (keyed by its QSO id, never by
    /// `dedupe_secs`). Returns bell admission and detached single-attempt
    /// HTTP tasks, like [`Self::on_decode`]. The QSO id never appears in a
    /// payload.
    pub(super) fn on_logged(
        &mut self,
        logged: &crate::message_bus::ContactLogged,
    ) -> (bool, Vec<tokio::task::JoinHandle<()>>) {
        let channels = [
            self.config.bell.enabled && self.tui && self.config.bell.on_logged,
            self.config.ntfy.enabled && self.config.ntfy.on_logged,
            self.config.webhook.enabled && self.config.webhook.on_logged,
        ];
        if !channels.contains(&true) || self.logged_seen.contains(&logged.qso_uuid) {
            return (false, vec![]);
        }
        // Marked seen even when every target is paused: once per contact.
        if self.logged_seen.len() >= LOGGED_SEEN_MAX {
            self.logged_seen.pop_front();
        }
        self.logged_seen.push_back(logged.qso_uuid.clone());
        let entity =
            pancetta_core::dxcc::entity_for_callsign(&logged.callsign).unwrap_or("unknown entity");
        let payload = json!({
            "type": "qso_logged_alert", "source": "pancetta", "version": 1,
            "utc_time": logged.logged_at.to_rfc3339(),
            "callsign": logged.callsign, "entity": entity,
            "band": logged.band.as_deref().unwrap_or("unknown"),
            "mode": logged.mode,
            "rst_sent": logged.rst_sent, "rst_received": logged.rst_received,
        });
        let rst = |r: Option<i8>| {
            r.map(|v| format!("{v:+}"))
                .unwrap_or_else(|| "--".to_string())
        };
        let ntfy = json!({
            "topic": self.config.ntfy.topic,
            "title": format!("QSO logged: {}", logged.callsign),
            "message": format!(
                "QSO with {} ({}) logged on {} {} (RST {}/{})",
                logged.callsign,
                entity,
                logged.band.as_deref().unwrap_or("unknown band"),
                logged.mode,
                rst(logged.rst_sent),
                rst(logged.rst_received),
            ),
        });
        let now = Instant::now();
        let mut bell = false;
        let mut tasks = vec![];
        let mut raised = vec![];
        for (channel, on) in channels.into_iter().enumerate() {
            if !on {
                continue;
            }
            if let Some(label) = self.raise(
                channel,
                None,
                PERSONAL_ALERT_RANK,
                &payload,
                &ntfy,
                now,
                &mut bell,
                &mut tasks,
            ) {
                raised.push(label);
            }
        }
        if !raised.is_empty() {
            info!(target: "pancetta::alerts", callsign = %logged.callsign, band = logged.band.as_deref().unwrap_or("unknown"), mode = %logged.mode, kind = ?AlertKind::Logged, channels = %raised.join(","), "logged-contact alert");
        }
        (bell, tasks)
    }

    /// The one rules path every alert kind goes through (PAN-563 D12): the
    /// dedupe check and insert (when `key` is set), the three-failure pause,
    /// the 4096-entry dedupe cap, the webhook per-minute cap and hold, then
    /// the bell admission or a detached single-attempt delivery. Returns the
    /// channel label, or `None` when deduped or paused.
    #[allow(clippy::too_many_arguments)]
    fn raise(
        &mut self,
        channel: usize,
        key: Option<DedupeKey>,
        held_rank: u8,
        webhook_payload: &Value,
        ntfy_body: &Value,
        now: Instant,
        bell: &mut bool,
        tasks: &mut Vec<tokio::task::JoinHandle<()>>,
    ) -> Option<&'static str> {
        if key
            .as_ref()
            .is_some_and(|key| self.dedupe.contains_key(key))
        {
            return None;
        }
        if channel > 0 {
            let state = &self.delivery[channel - 1];
            let guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !guard.available(now) {
                return None;
            }
        }
        if let Some(key) = key {
            // Hard cap also bounds memory under maliciously varied decodes.
            if self.dedupe.len() >= 4096 {
                if let Some(oldest) = self
                    .dedupe
                    .iter()
                    .min_by_key(|(_, seen)| **seen)
                    .map(|(key, _)| key.clone())
                {
                    self.dedupe.remove(&oldest);
                }
            }
            self.dedupe.insert(key, now);
        }
        // PAN-361: the webhook cap; see `webhook_admit`.
        if channel == 2
            && self.webhook_admit(now, held_rank, webhook_payload, false) != WebhookAdmission::Post
        {
            return Some("webhook_held");
        }
        if channel == 0 {
            *bell = true;
            return Some("bell");
        }
        let (client, url, body, label) = if channel == 1 {
            (
                self.client.clone(),
                self.config.ntfy.server.clone(),
                ntfy_body.clone(),
                "ntfy",
            )
        } else {
            (
                self.webhook_client.clone(),
                self.config.webhook.url.clone(),
                webhook_payload.clone(),
                "webhook",
            )
        };
        tasks.push(deliver(
            client,
            url,
            body,
            self.delivery[channel - 1].clone(),
            label,
        ));
        Some(label)
    }
}

fn deliver(
    client: reqwest::Client,
    url: String,
    body: Value,
    state: Arc<Mutex<DeliveryState>>,
    channel: &'static str,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let success = client
            .post(url)
            .json(&body)
            .send()
            .await
            .is_ok_and(|r| r.status().is_success());
        if !success {
            // Do not print URL-bearing reqwest errors: webhook URLs can contain secrets.
            warn!(target: "pancetta::alerts", channel, "alert delivery failed");
        }
        state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .finish(success, Instant::now());
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::{
        matchers::{body_partial_json, method, path},
        Mock, MockServer, ResponseTemplate,
    };

    fn decode(call: &str, cq: bool) -> pancetta_ft8::DecodedMessage {
        let mut msg = pancetta_ft8::DecodedMessage::new(
            pancetta_ft8::Ft8Message {
                from_callsign: Some(call.into()),
                grid_square: Some("FN42".into()),
                ..Default::default()
            },
            -8.0,
            1.0,
            1500.0,
            0.0,
        );
        msg.text = if cq {
            format!("CQ {call} FN42")
        } else {
            format!("K1ABC {call} -08")
        };
        msg.captured_dial_hz = Some(14_074_000);
        msg
    }
    fn dispatcher(config: AlertsConfig, tui: bool) -> AlertDispatcher {
        AlertDispatcher::new(
            config,
            CachedStationLookup::new(),
            Default::default(),
            tui,
            "",
        )
        .unwrap()
    }
    async fn complete(tasks: Vec<tokio::task::JoinHandle<()>>) {
        for task in tasks {
            task.await.unwrap();
        }
    }
    #[test]
    fn alternate_prefix_alert_uses_entity_needed_verdict() {
        let lookup = CachedStationLookup::new();
        lookup.update_needed_dxcc(["JA".into(), "K".into()].into());
        lookup.update_needed_atno(["JA".into(), "K".into()].into());
        let mut config = AlertsConfig::default();
        config.bell.enabled = true;
        config.bell.min_tier = DxTier::Atno;
        let mut dispatcher =
            AlertDispatcher::new(config.clone(), lookup.clone(), Default::default(), true, "")
                .unwrap();
        for call in ["7K1ABC", "JR1ABC", "JH1ABC", "KG4OJT"] {
            assert_eq!(lookup.needed_atno_shown(call), (true, true), "{call}");
            assert!(
                dispatcher.on_decode(&decode(call, true), 14_074_000, &[]).0,
                "{call}"
            );
        }
        assert!(
            !dispatcher
                .on_decode(&decode("KH6ABC", true), 14_074_000, &[])
                .0
        );

        lookup.update_needed_atno(Default::default());
        let mut needed_only =
            AlertDispatcher::new(config.clone(), lookup.clone(), Default::default(), true, "")
                .unwrap();
        assert_eq!(lookup.needed_atno_shown("7K1ABC"), (true, false));
        assert!(
            !needed_only
                .on_decode(&decode("7K1ABC", true), 14_074_000, &[])
                .0
        );
        config.bell.min_tier = DxTier::PerBandDxccNew;
        let mut needed_threshold =
            AlertDispatcher::new(config, lookup, Default::default(), true, "").unwrap();
        assert!(
            needed_threshold
                .on_decode(&decode("7K1ABC", true), 14_074_000, &[])
                .0
        );
    }

    #[tokio::test]
    async fn alerts_watchlist_webhook_json_and_dedupe_and_stale_band() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/hook"))
            .and(body_partial_json(json!({
                "type":"decode_alert", "source":"pancetta", "version":1,
                "callsign":"VP8ABC", "band":"20m", "audio_offset_hz":1500.0,
                "snr_db":-8.0, "trigger":"watchlist", "watchlisted":true,
            })))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
        let mut config = AlertsConfig::default();
        config.webhook.enabled = true;
        config.webhook.allow_private_targets = true;
        config.webhook.url = format!("{}/hook", server.uri());
        let mut d = dispatcher(config, false);
        let msg = decode("VP8ABC", false);
        let pins = vec!["VP8ABC".into()];
        assert!(d.on_decode(&msg, 7_074_000, &pins).1.is_empty());
        complete(d.on_decode(&msg, 14_074_000, &pins).1).await;
        assert!(d.on_decode(&msg, 14_074_000, &pins).1.is_empty());
        let requests = server.received_requests().await.unwrap();
        let payload: Value = requests[0].body_json().unwrap();
        assert!(payload["entity"].as_str().unwrap().contains("Falkland"));
        assert_eq!(payload["tier_rank"], 2);
    }
    #[tokio::test]
    async fn alerts_ntfy_json_root_and_per_channel_tiers() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/"))
            .and(body_partial_json(json!({"topic":"ham"})))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(path("/hook"))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        let mut config = AlertsConfig::default();
        config.ntfy.enabled = true;
        config.ntfy.server = server.uri();
        config.ntfy.topic = "ham".into();
        config.ntfy.min_tier = DxTier::SpecialStation;
        config.webhook.enabled = true;
        config.webhook.allow_private_targets = true;
        config.webhook.url = format!("{}/hook", server.uri());
        config.webhook.min_tier = DxTier::PerBandDxccNew;
        let mut d = dispatcher(config, false);
        // Local per-band evidence remains valid without a loaded cqdx list.
        complete(d.on_decode(&decode("VP8PJ", true), 14_074_000, &[]).1).await;
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 2);
        let ntfy: Value = requests
            .iter()
            .find(|r| r.url.path() == "/")
            .unwrap()
            .body_json()
            .unwrap();
        assert!(ntfy["message"].as_str().unwrap().contains("1500"));
        assert!(ntfy["message"].as_str().unwrap().contains("20m"));
    }
    #[tokio::test]
    async fn alerts_non_cq_requires_pin_bell_is_tui_only_and_unknown_entity() {
        let mut config = AlertsConfig::default();
        config.bell.enabled = true;
        let mut d = dispatcher(config.clone(), true);
        assert!(!d.on_decode(&decode("VP8PJ", false), 14_074_000, &[]).0);
        assert!(!d.on_decode(&decode("VP8PJ", true), 14_074_000, &[]).0); // below ATNO
        assert!(
            d.on_decode(&decode("QZ9ZZ", false), 14_074_000, &["QZ9ZZ".into()])
                .0
        );
        assert!(
            !dispatcher(config, false)
                .on_decode(&decode("QZ9ZZ", false), 14_074_000, &["QZ9ZZ".into()])
                .0
        );
        assert_eq!(pancetta_core::dxcc::entity_for_callsign("QZ9ZZ"), None);
    }
    #[tokio::test]
    async fn alerts_delivery_three_failures_pause_and_resume_without_retry() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(500))
            .expect(4)
            .mount(&server)
            .await;
        let mut config = AlertsConfig::default();
        config.webhook.enabled = true;
        config.webhook.allow_private_targets = true;
        config.webhook.url = server.uri();
        let mut d = dispatcher(config, false);
        for call in ["VP8PJ", "T88AA", "JA1ABC"] {
            complete(
                d.on_decode(&decode(call, false), 14_074_000, &[call.into()])
                    .1,
            )
            .await;
        }
        assert!(d
            .on_decode(&decode("K1ABC", false), 14_074_000, &["K1ABC".into()])
            .1
            .is_empty());
        let mut state = d.delivery[1].lock().unwrap();
        assert!(!state.available(Instant::now()));
        assert!(state.available(Instant::now() + Duration::from_secs(301)));
        state.paused_until = Some(Instant::now() - Duration::from_secs(1));
        drop(state);
        complete(
            d.on_decode(&decode("K1ABC", false), 14_074_000, &["K1ABC".into()])
                .1,
        )
        .await;
    }
    #[tokio::test]
    async fn alerts_redirect_is_failure_and_unknown_entity_payload_is_explicit() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(body_partial_json(json!({
                "entity": "unknown entity", "callsign": "QZ9ZZ", "trigger": "watchlist",
                "tier": "per_band_grid_new", "tier_rank": 4,
            })))
            .respond_with(ResponseTemplate::new(302).insert_header("Location", "/redirected"))
            .expect(1)
            .mount(&server)
            .await;
        let mut config = AlertsConfig::default();
        config.webhook.enabled = true;
        config.webhook.allow_private_targets = true;
        config.webhook.url = server.uri();
        let mut d = dispatcher(config, false);
        complete(
            d.on_decode(&decode("QZ9ZZ", false), 14_074_000, &["QZ9ZZ".into()])
                .1,
        )
        .await;
        assert_eq!(d.delivery[1].lock().unwrap().failures, 1);
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[test]
    fn alerts_all_six_config_tiers_map_without_renumbering() {
        for (config, runtime) in [
            (DxTier::Atno, PriorityTier::Atno),
            (DxTier::PerBandDxccNew, PriorityTier::PerBandDxccNew),
            (DxTier::SpecialStation, PriorityTier::SpecialStation),
            (DxTier::PerBandGridNew, PriorityTier::PerBandGridNew),
            (DxTier::Standard, PriorityTier::Standard),
            (DxTier::Suspect, PriorityTier::Suspect),
        ] {
            assert_eq!(priority_tier(config), runtime);
        }
    }
}

#[cfg(test)]
mod evidence_tests {
    use super::*;
    use std::io::Write;

    #[derive(Clone)]
    struct Log(Arc<Mutex<Vec<u8>>>);
    impl Write for Log {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    fn cq(call: &str, dial: u64) -> pancetta_ft8::DecodedMessage {
        let mut msg = pancetta_ft8::DecodedMessage::new(
            pancetta_ft8::Ft8Message {
                from_callsign: Some(call.into()),
                ..Default::default()
            },
            -8.0,
            1.0,
            1500.0,
            0.0,
        );
        msg.text = format!("CQ {call} FN42");
        msg.captured_dial_hz = Some(dial);
        msg
    }
    #[test]
    fn alerts_atno_bell_info_availability_and_window_expiry() {
        // Exact log counts need process isolation: parallel scoped subscribers
        // share tracing's callsite interest cache and can miss an event.
        if std::env::var_os("PAN261_ALERT_LOG_CHILD").is_none() {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "coordinator::alerts::evidence_tests::alerts_atno_bell_info_availability_and_window_expiry", "--nocapture", "--test-threads=1"])
                .env("PAN261_ALERT_LOG_CHILD", "1")
                .output().unwrap();
            assert!(
                result.status.success(),
                "{}{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
            return;
        }
        let log = Log(Arc::default());
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        let lookup = CachedStationLookup::new();
        lookup.update_needed_atno(["VP8".into()].into());
        let mut config = AlertsConfig::default();
        config.bell.enabled = true;
        let mut d =
            AlertDispatcher::new(config, lookup.clone(), Default::default(), true, "").unwrap();
        let msg = cq("VP8ABC", 14_074_000);
        assert!(d.on_decode(&msg, 14_074_000, &[]).0);
        assert!(!d.on_decode(&msg, 14_074_000, &[]).0);
        for seen in d.dedupe.values_mut() {
            *seen -= Duration::from_secs(301);
        }
        assert!(d.on_decode(&msg, 14_074_000, &[]).0);
        let other_band = cq("VP8ABC", 7_074_000);
        assert!(d.on_decode(&other_band, 7_074_000, &[]).0);
        lookup.update_needed_dxcc(["VP8".into()].into());
        d.on_decode(&msg, 14_074_000, &[]);
        let text = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
        assert_eq!(text.matches("cqdx need list unavailable;").count(), 1);
        assert_eq!(text.matches("cqdx need list available for").count(), 1);
        assert_eq!(text.matches("decode alert").count(), 3);
        assert!(text.contains("INFO"));
        assert!(text.contains("VP8ABC"));
        assert!(text.contains("atno"));
    }
    #[test]
    fn alerts_unknown_fallback_suppressed_but_local_band_evidence_allowed() {
        let mut config = AlertsConfig::default();
        config.bell.enabled = true;
        config.bell.min_tier = DxTier::PerBandDxccNew;
        let mut d = AlertDispatcher::new(
            config,
            CachedStationLookup::new(),
            Default::default(),
            true,
            "",
        )
        .unwrap();
        // Without a known dial neither local-band nor remote needed-list evidence exists.
        assert!(!d.on_decode(&cq("VP8PJ", 0), 0, &[]).0);
        assert!(d.on_decode(&cq("VP8PJ", 14_074_000), 14_074_000, &[]).0);
    }
    #[tokio::test]
    async fn local_logbook_atno_alerts_without_cqdx() {
        // PAN-347: an entity absent from qsos.adi is ATNO evidence offline.
        use crate::priority_evaluator::test_support::{adif, seeded_lookup};
        let (_tmp, lookup) = seeded_lookup(&adif(&[("JA1ABC", "FT8", 14.074, "")]), "K5ARH").await;
        lookup.set_need_lists_loading();
        lookup.mark_need_lists_unavailable("connection refused", true);
        let mut config = AlertsConfig::default();
        config.bell.enabled = true;
        config.bell.min_tier = DxTier::Atno;
        let mut d =
            AlertDispatcher::new(config.clone(), lookup.clone(), Default::default(), true, "")
                .unwrap();
        let tier = d
            .scorer
            .score_tiered_explained("ZL1ABC", None, -8, 14_074_000.0)
            .score
            .tier;
        assert_eq!(tier, PriorityTier::Atno);
        assert!(d.on_decode(&cq("ZL1ABC", 14_074_000), 14_074_000, &[]).0);
        // Without the local log, the same CQ never reaches the ATNO threshold.
        let mut unseeded = AlertDispatcher::new(
            config,
            CachedStationLookup::new(),
            Default::default(),
            true,
            "",
        )
        .unwrap();
        assert!(
            !unseeded
                .on_decode(&cq("ZL1ABC", 14_074_000), 14_074_000, &[])
                .0
        );
    }
    #[test]
    fn alerts_special_tier_only_reaches_special_threshold() {
        let lookup = CachedStationLookup::new();
        lookup.update_needed_dxcc(Default::default());
        lookup.seed_worked_dxcc_from_list(vec![("20m".into(), "K1ABC".into())]);
        let mut config = AlertsConfig::default();
        config.bell.enabled = true;
        config.bell.min_tier = DxTier::SpecialStation;
        let mut d =
            AlertDispatcher::new(config.clone(), lookup.clone(), Default::default(), true, "")
                .unwrap();
        // W1A is a recognized special station; its US entity was already worked on this band.
        let msg = cq("W1A", 14_074_000);
        let tier = d
            .scorer
            .score_tiered_explained("W1A", None, -8, 14_074_000.0)
            .score
            .tier;
        assert_eq!(tier, PriorityTier::SpecialStation);
        assert!(d.on_decode(&msg, 14_074_000, &[]).0);
        config.bell.min_tier = DxTier::PerBandDxccNew;
        assert!(
            !AlertDispatcher::new(config, lookup, Default::default(), true, "")
                .unwrap()
                .on_decode(&msg, 14_074_000, &[])
                .0
        );
    }
}

#[cfg(test)]
#[path = "alerts/tests/tls_security_tests.rs"]
mod tls_security_tests;

#[cfg(test)]
#[path = "alerts/tests/webhook_target_guard_tests.rs"]
mod webhook_target_guard_tests;

#[cfg(test)]
#[path = "alerts/tests/webhook_rate_limit_tests.rs"]
mod webhook_rate_limit_tests;

#[cfg(test)]
#[path = "alerts/tests/webhook_dns_guard_tests.rs"]
mod webhook_dns_guard_tests;

#[cfg(test)]
#[path = "alerts/tests/health_alert_tests.rs"]
mod health_alert_tests;

#[cfg(test)]
#[path = "alerts/tests/called_me_alert_tests.rs"]
mod called_me_alert_tests;

#[cfg(test)]
#[path = "alerts/tests/logged_alert_tests.rs"]
mod logged_alert_tests;
