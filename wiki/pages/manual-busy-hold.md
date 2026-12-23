# What will bite you about the manual busy hold?

PAN-572 added `[autonomous] hold_when_busy`: a manual call that has had no
answer skips its repeat calls while the DX is working someone else. Three
things are easy to get wrong when you touch it.

## Third-party decodes never reach a QSO

`find_qsos_for_message` routes only frames addressed to us or to an active
QSO's partner. A line like `K1AAA ZL1ABC -12` is dropped there, so the busy
hold reads decodes in `process_message_with_parity` *before* that call
(`observe_dx_activity`). Move the hook after the router and the hold never
sees any evidence. The hook is gated on the flag so the default path is
unchanged.

## The shared busy rule counts RR73 as busy

`third_party_exchange_callsigns` (and `is_exchange_payload` under it) treats
RR73, RRR, 73 and RR as a committed exchange, so both parties read busy. That
is right for the autonomous `DxBusy` skip and the TUI's caller-busy badge, but
the hold needs a direction: a closing frame *from* the DX frees it. The hold
keeps the shared participant rule and adds
`pancetta_core::ft8_tokens::is_closing_payload`; it frees only the sender of a
closing frame. Do not change `is_exchange_payload` to get this.

## The CONFIG.md Notes-cell identifier rule

The `config_md_tables` guard resolves every backticked snake_case word in a
Notes cell of the `[autonomous]` table against that section. Backticking a name
from another section or struct (for example the busy window or the manual
call watchdog setting) in the `hold_when_busy` row fails the guard. Write those
names in plain words.
