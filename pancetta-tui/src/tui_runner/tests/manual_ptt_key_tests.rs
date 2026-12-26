// PAN-635: the TX badge follows the keyed level, so a lit badge means `p`
// unkeys; the TUI lets it through under TX Disabled so the person can unkey.
use super::key_tests::{key, make_runner};
use super::*;

#[tokio::test]
async fn key_p_sends_toggle_while_tx_disabled_and_transmitting() {
    let (mut r, cmd_rx, app) = make_runner().await;
    {
        let mut a = app.write().await;
        a.tx_policy = pancetta_core::TxPolicy::Disabled;
        a.is_transmitting = true;
    }
    r.handle_key_event(key('p')).await.unwrap();
    assert!(
        matches!(cmd_rx.try_recv(), Ok(TuiCommand::TogglePtt)),
        "p must reach the relay to unkey while the badge is lit"
    );
    assert!(!app.read().await.status_message().contains("Can't key PTT"));

    // With the badge dark, Disabled still refuses the key-down locally.
    app.write().await.is_transmitting = false;
    r.handle_key_event(key('p')).await.unwrap();
    assert!(
        cmd_rx.try_recv().is_err(),
        "p must not emit TogglePtt while TX is Disabled and the rig is not keyed"
    );
    assert!(app.read().await.status_message().contains("Can't key PTT"));
}
