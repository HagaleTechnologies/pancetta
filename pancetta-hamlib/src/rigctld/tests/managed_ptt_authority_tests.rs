//! PAN-540: under a managed PTT route, every connection asks the
//! coordinator's authority once, after its socket opens, whether the managed
//! rigctld is still running. A redial to the running daemon keys again; a
//! connection the authority refused can only unkey; a key-down is never
//! redialled or replayed.

use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::Mutex as StdMutex;

const REFUSED: &str =
    "PTT: the managed rigctld is not running. Restart pancetta to enable key-down.";

/// Scripted fake rigctld. `script(conn_index, nth_command_on_conn, command)`
/// returns the reply bytes, or `None` to stay silent (a CAT timeout). Every
/// command it reads is logged as `(conn_index, command)`.
struct Fake {
    addr: std::net::SocketAddr,
    log: Arc<StdMutex<Vec<(usize, String)>>>,
}

async fn fake(
    script: impl Fn(usize, usize, &str) -> Option<String> + Send + Sync + 'static,
) -> Fake {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    fake_on(listener, script)
}

fn fake_on(
    listener: tokio::net::TcpListener,
    script: impl Fn(usize, usize, &str) -> Option<String> + Send + Sync + 'static,
) -> Fake {
    let addr = listener.local_addr().unwrap();
    let log = Arc::new(StdMutex::new(Vec::new()));
    let script = Arc::new(script);
    let server_log = log.clone();
    tokio::spawn(async move {
        let mut index = 0usize;
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let conn = index;
            index += 1;
            let (log, script) = (server_log.clone(), script.clone());
            tokio::spawn(async move {
                let (reader, mut writer) = tokio::io::split(stream);
                let mut reader = BufReader::new(reader);
                let mut nth = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let command = line.trim().to_string();
                    log.lock().unwrap().push((conn, command.clone()));
                    if let Some(reply) = script(conn, nth, &command) {
                        let _ = writer.write_all(reply.as_bytes()).await;
                    }
                    nth += 1;
                }
            });
        }
    });
    Fake { addr, log }
}

fn normal(command: &str) -> String {
    match command {
        "f" => "14074000\n".into(),
        "\\get_level STRENGTH" | "l STRENGTH" => "-20\n".into(),
        "\\get_level SWR" => "1.2\n".into(),
        "T 1" | "T 0" => "RPRT 0\n".into(),
        _ => "RPRT -11\n".into(),
    }
}

fn config(port: u16) -> RigctldConfig {
    RigctldConfig {
        host: "127.0.0.1".into(),
        port,
        command_timeout_ms: 300,
        ..Default::default()
    }
}

/// An authority that answers `running` and counts how often it was asked.
fn counting_authority(running: bool) -> (ManagedPttAuthority, Arc<AtomicUsize>) {
    let asked = Arc::new(AtomicUsize::new(0));
    let counter = asked.clone();
    let authority: ManagedPttAuthority = Arc::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
        running
    });
    (authority, asked)
}

fn managed_client(fake: &Fake) -> RigctldClient {
    let running = Arc::new(AtomicBool::new(true));
    RigctldClient::new(config(fake.addr.port()))
        .with_managed_ptt_authority(Arc::new(move || running.load(Ordering::Acquire)))
}

fn commands(fake: &Fake) -> Vec<(usize, String)> {
    fake.log.lock().unwrap().clone()
}

/// Key and unkey, then return the connection index that carried `T 1`.
async fn key_cycle(client: &RigctldClient, fake: &Fake) -> usize {
    client
        .set_ptt(Vfo::Current, PttState::On)
        .await
        .expect("a connection to the running managed rigctld must key");
    client.set_ptt(Vfo::Current, PttState::Off).await.unwrap();
    let log = commands(fake);
    let keyed: Vec<usize> = log
        .iter()
        .filter(|(_, command)| command == "T 1")
        .map(|(conn, _)| *conn)
        .collect();
    assert_eq!(
        keyed.len(),
        1,
        "exactly one T 1 reaches the daemon: {log:?}"
    );
    keyed[0]
}

