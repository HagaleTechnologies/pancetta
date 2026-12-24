//! PAN-570: the advisory `wavelog upload` doctor check, against local mock
//! servers. It verifies the settings with a token request and a dry-run
//! import, never a real import, and never changes the verdict.

use super::tests::{fixture_ctx, fixture_report};
use super::*;
use serde_json::{json, Value};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TOKEN: &str = "wl2_0123456789abcdef";
const TOKEN_PATH: &str = "/index.php/api/v2/token";
const QSO_PATH: &str = "/index.php/api/v2/qso";

fn enabled(url: &str) -> WavelogConfig {
    WavelogConfig {
        enabled: true,
        url: url.to_string(),
        token: TOKEN.to_string(),
        station_profile_id: 1,
        // The mock server binds loopback.
        allow_private_targets: true,
    }
}

fn token_ok() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "data": {"scopes": ["qso:read", "qso:write"], "expires_at": "2027-06-30 12:00:00"}
    }))
}

fn dry_run_ok() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({"data": {"dryrun": true, "parsed": 1}}))
}

fn error(status: u16, code: &str) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(json!({
        "error": {"code": code, "message": format!("echo {TOKEN}"), "details": null}
    }))
}

async fn server(token: ResponseTemplate, qso: ResponseTemplate) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(TOKEN_PATH))
        .respond_with(token)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(QSO_PATH))
        .respond_with(qso)
        .mount(&server)
        .await;
    server
}

fn endpoint(server: &MockServer) -> String {
    let address = server.address();
    format!("{}:{}", address.ip(), address.port())
}

fn assert_no_token(outcome: &CheckOutcome) {
    assert!(!outcome.detail.contains(TOKEN), "{}", outcome.detail);
    assert!(
        !outcome.fix.as_deref().unwrap_or_default().contains(TOKEN),
        "{:?}",
        outcome.fix
    );
}

async fn probe(cfg: WavelogConfig) -> CheckOutcome {
    wavelog_probe(cfg, system_lookup(), Duration::from_secs(5)).await
}

#[tokio::test]
async fn wavelog_check_matrix() {
    // Off: PASS and nothing sent.
    let quiet = server(token_ok(), dry_run_ok()).await;
    let mut off = enabled(&quiet.uri());
    off.enabled = false;
    let outcome = probe(off).await;
    assert_eq!(outcome.status, CheckStatus::Pass);
    assert_eq!(outcome.detail, "not enabled (skipped)");
    assert!(outcome.fix.is_none());

    // A private URL without the opt-in fails offline, before any request.
    let mut private = enabled("http://192.168.1.20");
    private.allow_private_targets = false;
    let outcome = probe(private).await;
    assert_eq!(outcome.status, CheckStatus::Fail);
    assert_eq!(
        outcome.detail,
        "network.wavelog.url names a private-network host"
    );
    assert_eq!(
        outcome.fix.as_deref(),
        Some("use an https URL on a public host, or set network.wavelog.allow_private_targets = true")
    );
    assert_no_token(&outcome);
    let mut loopback = enabled(&quiet.uri());
    loopback.allow_private_targets = false;
    let outcome = probe(loopback).await;
    assert_eq!(outcome.status, CheckStatus::Fail);
    assert_eq!(outcome.detail, "network.wavelog.url names a loopback host");
    assert_eq!(
        outcome.fix.as_deref(),
        Some("use an https URL on a public host, or set network.wavelog.allow_private_targets = true")
    );
    assert_no_token(&outcome);
    assert!(quiet.received_requests().await.unwrap().is_empty());

    let no_write_scope = ResponseTemplate::new(200).set_body_json(json!({
        "data": {"scopes": ["qso:read"], "expires_at": null}
    }));
    let no_expiry = ResponseTemplate::new(200).set_body_json(json!({
        "data": {"scopes": ["qso:write"], "expires_at": null}
    }));
    let cases: Vec<(&str, ResponseTemplate, ResponseTemplate, CheckStatus, &str, &str)> = vec![
        (
            "pass",
            token_ok(),
            dry_run_ok(),
            CheckStatus::Pass,
            "{ep} token has qso:write (expires 2027-06-30 12:00:00); dry run for station profile 1 parsed 1 record, imported nothing",
            "",
        ),
        (
            "pass without expiry",
            no_expiry,
            dry_run_ok(),
            CheckStatus::Pass,
            "{ep} token has qso:write (no expiry); dry run for station profile 1 parsed 1 record, imported nothing",
            "",
        ),
        (
            "401",
            error(401, "invalid_token"),
            dry_run_ok(),
            CheckStatus::Fail,
            "{ep} rejected the token (HTTP 401 invalid_token)",
            "create a Wavelog API v2 token (it starts with wl2_; a v1 API key does not work) and set network.wavelog.token",
        ),
        (
            "no qso:write",
            no_write_scope,
            dry_run_ok(),
            CheckStatus::Fail,
            "{ep} token lacks the qso:write scope",
            "create a token with the qso:write scope in Wavelog and set network.wavelog.token",
        ),
        (
            "403 on the dry run",
            token_ok(),
            error(403, "forbidden"),
            CheckStatus::Fail,
            "{ep} refused station profile 1 (HTTP 403 forbidden)",
            "set network.wavelog.station_profile_id to a station location owned by the token's user",
        ),
        (
            "404",
            ResponseTemplate::new(404),
            dry_run_ok(),
            CheckStatus::Fail,
            "{ep} has no Wavelog API v2 (HTTP 404)",
            "check network.wavelog.url; Wavelog 3.1.0 or later is needed",
        ),
        (
            "301",
            ResponseTemplate::new(301).insert_header("Location", "http://example.invalid/"),
            dry_run_ok(),
            CheckStatus::Fail,
            "{ep} redirected the request (HTTP 301)",
            "set network.wavelog.url to the address the server redirects to",
        ),
        (
            "201 dry run",
            token_ok(),
            ResponseTemplate::new(201).set_body_json(json!({
                "data": {"parsed": 1, "imported": 1, "skipped": 0, "messages": []}
            })),
            CheckStatus::Fail,
            "{ep} imported the test contact instead of a dry run",
            "delete the N0CALL contact dated 1970-01-01 from station profile 1 in Wavelog",
        ),
        (
            "503",
            ResponseTemplate::new(503),
            dry_run_ok(),
            CheckStatus::Warn,
            "{ep} answered HTTP 503",
            "check the Wavelog server, then re-run `pancetta doctor`",
        ),
    ];
    for (name, token, qso, status, detail, fix) in cases {
        let server = server(token, qso).await;
        let ep = endpoint(&server);
        let outcome = probe(enabled(&server.uri())).await;
        assert_eq!(outcome.status, status, "{name}: {}", outcome.detail);
        assert_eq!(outcome.detail, detail.replace("{ep}", &ep), "{name}");
        if fix.is_empty() {
            assert!(outcome.fix.is_none(), "{name}");
        } else {
            assert_eq!(outcome.fix.as_deref(), Some(fix), "{name}");
        }
        assert_no_token(&outcome);
        // The 301 was answered, not followed: only the token request reached us.
        if name == "301" {
            assert_eq!(server.received_requests().await.unwrap().len(), 1);
        }
    }

    // A server that never answers inside the deadline is a warning.
    let slow = server(token_ok().set_delay(Duration::from_secs(3)), dry_run_ok()).await;
    let ep = endpoint(&slow);
    let outcome = wavelog_probe(
        enabled(&slow.uri()),
        system_lookup(),
        Duration::from_millis(300),
    )
    .await;
    assert_eq!(outcome.status, CheckStatus::Warn);
    assert_eq!(outcome.detail, format!("{ep} unreachable (timed out)"));
    assert_eq!(
        outcome.fix.as_deref(),
        Some(format!("check DNS, routing and firewall access to {ep}").as_str())
    );
}

