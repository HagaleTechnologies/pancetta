# What will bite you about station health alerts?

PAN-564 sends an ntfy or webhook alert when the station stops working and
again when it recovers (`pancetta/src/coordinator/alerts/health.rs`, config
`on_health` on `[alerts.ntfy]` and `[alerts.webhook]`,
[I50](../../docs/invariants.md#i50)). These are the traps.

1. **`--headless` never builds `ReadinessSources`.** The readiness snapshot
   is built only by the TUI relay, so a headless station has no strip to
   watch. `HealthSources` loads the five coordinator atomics itself, in the
   Autonomous task's 250 ms arm, which runs headless and in manual mode.
2. **"Not faulted" is not "healthy".** Under `--no-audio` the receive flag
   stays `false` for the whole run, and after a clock step the status reads
   `Rechecking` for up to 30 minutes. Both are `Unknown`, which neither opens
   nor closes an alert. Treating them as Fault would send a false lost
   alert; treating them as Healthy would send a false recovery.
3. **`NotConnected` is not a fault.** It also means a mock rig, rig control
   off or not tried yet. Only `PollingFailed` (5 s of failed polls on a real
   rig) is a rig-link fault, the same rule the TX hard mute uses (I18).
4. **A zero hold is judged on the tick the fault is first seen.** The
   unconfirmed PTT-off latch alerts at once: `Idle` plus Fault becomes
   `Pending` and is checked against the hold in the same `observe` call.
   Checking only on the next tick would delay it by 250 ms and miss a latch
   seen once.
5. **`HeldAlerts::body` used to strip every `type`.** Summary entries lost
   their discriminator, so a held `health_alert` looked like a decode. It now
   strips `type` only from `decode_alert` entries; `source` and `version` go
   from all.
6. **A restarted Autonomous task keeps its feeds (PAN-604).** The coordinator
   keeps `waterfall_to_auto_rx`, and each start hands its task a clone. The
   supervisor's restart (`restart_autonomous_component`) first drops rows
   queued while no task read them. A `start_*` the supervisor re-runs must
   never `take()` a coordinator field; keep the field and clone it, as
   `DecodePipelineHandles` and `get_or_create_channel` do. The health watch
   lives on the coordinator (`health_watch`), so open alerts and dedupe
   stamps survive the restart.
7. **The CONFIG.md rows live in the per-target tables.** Since PAN-563
   split the alert keys into `[alerts.ntfy]` and `[alerts.webhook]` tables,
   `on_health` is a row in each, because `config_md_tables` takes a table's
   section from the nearest bracketed heading. In those Notes cells, a key
   from `[alerts]` needs the explicit `[alerts].dedupe_secs` form; payload
   names stay unquoted.
8. **`serialized_key_consumers` needs a reader outside the config crate.**
   A new key fails that floor until production code reads it;
   `AlertDispatcher::health_enabled` is the reader here.
9. **The merge guards must name a new field.** `merge_with_carries_every_field`
   and `populated_base_merge_follows_each_fields_rule` pass with a new field
   they never set, so their `AlertsConfig` fixtures now set `on_health`.
10. **A full summary list can refuse a held health alert.** `HeldAlerts`
     lists 20 entries and replaces one only with a strictly rarer alert.
     Called-me and logged-contact alerts are rank 0 too, so 20 of them leave
     no room. `hold(.., must_list = true)` then neither lists nor counts the
     health alert. `on_health` reports it unsent, and the watch offers it
     again on the next tick. That retry covers a webhook-only setup. With
     ntfy also on, ntfy's send counts the event as sent and the webhook
     misses it, like a paused target (plan D13). A decode, called-me or
     logged alert in the same spot is still counted and not listed, as before.
11. **A late lost alert carries two times.** A lost alert refused while due
     and sent after its fault cleared (`WatchState::Due` with
     `healthy_since`) reports `down_secs` only until health returned.
     The durations match if the condition stays healthy until recovery is
     reported. `began_secs_ago` keeps the `It began ... ago` message
     accurate. Before PAN-605 both values came from `now - since`,
     so a 20 s unconfirmed PTT off sent at 200 s read `down_secs: 200`.
     Capping `down_secs` alone would make the message understate when the
     fault began.