#[tokio::test(flavor = "current_thread")]
async fn redial_after_failed_verification_keys() {
    let fake = fake(|conn, _nth, command| {
        if conn == 0 && command == "f" {
            Some("RPRT -5\n".into())
        } else {
            Some(normal(command))
        }
    })
    .await;
    let client = managed_client(&fake);
    assert!(
        client.connect().await.is_err(),
        "the first verification fails"
    );
    client.connect().await.expect("the poll loop's redial");
    assert_eq!(key_cycle(&client, &fake).await, 1);
}

#[tokio::test(flavor = "current_thread")]
async fn redial_after_command_timeout_keys() {
    // The second command on connection 0 is never answered.
    let fake = fake(|conn, nth, command| {
        if conn == 0 && nth >= 1 {
            None
        } else {
            Some(normal(command))
        }
    })
    .await;
    let client = managed_client(&fake);
    client.connect().await.unwrap();
    assert!(
        client.get_s_meter().await.is_ok(),
        "the CAT retry redials after the timeout"
    );
    assert_eq!(key_cycle(&client, &fake).await, 1);
}

#[tokio::test(flavor = "current_thread")]
async fn redial_after_gain_rprt_keys() {
    let fake = fake(|_conn, _nth, command| Some(normal(command))).await;
    let client = managed_client(&fake);
    client.connect().await.unwrap();
    assert!(
        client.get_receive_gain().await.is_err(),
        "a complete RPRT -11 to a gain read drops the socket"
    );
    client.connect().await.expect("redial");
    assert_eq!(key_cycle(&client, &fake).await, 1);
}

#[tokio::test(flavor = "current_thread")]
async fn redial_after_data_mode_ack_failure_keys() {
    let fake = fake(|conn, _nth, command| {
        Some(match command {
            "f" => "14074000\n".into(),
            "T 0" | "T 1" => "RPRT 0\n".into(),
            "\\get_vfo" => "VFOA\n".into(),
            "s" => "0\nVFOA\n".into(),
            "\\set_mode PKTUSB 3000" => "RPRT 0\n".into(),
            c if c.starts_with("F ") && conn == 0 => "RPRT -5\n".into(),
            c if c.starts_with("F ") => "RPRT 0\n".into(),
            _ => "RPRT -11\n".into(),
        })
    })
    .await;
    let readiness = DataModeReadiness::new(true);
    let client = RigctldClient::new(config(fake.addr.port()))
        .with_data_mode(
            DataModePolicy::new("PKTUSB", Some(3000)).unwrap(),
            readiness.clone(),
        )
        .with_managed_ptt_authority(Arc::new(|| true));
    client
        .connect()
        .await
        .expect("connect and mode preparation");
    assert!(client
        .set_frequency(Vfo::Current, 14_074_000)
        .await
        .is_err());
    assert_eq!(
        client.get_status().await.unwrap().connection_state,
        ConnectionState::Disconnected,
        "the failed F acknowledgement drops the connection"
    );
    client.connect().await.expect("the poll loop's redial");
    assert_eq!(key_cycle(&client, &fake).await, 1);
}

