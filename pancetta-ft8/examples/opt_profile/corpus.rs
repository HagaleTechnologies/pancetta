//! PAN-582: corpus discovery and window geometry for the local
//! `opt_profile` collector. Recursive sorted WAV walk (the PAN-313
//! precedent), sha256 identity, and the recorded/production/N window.

use std::path::{Path, PathBuf};

use pancetta_ft8::Protocol;

use super::args::{production_window_samples, WindowSpec};

/// Default corpus: the 13 in-repo fixture WAVs under
/// `tests/fixtures/wav/` (never `assets/demo-wav/`, which duplicates
/// five of them byte for byte).
pub fn default_corpus_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/wav")
}

/// One discovered recording.
#[derive(Debug, Clone)]
pub struct Recording {
    /// Path relative to the corpus root, slash-separated.
    pub rel_path: String,
    /// All samples in the file, as f32.
    pub samples: Vec<f32>,
    /// sha256 of the raw file bytes.
    pub sha256: String,
}

/// Walk `root` recursively and return every `.wav` in sorted
/// relative-path order.
pub fn discover(root: &Path) -> Vec<(String, PathBuf)> {
    fn walk(dir: &Path, root: &Path, out: &mut Vec<(String, PathBuf)>) {
        let entries = match std::fs::read_dir(dir) {
            Ok(e) => e,
            Err(_) => return,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, root, out);
            } else if path.extension().and_then(|e| e.to_str()) == Some("wav") {
                let rel = path
                    .strip_prefix(root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((rel, path));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Load and validate one WAV: 12 kHz mono, 16-bit int or 32-bit float.
/// Every failure names the file.
pub fn load_wav(path: &Path) -> Result<Vec<f32>, String> {
    let display = path.display();
    let reader =
        hound::WavReader::open(path).map_err(|e| format!("{display}: cannot open WAV: {e}"))?;
    let spec = reader.spec();
    if spec.channels != 1 {
        return Err(format!(
            "{display}: expected mono (channels={}); the gate decodes 12 kHz mono recordings",
            spec.channels
        ));
    }
    if spec.sample_rate != pancetta_ft8::SAMPLE_RATE {
        return Err(format!(
            "{display}: expected {} Hz (got {}); the gate decodes 12 kHz mono recordings",
            pancetta_ft8::SAMPLE_RATE,
            spec.sample_rate
        ));
    }
    match (spec.sample_format, spec.bits_per_sample) {
        (hound::SampleFormat::Int, 16) => Ok(reader
            .into_samples::<i16>()
            .map(|s| {
                s.map(|v| v as f32 / 32768.0)
                    .map_err(|e| format!("{display}: bad sample: {e}"))
            })
            .collect::<Result<Vec<f32>, String>>()?),
        (hound::SampleFormat::Float, 32) => Ok(reader
            .into_samples::<f32>()
            .map(|s| s.map_err(|e| format!("{display}: bad sample: {e}")))
            .collect::<Result<Vec<f32>, String>>()?),
        (format, bits) => Err(format!(
            "{display}: expected 16-bit int or 32-bit float samples (got {format:?} {bits} bits)"
        )),
    }
}

/// Load the whole corpus, in sorted relative-path order.
pub fn load_corpus(root: &Path) -> Result<Vec<Recording>, String> {
    let found = discover(root);
    if found.is_empty() {
        return Err(format!(
            "no .wav recordings under {}; pass a directory of 12 kHz mono recordings",
            root.display()
        ));
    }
    let mut out = Vec::with_capacity(found.len());
    for (rel_path, path) in found {
        let bytes = std::fs::read(&path)
            .map_err(|e| format!("{}: cannot read file: {e}", path.display()))?;
        let samples = load_wav(&path)?;
        out.push(Recording {
            rel_path,
            samples,
            sha256: sha256_hex(&bytes),
        });
    }
    Ok(out)
}

/// How many samples of one recording the window pass decodes. Every
/// mode truncates, never pads: a recording shorter than the requested
/// window is decoded whole.
pub fn decoded_samples(spec: WindowSpec, protocol: Protocol, file_samples: usize) -> usize {
    let target = match spec {
        WindowSpec::Recorded => file_samples,
        WindowSpec::Production => production_window_samples(protocol),
        WindowSpec::Samples(n) => n,
    };
    file_samples.min(target)
}

#[cfg(test)]
#[path = "tests/corpus_tests.rs"]
mod corpus_tests;
