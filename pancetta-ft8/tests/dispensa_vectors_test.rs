// Reconstructed on 2026-12-06 from the DSP-10 baseline decoder output in PAN-531 research.
// Source: dispensa contracts/decoder/ftx-cycle.vectors.v1.json (Q-0092, DSP-10).
// Upstream bytes were inaccessible; expectations use pancetta 7f8078b and ft8_lib 9fec6ca.
use pancetta_ft8::{decode_cycle, ft8lib_is_available, Protocol};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const DEFAULT_VECTORS: &str = include_str!("fixtures/dispensa/ftx-cycle.vectors.v1.json");

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn f(v: &Value, key: &str) -> f64 {
    v[key]
        .as_f64()
        .unwrap_or_else(|| panic!("vector field `{key}` is not a number: {v}"))
}

/// What `every_dispensa_vector_decodes_as_listed` checks on this host (PAN-543).
/// The expectations come from rustfft's AVX planner and glibc 2.39's libm
/// (Ubuntu 24.04). Another FFT backend or another libm can move an SNR past
/// the 1 dB tolerance with no decoder change.
#[derive(Debug, PartialEq, Eq)]
enum Replay {
    /// Decode every recording and compare every listed decode.
    Compare,
    /// Check the JSON and WAV hashes only: this host is not the reference environment.
    HashesOnly,
    /// `PANCETTA_REQUIRE_DISPENSA_AVX=1` and this host is not the reference environment: fail.
    MissingReference,
}

fn replay_on_this_host(require_reference: bool, reference_host: bool) -> Replay {
    match (reference_host, require_reference) {
        (true, _) => Replay::Compare,
        (false, false) => Replay::HashesOnly,
        (false, true) => Replay::MissingReference,
    }
}

/// glibc release whose libm produced the listed values (Ubuntu 24.04).
/// The same test binary run against Ubuntu 26.04's glibc 2.43 moves
/// `CQ RT4S LO36` in `jtdx/190227_155815.wav` by 2.4 dB (PAN-531).
const REFERENCE_GLIBC: &str = "2.39";

/// The C library version this process runs on, or `None` off glibc.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn glibc_version() -> Option<String> {
    unsafe extern "C" {
        fn gnu_get_libc_version() -> *const std::ffi::c_char;
    }
    // SAFETY: `gnu_get_libc_version` takes no arguments, has no
    // preconditions and returns glibc's static version string.
    let version = unsafe { gnu_get_libc_version() };
    if version.is_null() {
        return None;
    }
    // SAFETY: a non-null result points to a NUL-terminated string that glibc
    // keeps for the life of the process.
    let version = unsafe { std::ffi::CStr::from_ptr(version) };
    Some(version.to_string_lossy().into_owned())
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn glibc_version() -> Option<String> {
    None
}

#[test]
fn replay_compares_decodes_only_in_the_reference_environment() {
    assert_eq!(replay_on_this_host(false, true), Replay::Compare);
    assert_eq!(replay_on_this_host(true, true), Replay::Compare);
    assert_eq!(replay_on_this_host(false, false), Replay::HashesOnly);
    assert_eq!(replay_on_this_host(true, false), Replay::MissingReference);
}

#[test]
fn ft8_lib_is_linked() {
    assert!(
        ft8lib_is_available(),
        "the C reference decoder is not linked; the vectors cannot be checked (submodule missing?)"
    );
}