#[tokio::test(flavor = "current_thread")]
async fn refused_connection_sends_no_key_down_and_still_unkeys() {
    let fake = fake(|_conn, _nth, command| Some(normal(command))).await;
    let (authority, _asked) = counting_authority(false);
    let client = RigctldClient::new(config(fake.addr.port())).with_managed_ptt_authority(authority);
    client.connect().await.expect("CAT still connects");
    for state in [PttState::On, PttState::OnMic, PttState::OnData] {
        let err = client
            .set_ptt(Vfo::Current, state)
            .await
            .expect_err("a refused connection must not key");
        assert_eq!(err.to_string(), REFUSED, "{state:?}");
    }
    let err = client
        .send_raw_command("T 1")
        .await
        .expect_err("a raw key-down must not bypass the refusal");
    assert_eq!(err.to_string(), REFUSED);
    client
        .set_ptt(Vfo::Current, PttState::Off)
        .await
        .expect("an unkey always goes out");
    assert_eq!(
        commands(&fake),
        vec![(0, "f".to_string()), (0, "T 0".to_string())],
        "nothing but the verification and the unkey was written"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn authority_is_asked_once_per_opened_socket() {
    // A failed TCP connect never asks.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    let (authority, asked) = counting_authority(true);
    let client = RigctldClient::new(config(port)).with_managed_ptt_authority(authority);
    assert!(client.connect().await.is_err(), "nothing listens on {port}");
    assert_eq!(asked.load(Ordering::SeqCst), 0, "no socket opened, no ask");

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .unwrap();
    let fake = fake_on(listener, |_conn, _nth, command| Some(normal(command)));
    client.connect().await.unwrap();
    assert_eq!(asked.load(Ordering::SeqCst), 1, "one socket, one ask");
    assert_eq!(key_cycle(&client, &fake).await, 0);
    assert_eq!(
        asked.load(Ordering::SeqCst),
        1,
        "a key-down on an approved connection does not ask again"
    );
    client.connect().await.unwrap();
    assert_eq!(asked.load(Ordering::SeqCst), 2, "every redial asks again");
}

#[tokio::test(flavor = "current_thread")]
async fn authority_answer_does_not_carry_to_the_next_connection() {
    let fake = fake(|_conn, _nth, command| Some(normal(command))).await;
    let answers = [true, false, true];
    let asked = Arc::new(AtomicUsize::new(0));
    let counter = asked.clone();
    let client = RigctldClient::new(config(fake.addr.port())).with_managed_ptt_authority(Arc::new(
        move || answers[counter.fetch_add(1, Ordering::SeqCst)],
    ));

    client.connect().await.unwrap();
    client.set_ptt(Vfo::Current, PttState::On).await.unwrap();
    client.set_ptt(Vfo::Current, PttState::Off).await.unwrap();

    client.connect().await.unwrap();
    let err = client
        .set_ptt(Vfo::Current, PttState::On)
        .await
        .expect_err("the second connection was refused");
    assert_eq!(err.to_string(), REFUSED);
    client.set_ptt(Vfo::Current, PttState::Off).await.unwrap();

    client.connect().await.unwrap();
    client.set_ptt(Vfo::Current, PttState::On).await.unwrap();
    client.set_ptt(Vfo::Current, PttState::Off).await.unwrap();

    assert_eq!(asked.load(Ordering::SeqCst), 3);
    let ptt: Vec<(usize, String)> = commands(&fake)
        .into_iter()
        .filter(|(_, command)| command.starts_with("T "))
        .collect();
    assert_eq!(
        ptt,
        vec![
            (0, "T 1".to_string()),
            (0, "T 0".to_string()),
            (1, "T 0".to_string()),
            (2, "T 1".to_string()),
            (2, "T 0".to_string()),
        ],
        "key, refuse, key"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn unanswered_key_down_is_not_replayed() {
    let fake = fake(|_conn, _nth, command| match command {
        "T 1" => None,
        other => Some(normal(other)),
    })
    .await;
    let client = managed_client(&fake);
    client.connect().await.unwrap();
    let generation = client.connection_generation();
    assert!(
        client.set_ptt(Vfo::Current, PttState::On).await.is_err(),
        "an unanswered key-down fails"
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    let log = commands(&fake);
    assert_eq!(
        log.iter().filter(|(_, command)| command == "T 1").count(),
        1,
        "the daemon sees exactly one T 1: {log:?}"
    );
    assert!(
        log.iter().all(|(conn, _)| *conn == 0),
        "no redial after the key-down: {log:?}"
    );
    assert_eq!(client.connection_generation(), generation);
}
