//! PAN-570: the Wavelog API v2 client against local raw-TCP servers.
use super::*;
use crate::test_support::{assert_error_omits, closed_port};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, Mutex};

const TOKEN: &str = "wl2_test0123456789";
const RECORD: &str =
    "<CALL:6>DL1ABC<QSO_DATE:8>20261222<TIME_ON:6>140211<BAND:3>20m<MODE:3>FT8<EOR>";

/// Read one whole request: headers and its `Content-Length` body.
fn read_request(stream: &mut std::net::TcpStream) -> String {
    let mut request = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = stream.read(&mut buf).unwrap_or(0);
        if n == 0 {
            break;
        }
        request.extend_from_slice(&buf[..n]);
        if let Some(head_end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
            let header = String::from_utf8_lossy(&request[..head_end]);
            let length: usize = header
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.trim()
                        .eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse().ok())
                        .flatten()
                })
                .unwrap_or(0);
            if request.len() >= head_end + 4 + length {
                break;
            }
        }
    }
    String::from_utf8_lossy(&request).into_owned()
}

/// Answer the next connections with `answers`, in order, recording each
/// request.
fn serve_answers(answers: Vec<String>) -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for answer in answers {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let request = read_request(&mut stream);
            log.lock().unwrap().push(request);
            let _ = stream.write_all(answer.as_bytes());
        }
    });
    (addr, seen)
}

fn answer(status: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn client_for(base: &str) -> WavelogClient {
    WavelogClient::new(base, TOKEN.to_string(), 1, reqwest::Client::builder()).unwrap()
}

fn header<'a>(request: &'a str, name: &str) -> Option<&'a str> {
    request
        .split("\r\n\r\n")
        .next()
        .unwrap_or("")
        .lines()
        .find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.trim()
                .eq_ignore_ascii_case(name)
                .then_some(value.trim())
        })
}

fn json_body(request: &str) -> serde_json::Value {
    let body = request.split("\r\n\r\n").nth(1).unwrap_or("");
    serde_json::from_str(body).unwrap_or_else(|e| panic!("body is not JSON ({e}): {body}"))
}

