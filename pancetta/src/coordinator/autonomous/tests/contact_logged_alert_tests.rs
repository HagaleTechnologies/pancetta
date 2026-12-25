//! PAN-563: the Autonomous inbox hands a `ContactLogged` to the alert
//! dispatcher and rings the TUI bell only when `[alerts.bell] on_logged`.
use super::*;
use crate::message_bus::{ContactLogged, MessageBus};

fn logged(qso_uuid: &str) -> ContactLogged {
    ContactLogged {
        qso_uuid: qso_uuid.into(),
        callsign: "DL1ABC".into(),
        band: Some("20m".into()),
        mode: "FT8".into(),
        rst_sent: Some(-12),
        rst_received: Some(-10),
        logged_at: pancetta_core::time::UtcTimestamp::now(),
    }
}

fn bell_dispatcher(on_logged: bool) -> super::super::alerts::AlertDispatcher {
    let mut config = pancetta_config::alerts::AlertsConfig::default();
    config.bell.enabled = true;
    config.bell.on_logged = on_logged;
    super::super::alerts::AlertDispatcher::new(
        config,
        crate::priority_evaluator::CachedStationLookup::new(),
        Default::default(),
        true,
        "K5TEST",
    )
    .unwrap()
}

#[tokio::test]
async fn contact_logged_rings_the_tui_bell_only_when_on_logged() {
    let bus = MessageBus::new(4).unwrap();
    let (_, tui) = bus.create_channel(ComponentId::Tui).await.unwrap();

    let mut on = bell_dispatcher(true);
    let deliveries = alert_contact_logged(&mut on, &logged("qso-1"), &bus).await;
    assert!(deliveries.is_empty(), "the bell needs no HTTP delivery");
    let mut bells = 0;
    while let Ok(message) = tui.try_recv() {
        if matches!(message.message_type, MessageType::AlertBell) {
            bells += 1;
        }
    }
    assert_eq!(bells, 1, "one bell for one logged contact");

    // The same contact again rings nothing: once per contact.
    alert_contact_logged(&mut on, &logged("qso-1"), &bus).await;
    assert!(tui.try_recv().is_err());

    let mut off = bell_dispatcher(false);
    alert_contact_logged(&mut off, &logged("qso-2"), &bus).await;
    assert!(
        tui.try_recv().is_err(),
        "with on_logged = false no bell is sent"
    );
}
