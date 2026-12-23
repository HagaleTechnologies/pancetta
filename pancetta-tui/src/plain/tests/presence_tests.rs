//! PAN-571: typed lines count as presence; printed output does not.

use super::session_tests::{decode, feed_period, front_end};
use super::*;

#[tokio::test]
async fn typed_lines_stamp_presence_before_parsing() {
    for line in ["", "fly", "help", "call 99"] {
        let (mut fe, _rx, presence) = front_end().await;
        let before = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        fe.on_input(InputEvent::Line(line.to_string()));
        let stamped = presence.load(Ordering::Relaxed);
        assert!(
            stamped >= before,
            "line {line:?} stamped {stamped} < {before}"
        );
    }
}

#[tokio::test]
async fn printed_output_and_eof_never_stamp_presence() {
    let (mut fe, _rx, presence) = front_end().await;
    fe.start();
    let now = Instant::now();
    fe.on_message(TuiMessage::TxStatus { active: true }, now)
        .await;
    fe.on_message(TuiMessage::AlertBell, now).await;
    let mut caller = decode("K5ARH DL1ABC -09", "DL1ABC", -8);
    caller.is_directed_at_us = true;
    feed_period(&mut fe, vec![caller]).await;
    fe.tick(now + Duration::from_secs(10));
    fe.on_input(InputEvent::Eof);
    assert_eq!(presence.load(Ordering::Relaxed), 0);
}
