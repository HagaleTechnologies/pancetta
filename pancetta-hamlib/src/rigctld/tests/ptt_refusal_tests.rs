//! PAN-476: `RigctldClient::with_ptt_refusal` refuses every key-down before
//! anything is written, and never blocks an unkey.

use super::*;

const REASON: &str = "PTT: rig.ptt.method = \"cm108\" keys through a rigctld that pancetta \
                      starts with -P CM108 -p /dev/hidraw0, but that rigctld is not running.";

/// Wire `client` to a local socket, as `split_read_tests::connected_client`
/// does, for a client the test built (so a builder flag can be set).
async fn connected(client: RigctldClient) -> (Arc<RigctldClient>, TcpStream) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client_stream = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (server_stream, _) = listener.accept().await.unwrap();
    let client = Arc::new(client);
    let (reader, writer) = tokio::io::split(client_stream);
    *client.conn.lock().await = Some(RigctldConnection {
        reader: BufReader::new(reader),
        writer,
        managed_ptt: false,
    });
    client.state.write().await.connected = true;
    (client, server_stream)
}

fn client_with(refusal: Option<&str>) -> RigctldClient {
    RigctldClient::new(RigctldConfig {
        command_timeout_ms: 1_000,
        ..Default::default()
    })
    .with_ptt_refusal(refusal.map(str::to_string))
}

#[tokio::test(flavor = "current_thread")]
async fn refused_key_down_sends_nothing() {
    let (client, server) = connected(client_with(Some(REASON))).await;
    for state in [PttState::On, PttState::OnMic, PttState::OnData] {
        let err = client
            .set_ptt(Vfo::Current, state)
            .await
            .expect_err("a refused key-down must fail");
        assert_eq!(err.to_string(), REASON, "{state:?}");
    }
    for raw in ["T 1", "T 1 0", "\\set_ptt VFOA 1"] {
        let err = client
            .send_raw_command(raw)
            .await
            .expect_err("a raw key-down must not bypass the refusal");
        assert_eq!(err.to_string(), REASON, "{raw}");
    }
    let server_task = tokio::spawn(async move {
        let (reader, mut writer) = tokio::io::split(server);
        let mut reader = BufReader::new(reader);
        let mut first = String::new();
        reader.read_line(&mut first).await.unwrap();
        writer.write_all(b"RPRT 0\n").await.unwrap();
        first
    });
    client.set_ptt(Vfo::Current, PttState::Off).await.unwrap();
    assert_eq!(
        server_task.await.unwrap(),
        "T 0\n",
        "the first line the daemon reads is the unkey: no key-down was written"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn unkey_still_sends_t0_under_a_refusal() {
    let (client, server) = connected(client_with(Some(REASON))).await;
    let server_task = tokio::spawn(async move {
        let (reader, mut writer) = tokio::io::split(server);
        let mut reader = BufReader::new(reader);
        let mut command = String::new();
        reader.read_line(&mut command).await.unwrap();
        writer.write_all(b"RPRT 0\n").await.unwrap();
        command
    });
    assert!(client.set_ptt(Vfo::Current, PttState::Off).await.is_ok());
    assert_eq!(server_task.await.unwrap(), "T 0\n");
}

#[tokio::test(flavor = "current_thread")]
async fn no_refusal_keys_with_t1() {
    let (client, server) = connected(client_with(None)).await;
    let server_task = tokio::spawn(async move {
        let (reader, mut writer) = tokio::io::split(server);
        let mut reader = BufReader::new(reader);
        let mut command = String::new();
        reader.read_line(&mut command).await.unwrap();
        writer.write_all(b"RPRT 0\n").await.unwrap();
        command
    });
    client.set_ptt(Vfo::Current, PttState::On).await.unwrap();
    assert_eq!(server_task.await.unwrap(), "T 1\n");
}