enum Expect {
    Logged,
    Duplicate,
    Failed(UploadFailureClass, &'static str),
}

#[tokio::test]
async fn wavelog_response_classification_matrix() {
    let big = format!(
        "{{\"data\":{{\"imported\":1,\"pad\":\"{}\"}}}}",
        "x".repeat(70 * 1024)
    );
    let rows: Vec<(&str, String, Expect)> = vec![
        (
            "201 Created",
            r#"{"data":{"parsed":1,"imported":1,"skipped":0,"messages":[]}}"#.into(),
            Expect::Logged,
        ),
        (
            "201 Created",
            r#"{"data":{"parsed":1,"imported":0,"skipped":1,"messages":[]}}"#.into(),
            Expect::Duplicate,
        ),
        (
            "201 Created",
            r#"{"data":{"parsed":1,"imported":0,"skipped":0,"messages":["missing BAND"]}}"#.into(),
            Expect::Failed(UploadFailureClass::RecordRejected, "missing BAND"),
        ),
        (
            "201 Created",
            r#"{"data":{"parsed":1,"imported":0,"skipped":1,"messages":["station callsign mismatch"]}}"#
                .into(),
            Expect::Failed(UploadFailureClass::RecordRejected, "station callsign mismatch"),
        ),
        (
            "201 Created",
            r#"{"data":{"parsed":1,"imported":0,"skipped":0,"messages":[]}}"#.into(),
            Expect::Failed(UploadFailureClass::RecordRejected, "imported nothing"),
        ),
        (
            "200 OK",
            "<html>login</html>".into(),
            Expect::Failed(UploadFailureClass::Transient, "not a Wavelog API v2 result"),
        ),
        (
            "401 Unauthorized",
            r#"{"error":{"code":"invalid_token","message":"Token is not valid"}}"#.into(),
            Expect::Failed(
                UploadFailureClass::LoginRejected,
                "Wavelog authentication failed: HTTP 401 Unauthorized — invalid_token: Token is not valid",
            ),
        ),
        (
            "403 Forbidden",
            r#"{"error":{"code":"insufficient_scope","message":"qso:write required"}}"#.into(),
            Expect::Failed(UploadFailureClass::LoginRejected, "Wavelog refused the token"),
        ),
        (
            "404 Not Found",
            r#"{"error":{"code":"not_found","message":"no route"}}"#.into(),
            Expect::Failed(UploadFailureClass::LoginRejected, "Wavelog 3.1.0 or later"),
        ),
        (
            "405 Method Not Allowed",
            "".into(),
            Expect::Failed(UploadFailureClass::LoginRejected, "Wavelog 3.1.0 or later"),
        ),
        (
            "400 Bad Request",
            r#"{"error":{"code":"validation_error","message":"bad adif"}}"#.into(),
            Expect::Failed(UploadFailureClass::RecordRejected, "validation_error: bad adif"),
        ),
        (
            "409 Conflict",
            r#"{"error":{"code":"conflict","message":"Duplicate"}}"#.into(),
            Expect::Failed(UploadFailureClass::RecordRejected, "HTTP 409"),
        ),
        (
            "429 Too Many Requests",
            r#"{"error":{"code":"rate_limited","message":"slow down"}}"#.into(),
            Expect::Failed(UploadFailureClass::Transient, "HTTP 429"),
        ),
        (
            "503 Service Unavailable",
            "".into(),
            Expect::Failed(UploadFailureClass::Transient, "HTTP 503"),
        ),
        (
            "201 Created",
            big,
            Expect::Failed(UploadFailureClass::RecordRejected, ""),
        ),
    ];
    for (status, body, expect) in rows {
        let (addr, seen) = serve_answers(vec![answer(status, &body)]);
        let result = client_for(&format!("http://{addr}/"))
            .upload_adif(RECORD)
            .await;
        let row = format!("{status} {}", &body[..body.len().min(80)]);
        match (expect, result) {
            (Expect::Logged, Ok(outcome)) => assert_eq!(outcome, QsoUploadOutcome::Logged, "{row}"),
            (Expect::Duplicate, Ok(outcome)) => {
                assert_eq!(outcome, QsoUploadOutcome::Duplicate, "{row}")
            }
            (Expect::Failed(class, text), Err(err)) => {
                assert_eq!(err.upload_failure_class(), class, "{row}: {err}");
                assert!(
                    err.upload_failure_text().contains(text),
                    "{row}: {}",
                    err.upload_failure_text()
                );
            }
            (_, other) => panic!("{row}: unexpected {:?}", other.map_err(|e| e.to_string())),
        }
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1, "{row}: one request");
        let request = &seen[0];
        assert!(
            request.starts_with("POST /index.php/api/v2/qso HTTP/1.1\r\n"),
            "{row}: {request}"
        );
        assert_eq!(
            header(request, "authorization"),
            Some(&*format!("Bearer {TOKEN}"))
        );
        assert_eq!(header(request, "content-type"), Some("application/json"));
        assert_eq!(header(request, "accept"), Some("application/json"));
        let json = json_body(request);
        assert_eq!(json["import_type"], "adif");
        assert_eq!(json["station_profile_id"], 1);
        assert_eq!(json["adif"], RECORD);
        assert!(json.get("dryrun").is_none(), "an upload is never a dry run");
    }
}

