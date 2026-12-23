# What will bite you about the decode history?

PAN-567 appends every native decode and every transmitted frame to a monthly
WSJT-X style `YYYY-MM-ALL.TXT` under `<data-dir>/history`
(`pancetta/src/coordinator/decode_history.rs`, config `[decode_history]`,
[I47](../../docs/invariants.md#i47)). These are the traps.

1. **Hook the producer side, not the TUI channel.** `ft8_to_tui_tx` also
   carries decodes the WSJT-X UDP listener received from another program
   (`DecodeOrigin::WsjtxUdp`). Recording at the channel's consumer would
   write them as pancetta's own. Rx lines come only from
   `relay_native_decode` in the native decode loop, and
   `producer_guard_tests.rs` plus the ingest source guard keep it that way.
2. **`record` must never wait.** It runs on the decode thread and in the TX
   worker's Step 7. It only calls `try_send` on a bounded `sync_channel`;
   a full queue or a dead writer counts the line as lost and opens a warning
   episode. Do not copy `tx_log::append`, which waits up to 250 ms for an
   acknowledgement.
3. **A writer thread's log lines miss a test's `set_default` capture.**
   `tracing::subscriber::set_default` is thread-local, so a plain
   `std::thread::spawn` logs to the global subscriber and the test sees zero
   WARN lines. The writer captures `tracing::dispatcher::get_default` at spawn
   and runs its loop under `with_default`; in production that is the global
   subscriber anyway.
4. **`/dev/full` fails the rollback too.** After ENOSPC, `set_len` on
   `/dev/full` fails with EINVAL. Logging that, as
   `tx_log::append_whole_lines` does, gives two warnings for one full disk.
   The decode history folds a failed rollback into the open episode silently.
   The same experiment showed a symlink reports `is_file() == false`, which is
   why retention, using `DirEntry::file_type()`, never deletes a symlink.
5. **Retention can delete files it does not own.** It deletes any regular
   file named exactly `YYYY-MM-ALL.TXT`. Pointing `directory` at WSJT-X's own
   folder would let it delete WSJT-X's monthly files. CONFIG.md warns about
   this.
6. **The CONFIG.md Notes-cell identifier rule.** The `config_md_tables` guard
   resolves every backticked snake_case word in a Notes cell of the
   `[decode_history]` table against that section. Mention the unrelated
   frequency-allocator decode history setting only in prose outside the
   table, as CONFIG.md does.