/// Doctor's only POST is a dry run: the token request, then exactly one
/// `"dryrun": true` import of the synthetic N0CALL record, bearing the token
/// in the header only.
#[tokio::test]
async fn wavelog_check_sends_only_a_dry_run() {
    let server = server(token_ok(), dry_run_ok()).await;
    let cfg = enabled(&server.uri());
    // The production wrapper: its own thread and runtime.
    let outcome = tokio::task::spawn_blocking(move || {
        wavelog_outcome(cfg, system_lookup(), Duration::from_secs(5))
    })
    .await
    .unwrap();
    assert_eq!(outcome.status, CheckStatus::Pass, "{}", outcome.detail);

    let requests = server.received_requests().await.unwrap();
    let lines: Vec<_> = requests
        .iter()
        .map(|r| format!("{} {}", r.method, r.url.path()))
        .collect();
    assert_eq!(
        lines,
        [format!("GET {TOKEN_PATH}"), format!("POST {QSO_PATH}")]
    );
    for request in &requests {
        let auth = request
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok());
        assert_eq!(auth, Some(format!("Bearer {TOKEN}").as_str()));
    }
    for post in requests.iter().filter(|r| r.method.as_str() == "POST") {
        let body: Value = serde_json::from_slice(&post.body).unwrap();
        assert_eq!(body["dryrun"], json!(true), "{body}");
        assert_eq!(body["import_type"], json!("adif"));
        assert_eq!(body["station_profile_id"], json!(1));
        assert_eq!(body["adif"], json!(WAVELOG_DRY_RUN_RECORD));
    }

    // A refused token stops before any POST.
    let refused = self::server(error(401, "invalid_token"), dry_run_ok()).await;
    let outcome = probe(enabled(&refused.uri())).await;
    assert_eq!(outcome.status, CheckStatus::Fail);
    let requests = refused.received_requests().await.unwrap();
    assert!(requests.iter().all(|r| r.method.as_str() != "POST"));
}

/// The Wavelog row is advisory: its failure never changes the verdict or the
/// exit code, and it is the eleventh, last row.
#[test]
fn wavelog_check_is_advisory() {
    let checks = build_checks();
    assert_eq!(checks.len(), 11);
    assert_eq!(checks[10].name, "wavelog upload");
    assert!(checks[10].role == CheckRole::Advisory);

    let ctx = fixture_ctx();
    let mut statuses = [CheckStatus::Pass; 11];
    let ready = fixture_report(&ctx, statuses);
    for failed in [CheckStatus::Warn, CheckStatus::Fail] {
        statuses[10] = failed;
        let report = fixture_report(&ctx, statuses);
        assert_eq!(report.verdict, ready.verdict);
        assert_eq!(report.exit_code, ready.exit_code);
    }

    // With Wavelog off in the config, the real check sends nothing and passes.
    let outcome = (build_checks()[10].run)(&ctx);
    assert_eq!(outcome.status, CheckStatus::Pass);
    assert_eq!(outcome.detail, "not enabled (skipped)");
}
