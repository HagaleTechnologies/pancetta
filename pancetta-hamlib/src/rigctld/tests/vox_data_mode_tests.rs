//! PAN-618: an audio-keyed (VOX) client never writes PTT. Its data-mode
//! (re)connect reads PTT with `t` instead of forcing `T 0`, and refuses to
//! prepare the mode while the rig reports it keyed.

use super::*;

async fn expect(
    reader: &mut BufReader<tokio::net::tcp::OwnedReadHalf>,
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    expected: &str,
    response: &str,
) {
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    assert_eq!(line.trim(), expected);
    assert!(
        !line.trim_start().starts_with("T ") && !line.contains("set_ptt"),
        "an audio-keyed client wrote PTT: {line:?}"
    );
    writer.write_all(response.as_bytes()).await.unwrap();
}

fn vox_client(port: u16, ready: &DataModeReadiness) -> RigctldClient {
    RigctldClient::new(RigctldConfig {
        port,
        command_timeout_ms: 500,
        ..Default::default()
    })
    .with_audio_keyed(true)
    .with_data_mode(
        DataModePolicy::new("PKTUSB", Some(3000)).unwrap(),
        ready.clone(),
    )
}

#[tokio::test(flavor = "current_thread")]
async fn vox_data_mode_checks_off_without_a_ptt_write() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ready = DataModeReadiness::new(true);
    let client = vox_client(listener.local_addr().unwrap().port(), &ready);
    let server = tokio::spawn(async move {
        // Startup connect, then a reconnect: neither writes `T 0` or `T 1`.
        for _ in 0..2 {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut read = BufReader::new(read);
            for (command, response) in [
                ("f", "14074000\n"),
                ("t", "0\n"),
                ("\\get_vfo", "VFOA\n"),
                ("s", "0\nVFOB\n"),
                ("\\set_mode PKTUSB 3000", "RPRT 0\n"),
            ] {
                expect(&mut read, &mut write, command, response).await;
            }
            // Hold the socket until the client drops it.
            let mut rest = String::new();
            while read.read_line(&mut rest).await.unwrap_or(0) > 0 {
                assert!(
                    !rest.trim_start().starts_with("T "),
                    "an audio-keyed client wrote PTT: {rest:?}"
                );
                rest.clear();
            }
        }
    });
    client.connect().await.unwrap();
    assert!(
        ready.is_ready(),
        "data mode is prepared without a PTT write"
    );
    client.disconnect().await.unwrap();
    client.connect().await.unwrap();
    assert!(ready.is_ready(), "a reconnect prepares it again");
    client.disconnect().await.unwrap();
    server.await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn vox_data_mode_refuses_a_rig_that_reports_keyed() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ready = DataModeReadiness::new(true);
    let client = vox_client(listener.local_addr().unwrap().port(), &ready);
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        expect(&mut read, &mut write, "f", "14074000\n").await;
        expect(&mut read, &mut write, "t", "1\n").await;
    });
    let err = client
        .connect()
        .await
        .expect_err("a keyed rig must fail the data-mode check closed");
    assert!(err.to_string().contains("reports PTT On"), "{err}");
    assert!(!ready.is_ready());
    server.await.unwrap();
}
