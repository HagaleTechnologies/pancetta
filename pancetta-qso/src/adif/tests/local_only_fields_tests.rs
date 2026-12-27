use super::*;

fn imported(processor: &AdifProcessor, suffix: &str) -> QsoMetadata {
    let record = format!(
        "<CALL:6>DL1ABC<QSO_DATE:8>20261201<TIME_ON:6>120000<FREQ:6>14.074<MODE:3>FT8{suffix}<EOR>"
    );
    let parsed = processor.parse_bytes(record.as_bytes());
    processor.adif_to_qso(
        &processor
            .record_to_qso(parsed.records[0].as_ref().unwrap())
            .unwrap(),
    )
}

#[test]
fn pan576_import_reads_initiation_from_the_mark() {
    let p = AdifProcessor::new();
    for (suffix, expected, value) in [
        (
            "<APP_PANCETTA_AUTO:4>true",
            CallInitiation::Auto,
            Some("true"),
        ),
        (
            "<app_pancetta_auto:4>TRUE",
            CallInitiation::Auto,
            Some("TRUE"),
        ),
        ("", CallInitiation::Manual, None),
        ("<APP_PANCETTA_AUTO:1>Y", CallInitiation::Manual, Some("Y")),
    ] {
        let metadata = imported(&p, suffix);
        assert_eq!(metadata.initiated_by, expected);
        assert_eq!(
            metadata
                .tags
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(APP_PANCETTA_AUTO))
                .map(|(_, v)| v.as_str()),
            value
        );
    }
}

#[test]
fn pan576_shared_render_drops_only_the_mark() {
    let p = AdifProcessor::new();
    let mut metadata = imported(&p, "");
    metadata.hound = true;
    metadata
        .tags
        .insert("APP_PANCETTA_CONTEST_RULES".into(), "x".into());
    metadata
        .adif_field_types
        .insert(APP_PANCETTA_AUTO.into(), "S".into());
    for key in [APP_PANCETTA_AUTO, "app_pancetta_auto"] {
        metadata.tags.insert(key.into(), "true".into());
        let local = p.qso_to_adif(&metadata, None);
        assert!(p
            .generate_record(&local)
            .unwrap()
            .contains("<APP_PANCETTA_AUTO:4"));
        let shared = p.qso_to_shared_adif(&metadata, None);
        assert!(!shared
            .additional_fields
            .keys()
            .any(|k| k.eq_ignore_ascii_case(APP_PANCETTA_AUTO)));
        assert!(!shared
            .field_types
            .keys()
            .any(|k| k.eq_ignore_ascii_case(APP_PANCETTA_AUTO)));
        assert_eq!(
            shared
                .additional_fields
                .get("APP_PANCETTA_CONTEST_RULES")
                .map(String::as_str),
            Some("x")
        );
        assert_eq!(
            shared
                .additional_fields
                .get("APP_PANCETTA_HOUND")
                .map(String::as_str),
            Some("true")
        );
        metadata.tags.remove(key);
    }
}

#[test]
fn pan576_shared_render_is_identical_without_the_mark() {
    let p = AdifProcessor::new();
    // Plain, Hound, and contest-tagged metadata, none of them marked.
    for (hound, contest_tag) in [(false, false), (true, false), (false, true)] {
        let mut metadata = imported(&p, "");
        metadata.hound = hound;
        if contest_tag {
            metadata
                .tags
                .insert("APP_PANCETTA_CONTEST_RULES".into(), "x".into());
        }
        // Each render builds fresh HashMaps, so field order differs between
        // two calls: compare the byte length and the parsed field maps
        // (name, value and data type), not the raw strings.
        let local = p.qso_to_adif(&metadata, None);
        let shared = p.qso_to_shared_adif(&metadata, None);
        let local_record = p.generate_record(&local).unwrap();
        let shared_record = p.generate_record(&shared).unwrap();
        assert_eq!(local_record.len(), shared_record.len());
        let local_parsed = p.parse_bytes(local_record.as_bytes());
        let shared_parsed = p.parse_bytes(shared_record.as_bytes());
        let local_fields = &local_parsed.records[0].as_ref().unwrap().fields;
        let shared_fields = &shared_parsed.records[0].as_ref().unwrap().fields;
        assert_eq!(local_fields.len(), shared_fields.len());
        for (name, field) in local_fields {
            let other = &shared_fields[name];
            assert_eq!(
                (&field.value, &field.data_type),
                (&other.value, &other.data_type)
            );
        }
    }
}
