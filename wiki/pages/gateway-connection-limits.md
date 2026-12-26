---
id: gateway-connection-limits
title: What will bite you about the gateway's connection limits?
kind: gotcha
status: current
maintainer: agent
sources:
  - pancetta/src/coordinator/remote_gateway/serve.rs
  - pancetta/src/coordinator/remote_gateway/auth.rs
  - pancetta/src/coordinator/remote_gateway/mod.rs
  - pancetta/src/coordinator/remote_gateway/tests/connection_limits_tests.rs
verified:
  commit: 9bb7f23
  date: 2026-12-26
links:
  - additive-only-gateway
  - remote-operation
---
Since PAN-612 the local gateway serves its router through its own accept loop
(`serve::serve_gateway`), not `axum::serve`. It holds at most 16 sockets, closes
a socket that has not sent a complete request head within 5 s, and drops an
authenticated client whose socket has accepted no bytes for 30 s. Seven traps
sit in that small loop.

## Symptom

The cap stops counting WebSockets, a silent TCP peer is held forever again, or
a connection test passes on Linux and fails on the macOS or Windows lane.

## Gotcha: the permit must ride in the IO wrapper

hyper's upgradeable connection future completes at a WebSocket upgrade and
hands the socket to axum's upgrade task. A semaphore permit held by the
connection task is released at that moment while the WebSocket stays open, so
the cap stops counting authenticated clients. The permit lives in `PermitIo`,
the wrapper around the `TcpStream`, and drops exactly when the descriptor does.

## Gotcha: the auto builder cannot close a zero-byte peer

`hyper_util::server::conn::auto::Builder` reads up to 24 bytes to look for an
HTTP/2 preface before hyper's header timer starts, and no timer runs during
that read. With `header_read_timeout` set it still holds a peer that sends
nothing. The gateway uses `hyper::server::conn::http1::Builder` with a
`TokioTimer`; its WebSocket upgrade is HTTP/1.1 only, so no client loses
anything. A builder with no timer, which is what `axum::serve` builds, silently
drops hyper's default 30 s header timeout.

## Gotcha: the header timer is per request

`header_read_timeout` restarts for each request on a keep-alive connection, so
a peer sending a cheap request (a 404) every few seconds is never closed by it.
`spawn_connection` also bounds the whole HTTP phase with the same deadline: the
connection future completes at the WebSocket upgrade, so only a connection
that has not upgraded in time is dropped. `keep_alive(false)` is not the fix:
it breaks the upgrade.

## Gotcha: the send deadline needs full kernel buffers

The 30 s deadline counts from the last byte the socket accepted, not from the
start of a send, and not from a quiet peer's last read. `PermitIo` stamps
`WriteProgress` on every write that moves bytes, and `send_bounded` reads it
through a request extension. Progress stops only after the peer's receive
buffer and the gateway's send buffer are full, about 11 MiB on Linux loopback.
On the real feed (a few KB per second) a stalled LAN peer is dropped only
after those buffers fill. A per-send `tokio::time::timeout` would give an
already stalled client a fresh 30 s at its next event. `send_bounded` polls
the send before the deadline, so an idle healthy client still takes its next
event. Pongs that tungstenite queues while reading count as progress too.
There is no ping/pong keepalive by design.

## Gotcha: shutdown must wait for the HTTP phase

`axum::serve`'s graceful shutdown waited for its connection tasks. Every
pre-upgrade task holds a `watch::Receiver`; `serve_gateway` sends on the
channel, then awaits `Sender::closed()`, which completes when the last of those
tasks has ended. A half-sent request survives hyper's graceful shutdown until
its header deadline, so returning straight after the signal leaves it open.

## Gotcha: the tests must be portable

The macOS suite and the Windows lane run `connection_limits_tests`. Never read
`/proc`. Count EOF or a reset as "closed". Bound every wait. The stalled-reader
test pushes large events until the drop happens, within a bound, because kernel
buffer sizes differ by OS. The tests that need full buffers before any event
use a raw WebSocket with a small receive buffer that floods pings and never
reads, so the gateway's pongs fill the buffers.

## Gotcha: accept errors must not reach the supervisor

`serve_gateway` returns `Ok(())` only on shutdown, and a clean exit of the
gateway task is not an unexpected exit to the supervisor. A `?` on an accept
error would turn EMFILE into a dead listener or a restart that rebinds the
port. Connection-level errors retry at once; anything else is logged and
retried after 1 s, as axum does.

Full digest: `docs/DECISIONS/remote-operation.md`, section "Bounded local-gateway
connections (PAN-612)"; see [[remote-operation]] and [[additive-only-gateway]].
