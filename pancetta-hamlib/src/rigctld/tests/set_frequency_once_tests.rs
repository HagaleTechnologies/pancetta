//! PAN-532: `set_frequency_once` puts at most one `F` write on the wire. A
//! rejected write is returned, never retried.

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Fake rigctld answering every command with `reply` and counting `F` writes
/// until the client hangs up.
async fn frequency_writes(reply: &'static str) -> (Result<()>, usize) {
    let (client, server) = super::split_read_tests::connected_client().await;
    let writes = Arc::new(AtomicUsize::new(0));
    let counted = writes.clone();
    let task = tokio::spawn(async move {
        let (reader, mut writer) = tokio::io::split(server);
        let mut reader = BufReader::new(reader);
        loop {
            let mut command = String::new();
            if reader.read_line(&mut command).await.unwrap_or(0) == 0 {
                break;
            }
            if command.starts_with("F ") {
                assert_eq!(command, "F 14074000\n");
                counted.fetch_add(1, Ordering::SeqCst);
            }
            if writer
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .is_err()
            {
                break;
            }
        }
    });
    let result = client.set_frequency_once(Vfo::Current, 14_074_000).await;
    drop(client);
    task.await.unwrap();
    (result, writes.load(Ordering::SeqCst))
}

#[tokio::test(flavor = "current_thread")]
async fn rejected_write_is_sent_once() {
    let (result, writes) = frequency_writes("RPRT -1").await;
    assert!(result.is_err());
    assert_eq!(writes, 1, "a rejected one-shot write must not be retried");
}

#[tokio::test(flavor = "current_thread")]
async fn acknowledged_write_is_sent_once() {
    let (result, writes) = frequency_writes("RPRT 0").await;
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(writes, 1);
}
