// PAN-315. TLS trust for the cqdx.io client client: a server certificate
// the rustls verifier does not trust is rejected (test-support/tls.rs).
use super::*;
mod fixture {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../test-support/tls.rs"
    ));
}
#[tokio::test]
async fn tls_untrusted_cqdx() {
    fixture::rejects_http(
        CqdxClient::http_builder(Some(std::time::Duration::from_secs(30)))
            .no_proxy()
            .build()
            .unwrap(),
    )
    .await;
}

// PAN-501: the accepted rejection wording, both platforms, run on any host.
#[test]
fn untrusted_rejection_text_accepts_webpki_wording() {
    for phrase in [
        "unknownissuer",
        "unknown issuer",
        "self-signed certificate",
        "untrusted root",
    ] {
        let text = format!("error sending request; invalid peer certificate: {phrase}");
        for macos in [false, true] {
            assert!(
                fixture::is_untrusted_rejection_text(&text, macos),
                "{phrase} (macos = {macos})"
            );
        }
    }
}
#[test]
fn untrusted_rejection_text_accepts_apple_wording_only_on_macos() {
    // PAN-515: the text macOS 26.7.3 printed, normalized as `rejects_untrusted` does.
    let observed = "error sending request for url (https://127.0.0.1:PORT/); client error (Connect); invalid peer certificate: Other(OtherError(\"“localhost” certificate is not standards compliant: -67901\"))"
        .to_ascii_lowercase();
    assert!(
        fixture::is_untrusted_rejection_text(&observed, true),
        "{observed}"
    );
    assert!(
        !fixture::is_untrusted_rejection_text(&observed, false),
        "{observed}"
    );
}
#[test]
fn untrusted_rejection_text_refuses_apple_wording_the_mac_never_printed() {
    // PAN-515: "not trusted" came from reading code; the Mac never printed it.
    let text = "invalid peer certificate: \"localhost\" certificate is not trusted";
    for macos in [false, true] {
        assert!(
            !fixture::is_untrusted_rejection_text(text, macos),
            "{text} (macos = {macos})"
        );
    }
}
#[test]
fn untrusted_rejection_text_still_rejects_unrelated_wording() {
    for text in [
        "error sending request; dns error: failed to lookup address",
        "connection refused",
        "operation timed out",
    ] {
        for macos in [false, true] {
            assert!(
                !fixture::is_untrusted_rejection_text(text, macos),
                "{text} (macos = {macos})"
            );
        }
    }
}
