//! PAN-612: the gateway's bounded HTTP/1.1 accept loop.
//!
//! Replaces `axum::serve`, which builds its connections with no timer (so
//! hyper drops its default header read timeout) and accepts without limit.
//! Every accepted socket needs a permit from a semaphore of
//! [`GatewayLimits::max_connections`]; without one it is dropped at once with
//! no bytes sent. The permit rides inside the socket's IO wrapper
//! ([`PermitIo`]), so it is released exactly when the descriptor closes, also
//! after hyper hands the socket to an upgraded WebSocket. Each connection is
//! served by hyper's http1 builder with a `TokioTimer`, so a peer that has not
//! sent a complete request head within
//! [`GatewayLimits::header_read_timeout`] is closed, zero-byte peers included
//! (the auto builder's HTTP/2 preface sniff runs with no timer and cannot).
//! The whole HTTP phase is bounded by the same deadline: a connection that
//! has not upgraded to a WebSocket within it is dropped, so no peer can hold a
//! slot by repeating cheap requests on a keep-alive connection.
//! The IO wrapper also stamps [`WriteProgress`] whenever the socket accepts
//! bytes, so the WebSocket handler can drop a client whose socket has
//! accepted nothing for the send deadline.
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::{Extension, Router};
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, OwnedSemaphorePermit, Semaphore};
use tokio::time::{sleep, Instant};
use tracing::{debug, warn};

use super::auth::GatewayLimits;

/// How often the loop checks the coordinator's shutdown flag (unchanged from
/// the `axum::serve` graceful-shutdown poll it replaces).
const SHUTDOWN_POLL: Duration = Duration::from_millis(200);
/// Pause after an accept error that is not connection-level (e.g. EMFILE),
/// matching axum's own listener policy.
const ACCEPT_ERROR_BACKOFF: Duration = Duration::from_secs(1);
/// At most one refusal summary line per this interval.
const REFUSAL_LOG_INTERVAL: Duration = Duration::from_secs(60);

/// Serve `router` on `listener` until `shutdown` is set, holding at most
/// `limits.max_connections` sockets at once.
///
/// Returns `Ok(())` only once the shutdown flag is set and every connection
/// still in its HTTP phase has finished, as `axum::serve`'s graceful shutdown
/// did; each of those is bounded by the header deadline (the coordinator's
/// shutdown join may abort this task sooner, as it could `axum::serve`).
/// Accept errors are never returned: connection-level ones retry at once and
/// anything else (a descriptor shortage included) is logged and retried after
/// 1 s, so a shortage cannot become a supervisor restart that rebinds the
/// port.
pub(crate) async fn serve_gateway(
    listener: TcpListener,
    router: Router,
    limits: GatewayLimits,
    shutdown: Arc<AtomicBool>,
) -> anyhow::Result<()> {
    let permits = Arc::new(Semaphore::new(limits.max_connections));
    let mut refusals = RefusalLog::default();
    // Every pre-upgrade connection task holds a `stop_rx` clone: a send asks
    // it to finish gracefully, and the sender reports closed once all of them
    // have ended. Upgraded WebSockets hold none and live on in their own
    // tasks, exactly as under `axum::serve`.
    let (stop_tx, stop_rx) = watch::channel(());
    let shutdown_wait = wait_for_shutdown(shutdown);
    tokio::pin!(shutdown_wait);

    loop {
        let accepted = tokio::select! {
            () = &mut shutdown_wait => break,
            accepted = listener.accept() => accepted,
        };
        let stream = match accepted {
            Ok((stream, _peer)) => stream,
            Err(e) if is_connection_error(&e) => continue,
            Err(e) => {
                warn!("remote_gateway accept error: {e}; retrying in 1 s");
                tokio::select! {
                    () = &mut shutdown_wait => break,
                    () = sleep(ACCEPT_ERROR_BACKOFF) => continue,
                }
            }
        };
        let Ok(permit) = permits.clone().try_acquire_owned() else {
            // Over the cap: drop before reading anything, so the peer gets
            // no bytes and no header window.
            drop(stream);
            if let Some(count) = refusals.note(Instant::now()) {
                warn!(
                    "remote_gateway refused {count} connection(s) at its {}-connection cap",
                    limits.max_connections
                );
            }
            continue;
        };
        let progress = WriteProgress::new();
        spawn_connection(
            PermitIo {
                inner: stream,
                _permit: permit,
                progress: progress.clone(),
            },
            router.clone().layer(Extension(progress)),
            limits.header_read_timeout,
            stop_rx.clone(),
        );
    }

    drop(listener);
    // Ask the pre-upgrade connections to finish, then wait for them, as
    // `with_graceful_shutdown` did. Each ends by its upgrade deadline.
    drop(stop_rx);
    let _ = stop_tx.send(());
    stop_tx.closed().await;
    Ok(())
}

