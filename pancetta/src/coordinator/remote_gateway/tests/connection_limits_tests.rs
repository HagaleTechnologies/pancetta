//! PAN-612: the gateway holds a bounded number of connections. A silent or
//! half-sent request is closed at the header deadline, a connection beyond
//! the cap is dropped with no bytes, and a client that stops reading is
//! dropped at the send deadline, freeing its slot.
//!
//! Portable across the Linux, macOS and Windows lanes: no `/proc` reads, EOF
//! or a reset both count as "closed", and every wait is bounded.
use super::auth::{GatewayLimits, HEADER_READ_TIMEOUT, MAX_CONNECTIONS, SEND_TIMEOUT};
use super::server_tests::{
    connect, empty_snapshot, hello_text, next_message, spawn_gateway_shared, test_state, WsStream,
    TEST_TOKEN,
};
use super::*;
use futures_util::SinkExt;
use std::net::SocketAddr;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message as ClientMessage;

fn limits(max_connections: usize, header_read_timeout: Duration) -> GatewayLimits {
    GatewayLimits {
        max_connections,
        header_read_timeout,
        ..GatewayLimits::production()
    }
}

async fn spawn(limits: GatewayLimits) -> (SocketAddr, broadcast::Sender<ServerEvent>) {
    // A long hello deadline, so it can never be what closes a socket here.
    spawn_gateway_shared(
        Arc::new(RwLock::new(empty_snapshot())),
        &[],
        Duration::from_secs(10),
        limits,
    )
    .await
}

/// Connect, send the hello and read the Welcome.
async fn authenticated_client(addr: SocketAddr) -> WsStream {
    let (mut ws, _) = connect(addr, None).await.expect("websocket upgrade");
    ws.send(ClientMessage::Text(hello_text(Some(TEST_TOKEN)).into()))
        .await
        .unwrap();
    let welcome = next_message(&mut ws).await.unwrap().unwrap();
    assert!(matches!(
        serde_json::from_str::<ServerFrame>(welcome.to_text().unwrap()).unwrap(),
        ServerFrame::Welcome { .. }
    ));
    ws
}

