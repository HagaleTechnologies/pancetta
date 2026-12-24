# What will bite you about called-me and logged-contact alerts?

PAN-563 adds two opt-in triggers to the alert dispatcher
(`pancetta/src/coordinator/alerts.rs`): `on_called` for a decode addressed to
`[station].callsign`, and `on_logged` for a logged contact, each per target
(`[alerts.bell]`, `[alerts.ntfy]`, `[alerts.webhook]`). The decision record is
`docs/DECISIONS/2026-11-04-tier-alerts-and-watchlist.md`. These are the traps.

1. **The dedupe key needs the alert kind.** The map was keyed by channel,
   callsign and band. With that key, a CQ or pin alert for DL1ABC on 20m
   hides DL1ABC's later call to us for `dedupe_secs` (300 s by default),
   which is exactly the alert the operator wanted. The kind is part of the
   key so the two kinds deduplicate separately on one target.
2. **`HeldAlerts::body` keeps `type` only for the new kinds.** A
   `decode_alert_summary` strips `type`, `source` and `version` from every
   held entry. Stripping `type` from called-me and logged-contact entries
   would leave a receiver unable to tell them from decode alerts, so `type`
   is kept on any entry whose `type` is not `decode_alert`. Do not strip it
   unconditionally again: existing summaries stay byte-identical only
   because the decode alert path is unchanged.
3. **`qso_uuid` never leaves the process.** `ContactLogged` carries the QSO
   id so the dispatcher can send one alert per contact (it remembers the
   last 256 ids). Like `RecentQsoOutcome::qso_uuid`, it is internal only.
   Never add it to the qso_logged_alert payload or the ntfy text; the
   logged-alert test asserts the request body does not contain it.
4. **The band comes from `completed_rf_frequency_hz`, never `frequency`.**
   `QsoMetadata.frequency` holds the audio offset (for example 1500 Hz) for
   the life of the QSO. `completed_rf_frequency_hz` is dial plus offset,
   stamped at completion, and `None` when no dial was known; then the band
   is `unknown`. Reading `frequency` gives no band or a wrong one.
5. **`complete_one_qso` puts 14.074 MHz in the offset field.** The helper in
   `pancetta/src/coordinator/qso/tests/replay_local_log_tests.rs` passes
   14,074,000 as the audio offset, so a band derived from it looks right for
   the wrong reason. A test that proves the band from a real dial needs its
   own helper at a 1500 Hz offset with `operating_frequency_hz` set.
6. **The CONFIG.md Notes-cell identifier rule.** The `config_md_tables` guard
   resolves every backticked snake_case word in a Notes cell of an
   `[alerts.*]` table against that row's own section. Write payload names
   such as called_me_alert without backticks, and reference another section
   as `[station].callsign`.
7. **The key-consumer test cannot see per-target use.**
   `pancetta-config/tests/serialized_key_consumers.rs` matches leaf names
   lexically, so one reader of `on_called` anywhere satisfies all three
   `alerts.*.on_called` paths. A target whose key is never read would still
   pass. The per-target independence tests (one key on, all three targets
   enabled against mocks, exactly one target fires) are what prove each key
   turns on its own target only.
8. **A compound-call 73 has no `standard_type`.** The native i3=4 parser
   (`parse_nonstd_call` in `pancetta-ft8/src/message.rs`) never sets
   `standard_type`; it keeps RRR, RR73 or 73 in `contest_exchange`. A check
   for `Final73` alone lets `<K5TEST> PJ4/DL1ABC 73` alert as a call once the
   caller's dedupe entry has expired. `Ft8Message::from_text` does set
   `Final73` for that text, so a test built with it hides the bug; build the
   frame with `standard_type: None` and `contest_exchange: Some("73")`.