fn spawn_connection(
    io: PermitIo,
    router: Router,
    header_read_timeout: Duration,
    mut stop_rx: watch::Receiver<()>,
) {
    tokio::spawn(async move {
        let mut builder = hyper::server::conn::http1::Builder::new();
        builder
            .timer(TokioTimer::new())
            .header_read_timeout(header_read_timeout);
        let conn = builder
            .serve_connection(TokioIo::new(io), TowerToHyperService::new(router))
            .with_upgrades();
        tokio::pin!(conn);
        // The connection future completes at a WebSocket upgrade, which hands
        // the socket to its own task. Until then the HTTP phase is bounded:
        // the per-request header timer alone would let a peer hold its slot
        // by sending a cheap request (a 403 or 404) before each deadline.
        let upgrade_deadline = sleep(header_read_timeout);
        tokio::pin!(upgrade_deadline);
        let mut stopping = false;
        loop {
            tokio::select! {
                result = conn.as_mut() => {
                    if let Err(e) = result {
                        debug!(target: "gateway", "connection ended with error: {e}");
                    }
                    break;
                }
                () = &mut upgrade_deadline => {
                    debug!(target: "gateway", "connection closed: no WebSocket upgrade in time");
                    break;
                }
                _ = stop_rx.changed(), if !stopping => {
                    stopping = true;
                    conn.as_mut().graceful_shutdown();
                }
            }
        }
    });
}

async fn wait_for_shutdown(shutdown: Arc<AtomicBool>) {
    while !shutdown.load(Ordering::Acquire) {
        sleep(SHUTDOWN_POLL).await;
    }
}

/// axum's accept-error policy: these kinds concern one connection that the
/// peer already abandoned, so the loop retries at once. Anything else (EMFILE
/// and the like) is logged and retried after [`ACCEPT_ERROR_BACKOFF`].
pub(crate) fn is_connection_error(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
    )
}

/// Rate limit for refusal logging: the first refusal, then at most one line
/// per [`REFUSAL_LOG_INTERVAL`] carrying the count since the last line.
#[derive(Default)]
struct RefusalLog {
    unlogged: u64,
    last_logged: Option<Instant>,
}

impl RefusalLog {
    /// Count one refusal; returns the count to log when a line is due.
    fn note(&mut self, now: Instant) -> Option<u64> {
        self.unlogged += 1;
        if self
            .last_logged
            .is_some_and(|at| now.duration_since(at) < REFUSAL_LOG_INTERVAL)
        {
            return None;
        }
        self.last_logged = Some(now);
        Some(std::mem::take(&mut self.unlogged))
    }
}

/// When a connection's socket last accepted bytes from the gateway
/// (PAN-612). [`PermitIo`] stamps it on every write that moves at least one
/// byte; the WebSocket handler reads it, through a request extension, to
/// drop a client whose socket has accepted nothing for the send deadline.
#[derive(Clone)]
pub(crate) struct WriteProgress {
    origin: Instant,
    /// Nanoseconds from `origin` to the last write that moved bytes.
    last_nanos: Arc<AtomicU64>,
}

impl WriteProgress {
    /// Starts as if the socket accepted bytes now (at accept).
    fn new() -> Self {
        Self {
            origin: Instant::now(),
            last_nanos: Arc::new(AtomicU64::new(0)),
        }
    }

    fn note(&self) {
        let nanos = u64::try_from(self.origin.elapsed().as_nanos()).unwrap_or(u64::MAX);
        self.last_nanos.fetch_max(nanos, Ordering::Relaxed);
    }

    /// The last time the socket accepted bytes.
    pub(crate) fn last(&self) -> Instant {
        self.origin + Duration::from_nanos(self.last_nanos.load(Ordering::Relaxed))
    }
}

/// A TCP stream that holds its connection-cap permit for as long as the
/// stream itself lives. hyper's upgradeable connection future completes at a
/// WebSocket upgrade and hands the IO to the upgraded socket, so a permit held
/// by the connection task would be released while the socket stays open.
struct PermitIo {
    inner: TcpStream,
    _permit: OwnedSemaphorePermit,
    progress: WriteProgress,
}

impl PermitIo {
    fn noted(&self, polled: Poll<io::Result<usize>>) -> Poll<io::Result<usize>> {
        if let Poll::Ready(Ok(n)) = &polled {
            if *n > 0 {
                self.progress.note();
            }
        }
        polled
    }
}

impl AsyncRead for PermitIo {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for PermitIo {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let polled = Pin::new(&mut this.inner).poll_write(cx, buf);
        this.noted(polled)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let polled = Pin::new(&mut this.inner).poll_write_vectored(cx, bufs);
        this.noted(polled)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}