#[test]
fn every_dispensa_vector_decodes_as_listed() {
    assert!(
        ft8lib_is_available(),
        "the C reference decoder is not linked"
    );
    // PAN-543: FftPlanner tries its AVX planner first. Use the same
    // constructor to check both the build and the runtime CPU features.
    let avx_available = rustfft::FftPlannerAvx::<f64>::new().is_ok();
    let glibc = glibc_version();
    let reference_host = avx_available && glibc.as_deref() == Some(REFERENCE_GLIBC);
    let require_reference =
        std::env::var_os("PANCETTA_REQUIRE_DISPENSA_AVX").is_some_and(|value| value == "1");
    let replay = replay_on_this_host(require_reference, reference_host);
    assert_ne!(
        replay,
        Replay::MissingReference,
        "dispensa release replay requires the reference environment: rustfft's AVX planner \
         (x86-64 with AVX and FMA) and glibc {REFERENCE_GLIBC} (Ubuntu 24.04); this host has \
         AVX planner {avx_available}, glibc {glibc:?}"
    );
    let json = DEFAULT_VECTORS;
    let root: Value = serde_json::from_str(json).expect("vectors file is valid JSON");
    assert_eq!(root["contract"], "ftx-cycle.v1");
    let tol = &root["tolerances"];
    let (tol_hz, tol_s, tol_db) = (
        f(tol, "frequencyOffsetHz"),
        f(tol, "timeOffsetS"),
        f(tol, "snrDb"),
    );
    assert_eq!((tol_hz, tol_s, tol_db), (0.5, 0.15, 1.0));
    let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf();

    let mut problems: Vec<String> = Vec::new();
    let vectors = root["vectors"].as_array().expect("vectors array");
    assert_eq!(vectors.len(), 4, "expected four FT8 recordings");
    let mut seen = std::collections::BTreeSet::new();
    let mut checked = 0usize;
    for vector in vectors {
        let fixture = vector["fixture"].as_str().expect("fixture path");
        assert!(seen.insert(fixture), "duplicate fixture {fixture}");
        assert!(
            fixture.starts_with("pancetta-ft8/tests/fixtures/wav/"),
            "unexpected fixture {fixture}"
        );
        assert_eq!(
            vector["protocol"], "FT8",
            "{fixture}: only FT8 vectors in v1"
        );
        let want = vector["decodes"].as_array().expect("decodes array");
        assert_eq!(
            vector["decodeCount"].as_u64().unwrap() as usize,
            want.len(),
            "{fixture}: decodeCount disagrees with decodes"
        );
        checked += want.len();
        let wav = repo_root.join(fixture);
        let bytes = std::fs::read(&wav).unwrap_or_else(|e| panic!("{fixture}: {e}"));
        let sha = hex(&Sha256::digest(&bytes));
        if sha != vector["sha256"].as_str().unwrap() {
            problems.push(format!(
                "{fixture}: sha256 {sha} != listed {}",
                vector["sha256"]
            ));
            continue;
        }
        let reader = hound::WavReader::open(&wav).unwrap();
        let spec = reader.spec();
        assert_eq!(
            (spec.channels, spec.sample_rate, spec.bits_per_sample),
            (1, 12_000, 16),
            "{fixture}: WAV format"
        );
        assert_eq!(
            spec.sample_format,
            hound::SampleFormat::Int,
            "{fixture}: WAV format"
        );
        if replay == Replay::HashesOnly {
            continue;
        }
        let samples: Vec<f32> = reader
            .into_samples::<i16>()
            .map(|s| s.unwrap() as f32 / 32768.0)
            .collect();
        // `decode_cycle` builds a fresh CycleDecoder per call.
        let got = decode_cycle(&samples, Protocol::Ft8).expect("decode_cycle");

        let mut by_text: BTreeMap<&str, Vec<_>> = BTreeMap::new();
        for d in &got {
            by_text.entry(d.text.as_str()).or_default().push(d);
        }
        for w in want {
            let text = w["text"].as_str().unwrap();
            match by_text.remove(text) {
                None => problems.push(format!("{fixture}: missing decode {text:?}")),
                Some(hits) if hits.len() != 1 => {
                    problems.push(format!("{fixture}: {text:?} appeared {} times", hits.len()))
                }
                Some(hits) => {
                    let g = hits[0];
                    let (df, dt, ds) = (
                        (g.frequency_offset - f(w, "frequencyOffsetHz")).abs(),
                        (g.time_offset - f(w, "timeOffsetS")).abs(),
                        (g.snr_db as f64 - f(w, "snrDb")).abs(),
                    );
                    if !df.is_finite()
                        || !dt.is_finite()
                        || !ds.is_finite()
                        || df > tol_hz
                        || dt > tol_s
                        || ds > tol_db
                    {
                        problems.push(format!(
                            "{fixture}: {text:?} off by {df:.3} Hz / {dt:.3} s / {ds:.1} dB \
                             (tolerance {tol_hz} / {tol_s} / {tol_db})"
                        ));
                    }
                }
            }
        }
        for extra in by_text.keys() {
            problems.push(format!("{fixture}: unlisted decode {extra:?}"));
        }
    }
    let expected_fixtures = [
        "pancetta-ft8/tests/fixtures/wav/wsjt/181201_180245.wav",
        "pancetta-ft8/tests/fixtures/wav/wsjt/210703_133430.wav",
        "pancetta-ft8/tests/fixtures/wav/jtdx/190227_155815.wav",
        "pancetta-ft8/tests/fixtures/wav/generated/ft8_cq.wav",
    ];
    assert_eq!(
        seen,
        expected_fixtures.into_iter().collect(),
        "FT8 fixture inventory changed"
    );
    assert_eq!(checked, 44, "expected 44 listed decodes");
    assert!(
        problems.is_empty(),
        "{} of {checked} listed decodes do not conform (rustfft AVX available: {avx_available}, \
         glibc: {glibc:?}):\n  {}",
        problems.len(),
        problems.join("\n  ")
    );
    if replay == Replay::HashesOnly {
        eprintln!(
            "checked {} fixture hashes; skipped comparing {checked} listed decodes: they come \
             from rustfft's AVX planner (x86-64 with AVX and FMA) and glibc {REFERENCE_GLIBC}, \
             and this host has AVX planner {avx_available}, glibc {glibc:?}. \
             PANCETTA_REQUIRE_DISPENSA_AVX=1 makes this a failure (PAN-543)",
            vectors.len()
        );
        return;
    }
    eprintln!(
        "checked {checked} listed decodes across {} fixtures (rustfft AVX available: \
         {avx_available}, glibc: {glibc:?})",
        vectors.len()
    );
}
