#[cfg(unix)]
mod unix {
    use super::super::*;
    use std::os::unix::fs::PermissionsExt;

    fn setup() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let wav = dir.path().join("x.wav");
        std::fs::write(&wav, b"wav").unwrap();
        let jt9 = dir.path().join("jt9");
        let fixture = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../scripts/tests/fixtures/live_recall/000000_000001.jt9.txt"
        );
        std::fs::write(&jt9, format!("#!/bin/sh\ncat '{fixture}'\n")).unwrap();
        let mut p = std::fs::metadata(&jt9).unwrap().permissions();
        p.set_mode(0o755);
        std::fs::set_permissions(&jt9, p).unwrap();
        (dir, wav, jt9)
    }
    fn cache_path_for(dir: &Path, wav: &Path) -> PathBuf {
        cache_path(dir, Mode::Ft8, &sha256_file(wav).unwrap())
    }
    #[test]
    fn writes_messages_without_tokens_and_annotations_in_their_own_field() {
        let (dir, wav, jt9) = setup();
        process_wav(dir.path(), Mode::Ft8, &wav, &jt9, false).unwrap();
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(cache_path_for(dir.path(), &wav)).unwrap())
                .unwrap();
        let cache: BaselineCache = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(cache.schema_version, 2);
        assert_eq!(cache.decodes.len(), 5);
        assert_eq!(cache.decodes[0].message, "CQ KB8CR EM79");
        assert_eq!(cache.decodes[0].annotations, ["?", "a1"]);
        assert_eq!(cache.decodes[2].message, "CQ KV4AJ EM87");
        assert!(value["decodes"][2].get("annotations").is_none());
    }
    #[test]
    fn rebuilds_a_schema_1_cache_without_force() {
        let (dir, wav, jt9) = setup();
        let path = cache_path_for(dir.path(), &wav);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"schema_version":1,"wav_path":"x.wav","wav_sha256":"x","decoder_identity":"jt9","decodes":[{"message":"CQ KB8CR EM79 ? a1","freq_hz":500,"dt_s":0.2,"snr_db":-21}],"elapsed_seconds":0}"#).unwrap();
        process_wav(dir.path(), Mode::Ft8, &wav, &jt9, false).unwrap();
        let cache: BaselineCache = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(cache.schema_version, 2);
        assert_eq!(cache.decodes[0].message, "CQ KB8CR EM79");
    }
    #[test]
    fn keeps_a_current_cache_without_force() {
        let (dir, wav, jt9) = setup();
        let path = cache_path_for(dir.path(), &wav);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let sentinel = r#"{"schema_version":2,"wav_path":"x.wav","wav_sha256":"x","decoder_identity":"jt9","decodes":[],"elapsed_seconds":0}"#;
        std::fs::write(&path, sentinel).unwrap();
        process_wav(dir.path(), Mode::Ft8, &wav, &jt9, false).unwrap();
        assert_eq!(std::fs::read_to_string(path).unwrap(), sentinel);
    }
}
