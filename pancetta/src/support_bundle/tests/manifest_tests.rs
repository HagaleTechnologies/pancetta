//! The manifest lists every other member with its size and says why the
//! config or the logs were left out (PAN-568).

use super::*;
use std::path::Path;

fn request_with(
    data_dir: &Path,
    effective: Result<(Config, pancetta_config::LoadReport), pancetta_config::ConfigError>,
) -> Request {
    Request {
        data_dir: data_dir.to_path_buf(),
        config_override: None,
        effective,
        home: None,
        now: SystemTime::now(),
        version_line: "0.9.6 (test)".into(),
        max_total_bytes: MAX_TOTAL_BYTES,
        max_log_age: MAX_LOG_AGE,
    }
}

fn manifest_of(bundle: &Bundle) -> serde_json::Value {
    let member = bundle
        .members
        .iter()
        .find(|member| member.name == "manifest.json")
        .expect("manifest member");
    serde_json::from_str(&member.contents).expect("manifest parses as JSON")
}

#[test]
fn manifest_lists_every_other_member_with_its_size() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("pancetta.toml");
    std::fs::write(&config_path, "[station]\ncallsign = \"K1ABC\"\n").unwrap();
    let effective = Config::load_from_file_with_report(&config_path);
    let bundle = collect(&request_with(dir.path(), effective));

    let manifest = manifest_of(&bundle);
    assert_eq!(manifest["format"], 1);
    assert_eq!(manifest["config"]["status"], "included");
    assert_eq!(manifest["doctor"]["mode"], "offline");
    assert_eq!(manifest["doctor"]["rigctld_contacted"], false);
    assert_eq!(manifest["redaction"]["marker"], "<redacted>");

    // `files` names every member except the manifest itself, each with its
    // exact byte size.
    let listed: Vec<(&str, usize)> = manifest["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            (
                entry["name"].as_str().unwrap(),
                entry["bytes"].as_u64().unwrap() as usize,
            )
        })
        .collect();
    let member_names: Vec<&str> = bundle
        .members
        .iter()
        .filter(|member| member.name != "manifest.json")
        .map(|member| member.name.as_str())
        .collect();
    assert_eq!(
        listed.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
        member_names
    );
    for member in &bundle.members {
        if member.name == "manifest.json" {
            continue;
        }
        let entry = listed
            .iter()
            .find(|(name, _)| *name == member.name)
            .expect("member listed");
        assert_eq!(entry.1, member.contents.len(), "size of {}", member.name);
    }
}

#[test]
fn structured_members_parse_after_redacting_scalar_values() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("pancetta.toml");
    std::fs::write(
        &config,
        r#"[rig.interface]
enabled = false
[network.clublog]
password = "1"
api_key = "3"
[network.custom_services.test]
name = "test"
url = "https://example.test"
service_type = "rest"
enabled = false
headers = {}
[network.custom_services.test.parameters]
flag = false
"#,
    )
    .unwrap();
    let effective = Config::load_from_file_with_report(&config).unwrap();
    let mut request = request_with(dir.path(), Ok(effective));
    request.config_override = Some(config);
    let bundle = collect(&request);
    let contents = |name| {
        &bundle
            .members
            .iter()
            .find(|member| member.name == name)
            .unwrap()
            .contents
    };

    let doctor: serde_json::Value = serde_json::from_str(contents("doctor.json")).unwrap();
    assert_eq!(doctor["exit_code"], "<redacted>");
    let manifest = manifest_of(&bundle);
    assert_eq!(manifest["format"], "<redacted>");
    assert_eq!(manifest["doctor"]["rigctld_contacted"], "<redacted>");
    let config: toml::Table = toml::from_str(contents("config.toml")).unwrap();
    assert_eq!(
        config["rig"]["interface"]["enabled"].as_str(),
        Some("<redacted>")
    );
}

#[test]
fn json_nulls_in_custom_parameters_do_not_drop_the_config() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = Config::default();
    let service: pancetta_config::network::CustomServiceConfig = serde_json::from_value(
        serde_json::json!({
            "name": "test", "url": "https://example.test", "service_type": "rest",
            "auth": null, "headers": {}, "enabled": false,
            "parameters": {"gone": null, "list": [null, "kept-1"], "map": {"x": null, "y": "kept-2"}}
        }),
    )
    .unwrap();
    config
        .network
        .custom_services
        .insert("test".into(), service);
    let (_, report) = {
        let path = dir.path().join("pancetta.toml");
        std::fs::write(&path, "[rig.interface]\nenabled = false\n").unwrap();
        Config::load_from_file_with_report(&path).unwrap()
    };
    let bundle = collect(&request_with(dir.path(), Ok((config, report))));

    assert_eq!(manifest_of(&bundle)["config"]["status"], "included");
    let text = &bundle
        .members
        .iter()
        .find(|member| member.name == "config.toml")
        .expect("config.toml is in the bundle")
        .contents;
    let parsed: toml::Table = toml::from_str(text).unwrap();
    let parameters = &parsed["network"]["custom_services"]["test"]["parameters"];
    assert!(parameters.get("gone").is_none());
    assert_eq!(parameters["list"].as_array().unwrap().len(), 1);
    assert!(parameters["map"].get("x").is_none());
}

#[test]
fn unparsed_config_omits_config_and_logs_and_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let broken = dir.path().join("broken.toml");
    std::fs::write(
        &broken,
        "[station]\ncallsign = \"K1ABC\"\n\n\npassword = \"hunter2-test\n",
    )
    .unwrap();
    let logs = dir.path().join("logs");
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(logs.join("pancetta.log"), "a line with hunter2-test\n").unwrap();
    let effective = Err(pancetta_config::ConfigError::FileLoad {
        path: broken.clone(),
        reason: Box::new(Config::load_from_file(&broken).unwrap_err()),
    });
    let bundle = collect(&request_with(dir.path(), effective));

    let manifest = manifest_of(&bundle);
    assert_eq!(manifest["config"]["status"], "unparsed");
    let note = manifest["config"]["note"].as_str().unwrap();
    assert!(
        note.contains("could not be parsed (TOML, line 5)"),
        "note: {note}"
    );
    assert!(!note.contains("hunter2-test"));

    let omitted: Vec<&str> = manifest["omitted"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["name"].as_str().unwrap())
        .collect();
    assert!(omitted.contains(&"config.toml"), "omitted: {omitted:?}");
    assert!(omitted.iter().any(|name| name.contains("pancetta.log")));

    // No config text and no logs: the secrets in a file that does not parse
    // cannot be read, so logs that may hold them are left out.
    assert!(!bundle
        .members
        .iter()
        .any(|member| member.name == "config.toml"));
    assert!(!bundle.members.iter().any(|member| member.is_log));
    let whole: String = bundle
        .members
        .iter()
        .map(|member| member.contents.as_str())
        .collect();
    assert!(!whole.contains("hunter2-test"));
}

#[test]
fn missing_config_is_not_found_without_config_toml() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = collect(&request_with(
        dir.path(),
        Ok((Config::default(), pancetta_config::LoadReport::default())),
    ));
    let manifest = manifest_of(&bundle);
    assert_eq!(manifest["config"]["status"], "not_found");
    assert!(!bundle
        .members
        .iter()
        .any(|member| member.name == "config.toml"));
    // The doctor report is still there, with the offline verdict.
    assert!(bundle
        .members
        .iter()
        .any(|member| member.name == "doctor.json"));
}
