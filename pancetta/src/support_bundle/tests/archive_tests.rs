//! Archive format and failure cleanup (PAN-568).

use super::*;
use std::path::Path;

fn request_for(data_dir: &Path) -> Request {
    Request {
        data_dir: data_dir.to_path_buf(),
        config_override: None,
        effective: Ok((Config::default(), pancetta_config::LoadReport::default())),
        home: None,
        now: SystemTime::now(),
        version_line: "0.9.6 (test)".into(),
        max_total_bytes: MAX_TOTAL_BYTES,
        max_log_age: MAX_LOG_AGE,
    }
}

#[test]
fn gzip_and_tar_headers_carry_nothing_personal() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = collect(&request_for(dir.path()));
    let path = dir.path().join("out.tar.gz");
    write(&path, &bundle).expect("bundle writes");

    let bytes = std::fs::read(&path).unwrap();
    // gzip magic, deflate, no FNAME flag, mtime 0.
    assert_eq!(&bytes[0..3], &[0x1f, 0x8b, 0x08]);
    assert_eq!(
        bytes[3] & 0x08,
        0,
        "FNAME flag set: the header carries a name"
    );
    let mtime = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    assert_eq!(mtime, 0, "gzip mtime should be 0");

    let reader = flate2::read::GzDecoder::new(&bytes[..]);
    let mut archive = tar::Archive::new(reader);
    let mut count = 0;
    for entry in archive.entries().unwrap() {
        let entry = entry.unwrap();
        let header = entry.header();
        assert_eq!(header.entry_type(), tar::EntryType::Regular);
        assert_eq!(header.mode().unwrap(), 0o600);
        assert_eq!(header.uid().unwrap(), 0);
        assert_eq!(header.gid().unwrap(), 0);
        assert_eq!(header.mtime().unwrap(), bundle.created_unix);
        assert_eq!(header.username().unwrap(), Some(""));
        assert_eq!(header.groupname().unwrap(), Some(""));
        count += 1;
    }
    assert_eq!(count, bundle.members.len());
}

#[test]
fn failed_write_removes_only_the_file_it_created() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = collect(&request_for(dir.path()));

    // A write that fails after the file was created: the file is removed.
    let created = dir.path().join("created.tar.gz");
    let result = write_with(&created, &bundle, |_| Err(std::io::Error::other("boom")));
    assert!(result.is_err());
    assert!(!created.exists(), "a failed write must not leave the file");

    // A file that existed before is never removed.
    let existing = dir.path().join("existing.tar.gz");
    std::fs::write(&existing, b"keep me").unwrap();
    let result = write_with(&existing, &bundle, |builder| {
        write_members(builder, &bundle)
    });
    assert!(result.is_err());
    assert_eq!(std::fs::read(&existing).unwrap(), b"keep me");
    assert!(result.unwrap_err().to_string().contains("already exists"));
}
