//! PAN-582: programmatic guarantee that no GitHub Actions workflow runs
//! the local decoder cost gate. The gate is local-only tooling, like the
//! research harness (whose guard lives at
//! `pancetta-research/tests/ci_guard.rs`): CI may compile the example
//! (the `--examples` and `--all-targets` lanes do), but never run it or
//! its Python runner. PAN-533's live-air recall tool
//! (`scripts/live_recall.py`) is local-only too.

use std::fs;
use std::path::Path;

const FORBIDDEN: [&str; 4] = ["opt_gate", "opt_profile", "decode-counters", "live_recall"];

#[test]
fn no_workflow_runs_the_decoder_cost_gate() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crate dir has a parent (the workspace root)")
        .to_path_buf();
    let workflows = workspace.join(".github/workflows");
    if !workflows.exists() {
        // No workflows directory; nothing to guard.
        return;
    }
    let mut offenders: Vec<String> = Vec::new();
    let mut files: Vec<_> = walk(&workflows);
    files.sort();
    for file in files {
        let text = fs::read_to_string(&file).unwrap_or_default();
        for needle in FORBIDDEN {
            if text.contains(needle) {
                offenders.push(format!("{} mentions {}", file.display(), needle));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "the decoder cost gate is local-only, never CI: {}",
        offenders.join("; ")
    );
}

fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return out,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else {
            out.push(path);
        }
    }
    out
}