/// Retry [`authenticated_client`] until the gateway has a free slot again.
async fn authenticated_client_when_slot_frees(addr: SocketAddr, within: Duration) -> WsStream {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        if let Ok((mut ws, _)) = connect(addr, None).await {
            if ws
                .send(ClientMessage::Text(hello_text(Some(TEST_TOKEN)).into()))
                .await
                .is_ok()
            {
                if let Some(Ok(message)) = next_message(&mut ws).await {
                    if matches!(
                        serde_json::from_str::<ServerFrame>(message.to_text().unwrap()).unwrap(),
                        ServerFrame::Welcome { .. }
                    ) {
                        return ws;
                    }
                }
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "no slot freed within {within:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Read until the peer closes; the socket must close within `within` and
/// carry zero bytes. A reset counts as closed.
async fn assert_closed_without_bytes(stream: &mut TcpStream, within: Duration, what: &str) {
    let mut buf = [0u8; 1024];
    match tokio::time::timeout(within, stream.read(&mut buf)).await {
        Err(_) => panic!("{what}: still open after {within:?}"),
        Ok(Ok(0)) | Ok(Err(_)) => {}
        Ok(Ok(n)) => panic!(
            "{what}: gateway sent {n} bytes before closing: {:?}",
            String::from_utf8_lossy(&buf[..n])
        ),
    }
}

/// The next text frame on `ws`, parsed.
async fn next_frame(ws: &mut WsStream) -> ServerFrame {
    let message = next_message(ws).await.unwrap().unwrap();
    serde_json::from_str::<ServerFrame>(message.to_text().unwrap()).unwrap()
}

fn tx_status_event(frame: &ServerFrame) -> bool {
    matches!(
        frame,
        ServerFrame::Event {
            event: ServerEvent::TxStatus { active: true }
        }
    )
}

/// Scenario 1: a connection that never sends a request is closed.
#[tokio::test]
async fn silent_and_partial_tcp_peers_are_closed_within_the_header_read_timeout() {
    let (addr, _evt_tx) = spawn(limits(MAX_CONNECTIONS, Duration::from_millis(500))).await;

    let mut silent = TcpStream::connect(addr).await.unwrap();
    let mut partial = TcpStream::connect(addr).await.unwrap();
    // A request head with no terminating blank line.
    partial
        .write_all(b"GET /ws HTTP/1.1\r\nHost: x\r\n")
        .await
        .unwrap();

    assert_closed_without_bytes(&mut silent, Duration::from_secs(3), "silent peer").await;
    assert_closed_without_bytes(&mut partial, Duration::from_secs(3), "partial-head peer").await;
}

/// A peer cannot hold a slot by repeating cheap requests (a 404 each) on a
/// keep-alive connection faster than the header deadline: a connection that
/// has not upgraded within that deadline is closed regardless.
#[tokio::test]
async fn repeated_cheap_requests_cannot_hold_a_connection_past_the_deadline() {
    let (addr, _evt_tx) = spawn(limits(MAX_CONNECTIONS, Duration::from_millis(500))).await;
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let mut responses = 0usize;
    let closed = tokio::time::timeout(Duration::from_secs(3), async {
        let mut buf = [0u8; 4096];
        loop {
            if stream
                .write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n")
                .await
                .is_err()
            {
                return;
            }
            match tokio::time::timeout(Duration::from_millis(200), stream.read(&mut buf)).await {
                Ok(Ok(0)) | Ok(Err(_)) => return,
                Ok(Ok(_)) => responses += 1,
                Err(_) => {}
            }
        }
    })
    .await;
    assert!(
        closed.is_ok(),
        "a peer repeating requests held its connection past the deadline"
    );
    assert!(responses > 0, "the peer never got a response at all");
}

/// Scenario 2: connections beyond the cap are refused, and the clients
/// already connected keep receiving events. Then closing one frees its slot.
#[tokio::test]
async fn connection_beyond_the_cap_is_refused_and_existing_clients_keep_receiving() {
    // Production cap; a header deadline long enough that the silent sockets
    // stay held for the whole test.
    let (addr, evt_tx) = spawn(limits(MAX_CONNECTIONS, Duration::from_secs(60))).await;
    assert_eq!(MAX_CONNECTIONS, 16);

    let mut clients = Vec::new();
    for _ in 0..MAX_CONNECTIONS / 2 {
        clients.push(authenticated_client(addr).await);
    }
    let mut silent = Vec::new();
    for _ in 0..MAX_CONNECTIONS / 2 {
        silent.push(TcpStream::connect(addr).await.unwrap());
    }

    let mut over_cap = TcpStream::connect(addr).await.unwrap();
    assert_closed_without_bytes(&mut over_cap, Duration::from_secs(5), "17th connection").await;

    evt_tx.send(ServerEvent::TxStatus { active: true }).unwrap();
    for ws in &mut clients {
        assert!(
            tx_status_event(&next_frame(ws).await),
            "an existing client missed the event"
        );
    }
    // The refusal closed only the 17th: the silent sockets are still held.
    for stream in &mut silent {
        let mut buf = [0u8; 16];
        assert!(
            tokio::time::timeout(Duration::from_millis(50), stream.read(&mut buf))
                .await
                .is_err(),
            "a held silent socket was closed or sent bytes"
        );
    }

    // Closing one connection frees its slot for a new client.
    let mut closed = clients.pop().unwrap();
    closed.close(None).await.unwrap();
    drop(closed);
    let mut newcomer = authenticated_client_when_slot_frees(addr, Duration::from_secs(10)).await;
    evt_tx.send(ServerEvent::TxStatus { active: true }).unwrap();
    assert!(tx_status_event(&next_frame(&mut newcomer).await));
}

/// Scenario 3: an authenticated client that stops reading is dropped once a
/// write to it stays blocked past the send deadline, which frees its slot.
#[tokio::test]
async fn stalled_reader_is_dropped_and_its_slot_freed() {
    let gateway_limits = GatewayLimits {
        max_connections: 2,
        header_read_timeout: Duration::from_secs(60),
        send_timeout: Duration::from_millis(500),
    };
    let (addr, evt_tx) = spawn(gateway_limits).await;

    let mut healthy = authenticated_client(addr).await;
    // Kept alive but never polled again: its receive buffer fills up.
    let mut stalled = authenticated_client(addr).await;
    assert_eq!(evt_tx.receiver_count(), 2);

    let mut third = TcpStream::connect(addr).await.unwrap();
    assert_closed_without_bytes(&mut third, Duration::from_secs(5), "connection at the cap").await;

    // ~1 MiB spectrum events until the stalled client's writes block. Kernel
    // buffer sizes differ by OS, so push until the drop, within bounds.
    let big = ServerEvent::Spectrum {
        spectrum: pancetta_protocol::Spectrum {
            bin_start_hz: 14_074_000.0,
            bin_width_hz: 1.0,
            mags_db: vec![-100.0; 131_072],
            seq: 0,
            timestamp: UtcTimestamp::now(),
        },
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let mut pushes = 0;
    while evt_tx.receiver_count() > 1 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "stalled client was not dropped within 30 s ({pushes} large events pushed)"
        );
        if pushes < 64 {
            evt_tx.send(big.clone()).unwrap();
            pushes += 1;
            assert!(
                matches!(
                    next_frame(&mut healthy).await,
                    ServerFrame::Event {
                        event: ServerEvent::Spectrum { .. }
                    }
                ),
                "the healthy client must keep receiving while the other stalls"
            );
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // The stalled client sees its connection end (after whatever the kernel
    // had already buffered), with no Close handshake required.
    let closed_by = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        assert!(
            tokio::time::Instant::now() < closed_by,
            "stalled client's socket never closed"
        );
        match next_message(&mut stalled).await {
            None | Some(Err(_)) | Some(Ok(ClientMessage::Close(_))) => break,
            Some(Ok(_)) => {}
        }
    }

    evt_tx.send(ServerEvent::TxStatus { active: true }).unwrap();
    assert!(
        tx_status_event(&next_frame(&mut healthy).await),
        "the healthy client must still receive events after the drop"
    );

    let _newcomer = authenticated_client_when_slot_frees(addr, Duration::from_secs(10)).await;
}

/// The numbers `docs/CONFIG.md` states are the numbers production uses.
#[test]
fn production_limits_match_the_documented_values() {
    assert_eq!(MAX_CONNECTIONS, 16);
    assert_eq!(HEADER_READ_TIMEOUT, Duration::from_secs(5));
    assert_eq!(SEND_TIMEOUT, Duration::from_secs(30));
    let production = GatewayLimits::production();
    assert_eq!(production.max_connections, MAX_CONNECTIONS);
    assert_eq!(production.header_read_timeout, HEADER_READ_TIMEOUT);
    assert_eq!(production.send_timeout, SEND_TIMEOUT);
}

/// Supervisor contract: the serving loop returns `Ok(())` once the
/// coordinator's shutdown flag is set.
#[tokio::test]
async fn serve_gateway_returns_after_the_shutdown_flag_is_set() {
    let (state, _evt_tx) = test_state(
        Arc::new(RwLock::new(empty_snapshot())),
        &[],
        Duration::from_secs(5),
        GatewayLimits::production(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let shutdown = Arc::new(AtomicBool::new(false));
    let server = tokio::spawn(serve::serve_gateway(
        listener,
        build_router(state),
        GatewayLimits::production(),
        shutdown.clone(),
    ));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!server.is_finished(), "returned before shutdown was set");

    shutdown.store(true, Ordering::Release);
    let result = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("serve_gateway did not return within 5 s of shutdown")
        .expect("serve_gateway task panicked");
    assert!(result.is_ok());
}

/// axum's accept policy, which the loop copies: only connection-level errors
/// retry at once; anything else (a descriptor shortage included) is logged
/// and retried after a pause, never returned to the supervisor.
#[test]
fn accept_error_classification_matches_axum() {
    use std::io::{Error, ErrorKind};
    for kind in [
        ErrorKind::ConnectionRefused,
        ErrorKind::ConnectionAborted,
        ErrorKind::ConnectionReset,
    ] {
        assert!(serve::is_connection_error(&Error::from(kind)), "{kind:?}");
    }
    for kind in [
        ErrorKind::Other,
        ErrorKind::OutOfMemory,
        ErrorKind::PermissionDenied,
        ErrorKind::Interrupted,
        ErrorKind::WouldBlock,
    ] {
        assert!(!serve::is_connection_error(&Error::from(kind)), "{kind:?}");
    }
    // EMFILE ("Too many open files") on Unix.
    #[cfg(unix)]
    assert!(!serve::is_connection_error(&Error::from_raw_os_error(24)));
}