#[tokio::test]
async fn wavelog_base_url_keeps_its_sub_path_and_refuses_bad_urls() {
    let (addr, seen) = serve_answers(vec![answer(
        "201 Created",
        r#"{"data":{"parsed":1,"imported":1,"skipped":0,"messages":[]}}"#,
    )]);
    let client = client_for(&format!("http://{addr}/wavelog/"));
    assert_eq!(client.endpoint_label(), addr.to_string());
    client.upload_adif(RECORD).await.unwrap();
    assert!(seen.lock().unwrap()[0].starts_with("POST /wavelog/index.php/api/v2/qso HTTP/1.1"));

    assert_eq!(
        client_for("https://log.example.org").endpoint_label(),
        "log.example.org:443"
    );
    for bad in [
        "",
        "ftp://log.example.org",
        "not a url",
        "http://",
        "https://log.example.org/?x=1",
        "https://op:secret@log.example.org",
        "https://op@log.example.org",
    ] {
        let result = WavelogClient::new(bad, TOKEN.into(), 1, reqwest::Client::builder());
        let err = result
            .err()
            .unwrap_or_else(|| panic!("{bad:?} must be refused"));
        assert!(
            matches!(err.kind(), DxErrorInner::Configuration(_)),
            "{bad:?}: {err}"
        );
    }
}

#[tokio::test]
async fn wavelog_redirect_is_never_followed() {
    for status in [
        "301 Moved Permanently",
        "302 Found",
        "307 Temporary Redirect",
        "308 Permanent Redirect",
    ] {
        let second = TcpListener::bind("127.0.0.1:0").unwrap();
        second.set_nonblocking(true).unwrap();
        let target = second.local_addr().unwrap();
        let redirect = format!(
            "HTTP/1.1 {status}\r\nLocation: http://localhost:{}/index.php/api/v2/qso?token={TOKEN}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            target.port()
        );
        let (addr, seen) = serve_answers(vec![redirect]);
        // The caller's builder keeps reqwest's default follow policy.
        let client = WavelogClient::new(
            &format!("http://{addr}"),
            TOKEN.to_string(),
            1,
            reqwest::Client::builder().redirect(reqwest::redirect::Policy::limited(10)),
        )
        .unwrap();
        let err = client.upload_adif(RECORD).await.unwrap_err();
        assert_eq!(
            err.upload_failure_class(),
            UploadFailureClass::LoginRejected,
            "{status}: {err}"
        );
        assert!(
            err.upload_failure_text().contains("redirected"),
            "{status}: {err}"
        );
        assert_error_omits(&err, &[TOKEN]);
        assert_eq!(seen.lock().unwrap().len(), 1);
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(
            second.accept().is_err(),
            "{status}: the redirect target was contacted"
        );

        // The settings probes do not follow it either.
        let (addr, _) = serve_answers(vec![format!(
            "HTTP/1.1 {status}\r\nLocation: http://localhost:{}/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            target.port()
        )]);
        let probe = client_for(&format!("http://{addr}"))
            .token_info()
            .await
            .unwrap_err();
        assert!(
            matches!(
                probe,
                WavelogProbeError::Status {
                    status: 300..=399,
                    code: None
                }
            ),
            "{probe:?}"
        );
        assert!(
            second.accept().is_err(),
            "{status}: probe followed the redirect"
        );
    }
}

