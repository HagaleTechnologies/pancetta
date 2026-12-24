# What will bite you about the cqdx spot feed into DX Hunter?

PAN-562 connected the cqdx.io spot poller to the TUI, so cqdx live spots
appear in DX Hunter as `NET` rows with their band. Since PAN-590 those rows
(and DX cluster rows for unheard stations) show only with network spots on:
`[ui.dx_hunter] show_network_spots` or `n` in DX Hunter, filtered in
`App::displayed_dx_stations`. Five things are easy to get wrong when you
touch it.

## The sender lives on the coordinator

The TUI message sender is kept on the coordinator as `tui_msg_tx`. Only
`open_tui_message_channel` sets it, and only `start_tui_pipeline` calls that,
so it is `None` in a headless run. `start_cqdx_component` reads it when it
spawns the spot poller, so it must run after `start_pipeline`. If the order
ever breaks, it logs a warning ("cqdx.io spots will not reach DX Hunter …")
instead of silently dropping the feed again.

## Unknown calls score 0.5, not 0

`CachedStationLookup::rarity` returns 0.5 for a call it has never seen. A
test that waits for "rarity is non-zero" exits before any poll. Wait for the
exact value, `pancetta_cqdx::rank_to_rarity(Some(rank))`, instead.

## Do not block a current-thread test

`#[tokio::test]` runs on one thread. A blocking `recv_timeout` on the
crossbeam receiver stops the spawned poller from ever running. Poll with
`try_recv` and `tokio::time::sleep` between tries.

## One row per call

A station pancetta already hears keeps its own row when a cqdx spot for it
arrives, even on another band. The row becomes `RX+N` but keeps its local
band, SNR and audio offset, and Space still calls at the heard offset on the
current dial. Only a network-only row takes the PAN-287 spot call.

## `mode: None` admits non-FT8 rows

The poller fetches spots with `mode: None`, because the same fetch feeds the
rarity, notable and network-SNR maps. CW and SSB groups therefore become
rows too. Space refuses them by frequency ("not on the 20M FT8 sub-band").
