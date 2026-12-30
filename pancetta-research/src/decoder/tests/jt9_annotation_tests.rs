#[cfg(unix)]
mod unix {
    use super::super::*;
    use std::os::unix::fs::PermissionsExt;
    #[test]
    fn jt9_decoder_drops_annotation_tokens_from_messages() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("jt9");
        std::fs::write(&script, "#!/bin/sh\nprintf '%s\\n' '000001 -21  0.2  500 ~  CQ KB8CR EM79                       ? a1' '000001 -21  0.2 1600 ~  CQ KV4AJ EM87' '<DecodeFinished>   0   2        0'\n").unwrap();
        let mut p = std::fs::metadata(&script).unwrap().permissions();
        p.set_mode(0o755);
        std::fs::set_permissions(&script, p).unwrap();
        let decoder = Jt9Decoder::default().with_executable_path(script);
        let out = decoder.decode_one_file(&dir.path().join("x.wav")).unwrap();
        assert_eq!(
            out.iter().map(|d| d.message.as_str()).collect::<Vec<_>>(),
            ["CQ KB8CR EM79", "CQ KV4AJ EM87"]
        );
    }
}