#[tokio::test]
async fn wavelog_errors_never_carry_the_token() {
    let token = "wl2_s3cr+t&<x>'q";
    let spellings = form_spellings(token);
    let echo = spellings.join(" | ");
    let bodies: Vec<(&str, String)> = vec![
        (
            "400 Bad Request",
            format!(r#"{{"error":{{"code":"validation_error","message":"bad {}"}}}}"#, echo.replace('"', "\\\"")),
        ),
        ("401 Unauthorized", format!("token {echo} is not valid")),
        ("500 Internal Server Error", format!("<pre>{echo}</pre>")),
        (
            "201 Created",
            serde_json::json!({"data":{"parsed":1,"imported":0,"skipped":0,"messages":[echo.clone()]}})
                .to_string(),
        ),
        ("200 OK", format!("<html>{echo}</html>")),
        ("302 Found", String::new()),
    ];
    for (status, body) in bodies {
        let raw = if status.starts_with("302") {
            format!(
                "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/?t={token}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
        } else {
            answer(status, &body)
        };
        let (addr, _) = serve_answers(vec![raw]);
        let client = WavelogClient::new(
            &format!("http://{addr}"),
            token.to_string(),
            1,
            reqwest::Client::builder(),
        )
        .unwrap();
        let err = client.upload_adif(RECORD).await.unwrap_err();
        let refs: Vec<&str> = spellings.iter().map(String::as_str).collect();
        assert_error_omits(&err, &refs);
        let text = err.upload_failure_text();
        for spelling in &refs {
            assert!(!text.contains(spelling), "{status}: {text}");
        }
    }
    // A connection failure names neither the URL nor the token.
    let addr = closed_port();
    let err = WavelogClient::new(
        &format!("http://{addr}"),
        token.to_string(),
        1,
        reqwest::Client::builder(),
    )
    .unwrap()
    .upload_adif(RECORD)
    .await
    .unwrap_err();
    assert_eq!(err.upload_failure_class(), UploadFailureClass::Transient);
    assert_error_omits(&err, &[token]);
}

#[tokio::test]
async fn wavelog_token_info_and_dry_run() {
    let (addr, seen) = serve_answers(vec![
        answer(
            "200 OK",
            r#"{"data":{"scopes":["qso:read","qso:write"],"expires_at":"2027-06-30 12:00:00"}}"#,
        ),
        answer(
            "200 OK",
            r#"{"data":{"scopes":["qso:read"],"expires_at":null}}"#,
        ),
        answer("200 OK", r#"{"data":{"dryrun":true,"parsed":1}}"#),
        answer(
            "201 Created",
            r#"{"data":{"parsed":1,"imported":1,"skipped":0,"messages":[]}}"#,
        ),
        answer(
            "401 Unauthorized",
            r#"{"error":{"code":"invalid_token","message":"nope"}}"#,
        ),
        answer("200 OK", "<html>login</html>"),
        answer(
            "403 Forbidden",
            r#"{"error":{"code":"forbidden","message":"station profile"}}"#,
        ),
    ]);
    let client = client_for(&format!("http://{addr}"));
    let info = client.token_info().await.unwrap();
    assert_eq!(info.scopes, vec!["qso:read", "qso:write"]);
    assert_eq!(info.expires_at.as_deref(), Some("2027-06-30 12:00:00"));
    let info = client.token_info().await.unwrap();
    assert_eq!(info.scopes, vec!["qso:read"]);
    assert_eq!(info.expires_at, None);
    assert_eq!(
        client.dry_run(RECORD).await.unwrap(),
        WavelogDryRun::Parsed(1)
    );
    assert_eq!(
        client.dry_run(RECORD).await.unwrap(),
        WavelogDryRun::Imported
    );
    assert_eq!(
        client.token_info().await.unwrap_err(),
        WavelogProbeError::Status {
            status: 401,
            code: Some("invalid_token".into())
        }
    );
    assert!(matches!(
        client.token_info().await.unwrap_err(),
        WavelogProbeError::Unrecognised(_)
    ));
    assert_eq!(
        client.dry_run(RECORD).await.unwrap_err(),
        WavelogProbeError::Status {
            status: 403,
            code: Some("forbidden".into())
        }
    );

    let seen = seen.lock().unwrap().clone();
    assert!(seen[0].starts_with("GET /index.php/api/v2/token HTTP/1.1"));
    assert_eq!(
        header(&seen[0], "authorization"),
        Some(&*format!("Bearer {TOKEN}"))
    );
    for request in [&seen[2], &seen[3], &seen[6]] {
        assert!(request.starts_with("POST /index.php/api/v2/qso HTTP/1.1"));
        let json = json_body(request);
        assert_eq!(json["dryrun"], true);
        assert_eq!(json["import_type"], "adif");
        assert_eq!(json["station_profile_id"], 1);
        assert_eq!(json["adif"], RECORD);
    }

    let unreachable = client_for(&format!("http://{}", closed_port()))
        .token_info()
        .await
        .unwrap_err();
    assert_eq!(
        unreachable,
        WavelogProbeError::Unreachable("connection failed".into())
    );
}
