// PAN-583: `DurableInbox::recv` waits on the channel's wake signal instead of
// polling. Every enqueue and every durable park must wake it, a dropped
// `recv` must take nothing, and concurrent senders must lose nothing.
use super::*;

/// A message from the transmitter to `to`, tagged `(a, b)`.
fn msg(to: ComponentId, a: f32, b: f32) -> ComponentMessage {
    ComponentMessage::new(
        ComponentId::Ft8Transmitter,
        to,
        MessageType::AudioData(vec![a, b]),
        Instant::now(),
    )
}

fn tag(m: ComponentMessage) -> (f32, f32) {
    match m.message_type {
        MessageType::AudioData(v) => (v[0], v[1]),
        other => panic!("expected AudioData, got {other:?}"),
    }
}

const WAKE_BOUND: Duration = Duration::from_secs(1);

#[tokio::test]
async fn recv_waits_on_an_empty_inbox_until_a_send_wakes_it() {
    let bus = MessageBus::new(8).unwrap();
    let inbox = Arc::new(bus.durable_inbox(ComponentId::Qso).await.unwrap());
    let waiter = tokio::spawn({
        let inbox = Arc::clone(&inbox);
        async move { inbox.recv().await }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !waiter.is_finished(),
        "recv must stay pending on an empty inbox"
    );

    bus.send_message(msg(ComponentId::Qso, 1.0, 0.0))
        .await
        .unwrap();
    let message = tokio::time::timeout(WAKE_BOUND, waiter)
        .await
        .expect("a send_message must wake recv within 1 s")
        .unwrap();
    assert_eq!(tag(message), (1.0, 0.0));
}

#[tokio::test]
async fn a_durable_park_wakes_recv() {
    let bus = MessageBus::new(1).unwrap();
    let inbox = Arc::new(bus.durable_inbox(ComponentId::Qso).await.unwrap());
    let (raw, _rx) = bus.get_or_create_channel(ComponentId::Qso).await.unwrap();
    let waiter = tokio::spawn({
        let inbox = Arc::clone(&inbox);
        async move {
            let first = inbox.recv().await;
            let second = inbox.recv().await;
            (first, second)
        }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!waiter.is_finished());

    // A raw-`Sender` send fills the one slot and raises no wake.
    raw.try_send(msg(ComponentId::Qso, 1.0, 0.0)).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !waiter.is_finished(),
        "a raw Sender send raises no wake; only the park may end the wait"
    );

    assert_eq!(
        bus.send_message_durable(msg(ComponentId::Qso, 2.0, 0.0))
            .await,
        DurableDelivery::Parked
    );
    let (first, second) = tokio::time::timeout(WAKE_BOUND, waiter)
        .await
        .expect("a durable park must wake recv within 1 s")
        .unwrap();
    assert_eq!(tag(first), (1.0, 0.0), "the raw message came first");
    assert_eq!(tag(second), (2.0, 0.0), "the parked message came next");
}

#[tokio::test]
async fn park_for_test_wakes_recv() {
    let bus = MessageBus::new(8).unwrap();
    let inbox = Arc::new(bus.durable_inbox(ComponentId::Qso).await.unwrap());
    let waiter = tokio::spawn({
        let inbox = Arc::clone(&inbox);
        async move { inbox.recv().await }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!waiter.is_finished());

    bus.park_for_test(msg(ComponentId::Qso, 3.0, 0.0));
    let message = tokio::time::timeout(WAKE_BOUND, waiter)
        .await
        .expect("park_for_test must wake recv within 1 s")
        .unwrap();
    assert_eq!(tag(message), (3.0, 0.0));
}

#[tokio::test]
async fn a_dropped_recv_loses_no_message() {
    let bus = MessageBus::new(8).unwrap();
    let inbox = bus.durable_inbox(ComponentId::Qso).await.unwrap();
    {
        let mut pending = std::pin::pin!(inbox.recv());
        assert!(
            tokio::time::timeout(Duration::from_millis(5), pending.as_mut())
                .await
                .is_err(),
            "recv must wait on an empty inbox"
        );
        // The send notifies the registered waiter; the future is then
        // dropped without being polled again.
        bus.send_message(msg(ComponentId::Qso, 4.0, 0.0))
            .await
            .unwrap();
    }
    assert_eq!(
        tag(inbox.try_recv().expect("the dropped recv took no message")),
        (4.0, 0.0)
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(50), inbox.recv())
            .await
            .is_err(),
        "the emptied inbox waits again"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recv_sees_every_message_from_concurrent_senders_in_order() {
    const SENDERS: usize = 4;
    const PER_SENDER: usize = 1_000;
    let bus = MessageBus::new(64).unwrap();
    let inbox = bus.durable_inbox(ComponentId::Qso).await.unwrap();

    let mut senders = Vec::new();
    for s in 0..SENDERS {
        let bus = bus.clone();
        senders.push(tokio::spawn(async move {
            for n in 0..PER_SENDER {
                let delivery = bus
                    .send_message_durable(msg(ComponentId::Qso, s as f32, n as f32))
                    .await;
                assert_ne!(delivery, DurableDelivery::Dropped);
                if n % 32 == 31 {
                    tokio::task::yield_now().await;
                }
            }
        }));
    }

    let mut next = [0usize; SENDERS];
    for received in 0..SENDERS * PER_SENDER {
        let message = tokio::time::timeout(Duration::from_secs(5), inbox.recv())
            .await
            .unwrap_or_else(|_| panic!("message {received} did not arrive within 5 s"));
        let (s, n) = tag(message);
        let (s, n) = (s as usize, n as usize);
        assert_eq!(n, next[s], "sender {s} out of order");
        next[s] += 1;
    }
    for sender in senders {
        sender.await.unwrap();
    }
    assert_eq!(next, [PER_SENDER; SENDERS]);
    assert!(inbox.try_recv().is_err(), "nothing extra arrived");
}
