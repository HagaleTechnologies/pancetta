// PAN-564: every health message comes from the fixed table; only a
// plain-words duration is formatted in, so no secret, path or error text can
// reach a notification.
use super::*;
use HealthCondition::*;

#[test]
fn every_message_comes_from_the_fixed_table() {
    let table = [
        (
            RigLinkLost,
            "rig_link_lost",
            "Station alert: rig link lost",
            "The rig has stopped answering CAT polls. Transmit is held until it answers. It began 1 minute ago.",
            "Station recovered: rig link is back",
            "The rig is answering CAT polls again. It lasted 1 minute.",
        ),
        (
            RxAudioDead,
            "rx_audio_dead",
            "Station alert: receive audio is dead",
            "No audio is arriving from the input device, so nothing is being decoded. It began 1 minute ago.",
            "Station recovered: receive audio is working",
            "Audio is arriving from the input device again. It lasted 1 minute.",
        ),
        (
            TxAudioDead,
            "tx_audio_dead",
            "Station alert: transmit audio is dead",
            "The output device has stopped calling back. Transmit is held until it does. It began 1 minute ago.",
            "Station recovered: transmit audio is working",
            "The output device is calling back again. It lasted 1 minute.",
        ),
        (
            ClockSkewed,
            "clock_skewed",
            "Station alert: clock is skewed",
            "The station clock is off by 0.3 s or more against pool.ntp.org. FT8 needs it within 0.3 s. It began 1 minute ago.",
            "Station recovered: clock is within 0.3 s",
            "The latest check against pool.ntp.org is within 0.3 s. It lasted 1 minute.",
        ),
        (
            PttOffUnconfirmed,
            "ptt_off_unconfirmed",
            "Station alert: PTT may still be keyed",
            "The rig did not confirm PTT off. Check the radio now; it may still be transmitting. It began 1 minute ago.",
            "Station recovered: PTT off confirmed",
            "The rig confirmed PTT off. It lasted 1 minute.",
        ),
    ];
    assert_eq!(table.map(|row| row.0), HealthCondition::ALL);
    let utc = UtcTimestamp::now();
    for (condition, slug, lost_title, lost_message, rec_title, rec_message) in table {
        let lost = HealthEvent {
            condition,
            state: HealthState::Lost,
            down_secs: 60,
            began_secs_ago: None,
        };
        let recovered = HealthEvent {
            condition,
            state: HealthState::Recovered,
            down_secs: 100,
            began_secs_ago: None,
        };
        assert_eq!(condition.slug(), slug);
        assert_eq!(lost.title(), lost_title);
        assert_eq!(lost.message(), lost_message);
        assert_eq!(recovered.title(), rec_title);
        assert_eq!(recovered.message(), rec_message);
        for (event, state, title, message) in [
            (lost, "lost", lost_title, lost_message),
            (recovered, "recovered", rec_title, rec_message),
        ] {
            let payload = event.webhook_payload(utc);
            let fields = payload.as_object().unwrap();
            let mut keys: Vec<&str> = fields.keys().map(String::as_str).collect();
            keys.sort_unstable();
            assert_eq!(
                keys,
                [
                    "condition",
                    "down_secs",
                    "message",
                    "source",
                    "state",
                    "title",
                    "type",
                    "utc_time",
                    "version"
                ]
            );
            assert_eq!(payload["type"], "health_alert");
            assert_eq!(payload["source"], "pancetta");
            assert_eq!(payload["version"], 1);
            assert_eq!(payload["utc_time"], utc.to_rfc3339());
            assert_eq!(payload["condition"], slug);
            assert_eq!(payload["state"], state);
            assert_eq!(payload["down_secs"], event.down_secs);
            assert_eq!(payload["title"], title);
            assert_eq!(payload["message"], message);
        }
    }
    assert_eq!(
        (HealthState::Lost.as_str(), HealthState::Recovered.as_str()),
        ("lost", "recovered")
    );
}

/// PAN-605: a lost event sent after its fault cleared formats
/// `It began ...` from `began_secs_ago`, while the payload reports the
/// fault's real duration in `down_secs` and keeps exactly the nine keys.
#[test]
fn late_lost_message_uses_when_the_fault_began() {
    let late = HealthEvent {
        condition: RxAudioDead,
        state: HealthState::Lost,
        down_secs: 150,
        began_secs_ago: Some(300),
    };
    assert_eq!(
        late.message(),
        "No audio is arriving from the input device, so nothing is being decoded. It began 5 minutes ago."
    );
    let payload = late.webhook_payload(UtcTimestamp::now());
    assert_eq!(payload["down_secs"], 150);
    assert_eq!(payload["message"], late.message());
    let fields = payload.as_object().unwrap();
    let mut keys: Vec<&str> = fields.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "condition",
            "down_secs",
            "message",
            "source",
            "state",
            "title",
            "type",
            "utc_time",
            "version"
        ]
    );
}

#[test]
fn durations_read_in_plain_words() {
    for (secs, words) in [
        (0, "under a minute"),
        (59, "under a minute"),
        (60, "1 minute"),
        (119, "1 minute"),
        (120, "2 minutes"),
        (7199, "119 minutes"),
        (7200, "2 hours"),
    ] {
        assert_eq!(plain_duration(secs), words, "{secs} s");
    }
}
