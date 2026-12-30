use crate::decoder::{BudgetAnchor, WindowTiming};
use crate::Mode;
use pancetta_core::time::UtcTimestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

/// Top-level scorecard JSON document. See spec section "Eval binary —
/// Scorecard JSON shape".
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Scorecard {
    pub schema_version: u32,
    pub generated_at: UtcTimestamp,
    pub mode: Mode,
    pub git: GitInfo,
    pub build: BuildInfo,
    pub harness: HarnessInfo,
    pub config: ConfigInfo,
    /// Keyed by tier name ("synth-clean", "fixtures", "curated-hard-200", …)
    pub tiers: BTreeMap<String, TierResult>,
    pub composite: CompositeInfo,
    pub regressions: RegressionFlags,
    pub notes: String,
    /// PAN-110: what a `--merge-ft8lib` run measured and where: the
    /// production pipeline it reproduces, the host CPU and the corpus
    /// hashes. Absent from every other scorecard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<Provenance>,
}

/// PAN-110: provenance of a production-pipeline (`--merge-ft8lib`)
/// benchmark, recorded so a published decode-quality figure can be traced
/// to the pipeline, commit (`git`), host and corpus that produced it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Provenance {
    /// Always `"ft8lib+native-merge"`: ft8_lib's decodes, then new native
    /// texts, then hash-twin dedup, as `pancetta/src/coordinator/ft8.rs`.
    pub pipeline: String,
    /// `--budget-anchor` (always `"receipt"` for this pipeline).
    pub budget_anchor: String,
    /// `--effort` preset name, if one was passed.
    pub effort: Option<String>,
    /// Per-window budget the preset resolved to (`None` = unlimited).
    pub budget_ms: Option<u64>,
    /// Whether the ft8_lib FFI backend was compiled in for this run.
    pub ft8lib_available: bool,
    /// `--ap-my-call`, the only AP input production has at cold start.
    pub ap_my_call: Option<String>,
    /// Production stages this run does not reproduce.
    pub not_modelled: Vec<String>,
    pub host_cpu: HostCpu,
    /// The synth corpus scored, when the run included a synth tier.
    pub corpus: Option<CorpusProvenance>,
}

/// PAN-110: the CPU a benchmark ran on.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct HostCpu {
    /// CPU model string (`/proc/cpuinfo` `model name`, or macOS
    /// `machdep.cpu.brand_string`); `"unknown"` when neither is readable.
    pub model: String,
    /// `std::thread::available_parallelism()`.
    pub logical_cpus: usize,
    /// `/sys/fs/cgroup/cpu.max` (`"<quota> <period>"`), when present.
    pub cgroup_cpu_max: Option<String>,
    /// rayon's worker-pool size for the run.
    pub rayon_threads: usize,
    /// `pancetta_ft8::tier_probe::probe_hardware_tier(10)`, the probe
    /// production runs to resolve the `Auto` effort preset.
    pub tier_probe: Option<TierProbeSummary>,
}

/// PAN-110: the hardware-tier probe's verdict on the benchmark host.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TierProbeSummary {
    pub tier: String,
    pub p95_ms: u64,
}

/// PAN-110: which synth corpus a benchmark scored, by content hash.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CorpusProvenance {
    /// Tier name (`synth-clean`, `synth-ft4`, …).
    pub tier: String,
    /// Manifest path, relative to the workspace root.
    pub manifest: String,
    pub manifest_sha256: String,
    /// sha256 of the generator config next to the manifest, when present.
    pub config_sha256: Option<String>,
    /// sha256 over each WAV's lower-case hex sha256, in manifest order.
    /// The WAVs are regenerated, not committed, so the manifest hash alone
    /// does not pin the audio.
    pub wav_set_sha256: String,
    pub wav_count: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GitInfo {
    pub branch: String,
    pub head_sha: String,
    pub main_merge_base: String,
    pub dirty: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BuildInfo {
    pub rustc_version: String,
    pub release: bool,
    pub features: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HarnessInfo {
    pub harness_version: String,
    pub host: String,
    pub cores_used: usize,
    pub elapsed_seconds: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConfigInfo {
    pub decoder: Value, // opaque snapshot of the decoder config
    pub seed: u64,
    pub tiers_run: Vec<String>,
    /// Whether the eval invocation enabled the harness-side FP filter
    /// (`--fp-filter-baselines`, `--fp-filter-adif`, or `--fp-filter-rolling`).
    /// Recorded so cross-scorecard comparisons can detect methodology
    /// shifts (the filter is invisible to recall but moves `novel_decodes`).
    /// See `research/experiments/2026-05-31-hard-1000-novel-investigation.md`.
    #[serde(default)]
    pub fp_filter_active: bool,
}

/// Per-tier results. Sparse: only fields relevant to the tier are populated.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TierResult {
    pub wavs_processed: u32,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub by_snr_db: Vec<SnrBin>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snr_at_50pct_recovery_db: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snr_at_90pct_recovery_db: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub false_positives_total: Option<u32>,
    /// Workstream 0 (2026-07-06): count of noise-tier WAVs that produced
    /// at least one decode. Every decode against a noise WAV is a false
    /// positive by construction (there is no FT8 signal present), so a
    /// nonzero value here — or in `false_positives_total` — is a hard
    /// gate failure for the `noise_1000` tier. `None` for tiers that
    /// don't run the noise corpus.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub noise_files_decoded: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fixtures_total: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fixtures_passed: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fixtures_failed: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fixtures_skipped: Option<u32>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub failures: Vec<FixtureFailure>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pass_rate: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truth_decodes_total: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truth_decodes_recovered: Option<u32>,
    /// jt9 truths carrying AP or low-confidence annotation tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truths_with_annotations: Option<u32>,
    /// Annotated jt9 truths recovered by message text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotated_truths_recovered: Option<u32>,
    /// PAN-679: `schema_version` of the jt9 baseline caches this tier's
    /// truths came from; `eval` refuses any other. `None` on tiers not
    /// scored against jt9 caches, on empty tiers, and on scorecards written
    /// before PAN-679 (`compare` reads `truths_with_annotations` on those
    /// as schema 2, the only schema PAN-607's `eval` read).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_cache_schema: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decode_rate: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub novel_decodes: Option<u32>,
    /// Task W0.3 (2026-07-06): of the decodes counted in `novel_decodes`
    /// (pancetta-only, not matched to jt9 truth on this tier), how many
    /// classify as "verified" by the existing callsign-continuity filter
    /// (`fp_filter::FpFilter::classify` — report-only, does NOT drop or
    /// alter the decode set actually scored). A verified novel is one
    /// whose extracted callsign(s) appear in the known-good reference set
    /// (jt9 baselines across the whole corpus) — plausibly a real station
    /// jt9 simply missed, not a hallucination. `None` on tiers that don't
    /// run novel classification (fixtures, synth-*, noise_1000) or when
    /// the classifier's reference corpus wasn't available for this run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub novels_verified: Option<u32>,
    /// Task W0.3: the complement of `novels_verified` — novel decodes
    /// whose extracted callsign(s) do NOT appear in the known-good
    /// reference set. The design spec's standing gate term
    /// (`Δunverified-novels ≤ 2× ΔTP`, enforced in `bin/compare.rs`)
    /// treats growth here, disproportionate to true-positive growth, as
    /// evidence of a decoder hallucinating harder rather than genuinely
    /// improving. `None` under the same conditions as `novels_verified`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub novels_unverified: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wsjtx_decoded: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jtdx_decoded: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vs_wsjtx_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vs_jtdx_pct: Option<f64>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub per_wav_top_failures: Vec<PerWavFailure>,
    /// Phase B (2026-06-01): full per-WAV `(wav_hash, truth, recovered, novel)`
    /// records for EVERY WAV in the tier, not just the top-20 worst gaps.
    /// Needed for unbiased nonparametric bootstrap CIs on per-tier deltas
    /// (see `crate::bootstrap_ci`). Empty for older scorecards and for
    /// tiers that don't track per-WAV (synth, fixtures); the compare
    /// binary falls back to top-20 in that case with a noted caveat.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub per_wav_records: Vec<PerWavRecord>,
    /// hb-129: Time-To-First-Decode (TTFD) distribution for this tier.
    /// `None` when the tier doesn't run the decoder (e.g., fixture-only
    /// tiers) or when no decode produced a stamped result.
    ///
    /// Computed per-WAV as `min(decode_time_into_window)` across all
    /// decodes in that WAV, aggregated as p50 / p90 / mean across WAVs.
    /// Sidecar metric — NOT part of the composite score (yet). See
    /// `research/ideation/2026-06-01-metric.md` M1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttfd_distribution: Option<TtfdDistribution>,
    /// Task W0.2 (2026-07-06): the `jt9 -8 -d 3` reference recall curve
    /// over the SAME synth corpus (same WAVs, same SNR bins) — populated
    /// only for synth tiers when `research/baselines/ft8/<sha>.json`
    /// caches exist for every entry (produced by
    /// `cargo run -p pancetta-research --bin baseline -- --tier synth
    /// --synth-manifest <manifest>`). Lets `snr_at_50pct_recovery_db` be
    /// compared directly against jt9's own sensitivity, both measured
    /// under the identical WSJT-X 2500 Hz SNR convention — the headline
    /// metric for the rest of the decoder-tp-sensitivity plan is
    /// `snr_at_50pct_recovery_db - jt9_snr_at_50pct_recovery_db` on this
    /// tier. Empty for tiers/runs where the jt9 baseline wasn't generated.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub jt9_snr_curve: Vec<SnrBin>,
    /// jt9's own SNR@50%-recovery on the same curve as `jt9_snr_curve`,
    /// via the same linear-interpolation method as
    /// `snr_at_50pct_recovery_db`. `None` when `jt9_snr_curve` is empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jt9_snr_at_50pct_recovery_db: Option<f64>,
    /// Wall-clock time `preflight_curated_corpus` spent hashing WAVs and
    /// validating baseline caches for this tier — pure I/O, not decoder
    /// work. `main`'s harness timer wraps the whole run including
    /// preflight, so this is subtracted back out of `harness.elapsed_seconds`
    /// before the elapsed hard gate compares two runs; otherwise an arm
    /// that pays cold-disk I/O while an earlier arm reads warm page cache
    /// (or vice versa) confounds unrelated storage variance with the
    /// candidate's actual decode-time regression. `0.0` for tiers that
    /// don't preflight a curated manifest.
    #[serde(default)]
    pub preflight_seconds: f64,
    /// PAN-165: per-window decode timing, recorded only when `eval` ran
    /// with `--budget-anchor`. Absent from every unanchored scorecard.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub window_timing: Option<WindowTimingSummary>,
    /// PAN-165: synth-pair strong/weak recovery, recorded only when `eval`
    /// ran with `--budget-anchor` (the same totals the tier prints to
    /// stderr). Absent from every unanchored scorecard.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub pair_recovery: Option<PairRecovery>,
}

/// PAN-165: distribution of one per-window timing field, in milliseconds.
/// Percentiles use the same inclusive nearest-rank convention as
/// [`TtfdDistribution`]: index `round(p * (n - 1))` of the sorted values.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Dist {
    pub p50: f64,
    pub p95: f64,
    pub max: f64,
    pub min: f64,
}

impl Dist {
    /// `None` for an empty input.
    pub fn from_values(values: impl IntoIterator<Item = f64>) -> Option<Self> {
        let mut sorted: Vec<f64> = values.into_iter().collect();
        if sorted.is_empty() {
            return None;
        }
        sorted.sort_by(|a, b| a.total_cmp(b));
        let n = sorted.len();
        let pct = |p: f64| sorted[((p * (n - 1) as f64).round() as usize).min(n - 1)];
        Some(Self {
            p50: pct(0.50),
            p95: pct(0.95),
            max: sorted[n - 1],
            min: sorted[0],
        })
    }
}

/// PAN-165: aggregate of a tier's per-window [`WindowTiming`]s, plus the
/// run settings needed to read them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WindowTimingSummary {
    /// `"call"` or `"receipt"` (see [`BudgetAnchor`]).
    pub anchor: String,
    /// Per-window budget in ms (`None` = unlimited).
    pub budget_ms: Option<u64>,
    /// Whether the ft8_lib FFI decoder was compiled in. With a stub, the
    /// receipt model's `ft8lib_ms` understates production's cost.
    pub ft8lib_available: bool,
    /// Simulated QSO partner frequency, when `--qso-partner-hz` was set.
    pub qso_partner_hz: Option<f64>,
    /// Windows with a recorded timing.
    pub windows: u32,
    pub waterfall_ms: Dist,
    /// `None` when the scoped fast-path call never ran.
    pub scoped_ms: Option<Dist>,
    pub ft8lib_ms: Dist,
    pub pre_native_ms: Dist,
    /// `None` under an unlimited budget.
    pub headroom_at_native_ms: Option<Dist>,
    pub native_ms: Dist,
    pub window_total_ms: Dist,
    /// Windows whose native call ran two or more multipass passes.
    pub windows_multipass_ran: u32,
    /// Windows whose native call ended past the deadline.
    pub windows_over_deadline: u32,
    /// Largest overrun past the deadline, in ms (0 when none overran).
    pub max_over_deadline_ms: f64,
}

impl WindowTimingSummary {
    /// `None` for an empty `timings` slice.
    pub fn from_timings(
        timings: &[WindowTiming],
        anchor: BudgetAnchor,
        budget_ms: Option<u64>,
        ft8lib_available: bool,
        qso_partner_hz: Option<f64>,
    ) -> Option<Self> {
        let dist = |field: fn(&WindowTiming) -> f64| Dist::from_values(timings.iter().map(field));
        let scoped_ms = if timings.iter().any(|t| t.scoped_ms > 0.0) {
            dist(|t| t.scoped_ms)
        } else {
            None
        };
        Some(Self {
            anchor: anchor.as_str().to_string(),
            budget_ms,
            ft8lib_available,
            qso_partner_hz,
            windows: timings.len() as u32,
            waterfall_ms: dist(|t| t.waterfall_ms)?,
            scoped_ms,
            ft8lib_ms: dist(|t| t.ft8lib_ms)?,
            pre_native_ms: dist(|t| t.pre_native_ms)?,
            headroom_at_native_ms: Dist::from_values(
                timings.iter().filter_map(|t| t.headroom_at_native_ms),
            ),
            native_ms: dist(|t| t.native_ms)?,
            window_total_ms: dist(|t| t.window_total_ms)?,
            windows_multipass_ran: timings.iter().filter(|t| t.passes_run >= 2).count() as u32,
            windows_over_deadline: timings.iter().filter(|t| t.over_deadline_ms > 0.0).count()
                as u32,
            max_over_deadline_ms: timings
                .iter()
                .map(|t| t.over_deadline_ms)
                .fold(0.0, f64::max),
        })
    }
}

/// PAN-165: synth-pair recovery counts, so an anchored scorecard carries
/// the weak-signal number rather than leaving it in stderr.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PairRecovery {
    pub strong_recovered: u32,
    pub weak_recovered: u32,
    pub wavs: u32,
}

/// hb-129: aggregate Time-To-First-Decode distribution across WAVs in a tier.
///
/// All durations expressed in seconds (f64). `per_wav_seconds` is sorted
/// so consumers can compute additional quantiles without re-sorting.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TtfdDistribution {
    /// Number of WAVs that produced at least one stamped decode.
    pub wavs_with_decode: u32,
    /// Median (p50) TTFD across WAVs, in seconds.
    pub p50_seconds: f64,
    /// 90th percentile TTFD across WAVs, in seconds.
    pub p90_seconds: f64,
    /// Arithmetic mean TTFD across WAVs, in seconds.
    pub mean_seconds: f64,
    /// All per-WAV TTFD values (the min decode time for that WAV), sorted
    /// ascending. Length equals `wavs_with_decode`.
    pub per_wav_seconds: Vec<f64>,
}

impl TtfdDistribution {
    /// hb-129: Aggregate per-WAV TTFD values into a distribution.
    ///
    /// `per_wav_ttfd_s` is one entry per WAV that produced at least one
    /// stamped decode (the minimum `decode_time_into_window_s` for that
    /// WAV). Returns `None` if the input is empty.
    pub fn from_per_wav(mut per_wav_ttfd_s: Vec<f64>) -> Option<Self> {
        if per_wav_ttfd_s.is_empty() {
            return None;
        }
        per_wav_ttfd_s.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let n = per_wav_ttfd_s.len();
        let mean = per_wav_ttfd_s.iter().sum::<f64>() / n as f64;
        // Inclusive percentile: index = round((p/100)*(n-1)), clamped.
        let pct = |p: f64| -> f64 {
            let idx = ((p / 100.0) * (n - 1) as f64).round() as usize;
            per_wav_ttfd_s[idx.min(n - 1)]
        };
        Some(Self {
            wavs_with_decode: n as u32,
            p50_seconds: pct(50.0),
            p90_seconds: pct(90.0),
            mean_seconds: mean,
            per_wav_seconds: per_wav_ttfd_s,
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SnrBin {
    pub snr_db: f64,
    pub attempts: u32,
    pub decoded: u32,
    pub fp: u32,
    /// PAN-110: of `attempts`, how many the native decoder alone recovered.
    /// Recorded only by `--merge-ft8lib` runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_decoded: Option<u32>,
    /// PAN-110: of `attempts`, how many ft8_lib alone recovered. Recorded
    /// only by `--merge-ft8lib` runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ft8lib_decoded: Option<u32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FixtureFailure {
    pub wav: String,
    pub expected: Vec<String>,
    pub got: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PerWavFailure {
    pub wav_hash: String,
    pub truth: u32,
    pub recovered: u32,
    pub wsjtx: u32,
    pub jtdx: u32,
}

/// Phase B: per-WAV record for the full set of WAVs in a tier — the
/// unbiased input to nonparametric bootstrap CIs on per-tier deltas.
/// Emitted by the eval binary alongside (not in place of) the truncated
/// top-20 `per_wav_top_failures` list.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PerWavRecord {
    /// SHA-256 of the WAV. Used to join records across scorecards.
    pub wav_hash: String,
    /// Baseline (truth) decode count for this WAV.
    pub truth: u32,
    /// Decodes the system-under-test matched against truth.
    pub recovered: u32,
    /// Decodes the system-under-test produced that aren't in truth (after
    /// the FP filter, if active).
    pub novel: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CompositeInfo {
    pub weights: BTreeMap<String, f64>,
    pub score: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub main_baseline_score: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delta_vs_main: Option<f64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RegressionFlags {
    pub fixture_regression: bool,
    pub false_positive_introduced: bool,
    pub snr_curve_regression_db: f64,
}

impl Scorecard {
    pub const CURRENT_SCHEMA_VERSION: u32 = 1;

    pub fn save<P: AsRef<Path>>(&self, path: P) -> anyhow::Result<()> {
        let pretty = serde_json::to_string_pretty(self)?;
        std::fs::write(path, pretty)?;
        Ok(())
    }

    pub fn load<P: AsRef<Path>>(path: P) -> anyhow::Result<Self> {
        let s = std::fs::read_to_string(path)?;
        let card: Scorecard = serde_json::from_str(&s)?;
        if card.schema_version != Self::CURRENT_SCHEMA_VERSION {
            anyhow::bail!(
                "scorecard schema_version {} not supported (expected {})",
                card.schema_version,
                Self::CURRENT_SCHEMA_VERSION,
            );
        }
        Ok(card)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ttfd_empty_returns_none() {
        assert!(TtfdDistribution::from_per_wav(vec![]).is_none());
    }

    #[test]
    fn ttfd_single_value() {
        let d = TtfdDistribution::from_per_wav(vec![3.5]).unwrap();
        assert_eq!(d.wavs_with_decode, 1);
        assert!((d.p50_seconds - 3.5).abs() < 1e-9);
        assert!((d.p90_seconds - 3.5).abs() < 1e-9);
        assert!((d.mean_seconds - 3.5).abs() < 1e-9);
    }

    #[test]
    fn ttfd_sorted_and_percentiles() {
        // 10 values 1.0..10.0 → p50 ≈ 6.0 (round(0.5*9)=5 → idx 5 → 6.0),
        // p90 ≈ 9.0 (round(0.9*9)=8 → idx 8 → 9.0).
        let input: Vec<f64> = (1..=10).map(|i| i as f64).collect();
        let d = TtfdDistribution::from_per_wav(input).unwrap();
        assert_eq!(d.wavs_with_decode, 10);
        assert!(
            (d.p50_seconds - 6.0).abs() < 1e-9,
            "p50 = {}",
            d.p50_seconds
        );
        assert!(
            (d.p90_seconds - 9.0).abs() < 1e-9,
            "p90 = {}",
            d.p90_seconds
        );
        assert!((d.mean_seconds - 5.5).abs() < 1e-9);
        // per_wav_seconds sorted ascending.
        for w in d.per_wav_seconds.windows(2) {
            assert!(w[0] <= w[1]);
        }
    }

    fn timing(pre_native_ms: f64, over_deadline_ms: f64, passes_run: u32) -> WindowTiming {
        WindowTiming {
            waterfall_ms: 5.0,
            ft8lib_ms: 13.0,
            pre_native_ms,
            headroom_at_native_ms: Some(2000.0 - pre_native_ms),
            native_ms: 1500.0,
            window_total_ms: pre_native_ms + 1500.0,
            over_deadline_ms,
            passes_run,
            ..WindowTiming::default()
        }
    }

    #[test]
    fn window_timing_summary_aggregates_percentiles_and_overruns() {
        let timings = [
            timing(30.0, 0.0, 1),
            timing(10.0, 120.5, 2),
            timing(50.0, 0.0, 2),
            timing(20.0, 40.0, 1),
            timing(40.0, 0.0, 1),
        ];
        let s = WindowTimingSummary::from_timings(
            &timings,
            BudgetAnchor::Receipt,
            Some(2000),
            true,
            None,
        )
        .unwrap();
        assert_eq!(s.anchor, "receipt");
        assert_eq!(s.windows, 5);
        // Sorted pre_native: 10, 20, 30, 40, 50. p50 = idx round(0.5*4) = 2;
        // p95 = idx round(0.95*4) = 4.
        assert_eq!(
            s.pre_native_ms,
            Dist {
                p50: 30.0,
                p95: 50.0,
                max: 50.0,
                min: 10.0
            }
        );
        assert_eq!(s.windows_over_deadline, 2);
        assert_eq!(s.max_over_deadline_ms, 120.5);
        assert_eq!(s.windows_multipass_ran, 2);
        assert_eq!(s.scoped_ms, None);
        assert_eq!(s.headroom_at_native_ms.unwrap().min, 1950.0);
        assert!(WindowTimingSummary::from_timings(
            &[],
            BudgetAnchor::Receipt,
            Some(2000),
            true,
            None
        )
        .is_none());
    }

    #[test]
    fn tier_result_without_window_timing_serializes_without_the_key() {
        let json = serde_json::to_value(TierResult::default()).unwrap();
        assert!(json.get("window_timing").is_none(), "{json}");
    }

    #[test]
    fn tier_result_without_pair_recovery_serializes_without_the_key() {
        let json = serde_json::to_value(TierResult::default()).unwrap();
        assert!(json.get("pair_recovery").is_none(), "{json}");
    }

    /// PAN-110: scorecards written before `provenance` and the per-side
    /// SNR-bin counts existed still load.
    #[test]
    fn scorecard_without_provenance_or_side_counts_still_deserializes() {
        let json = serde_json::json!({
            "schema_version": 1,
            "generated_at": "2026-07-01T00:00:00Z",
            "mode": "ft8",
            "git": {"branch": "main", "head_sha": "abc", "main_merge_base": "abc", "dirty": false},
            "build": {"rustc_version": "rustc", "release": true, "features": []},
            "harness": {"harness_version": "0", "host": "h", "cores_used": 1, "elapsed_seconds": 1.0},
            "config": {"decoder": {}, "seed": 0, "tiers_run": ["synth-clean"]},
            "tiers": {"synth-clean": {"wavs_processed": 1, "by_snr_db": [
                {"snr_db": -20.0, "attempts": 1, "decoded": 0, "fp": 0}
            ]}},
            "composite": {"weights": {}, "score": 0.0},
            "regressions": {
                "fixture_regression": false,
                "false_positive_introduced": false,
                "snr_curve_regression_db": 0.0
            },
            "notes": ""
        });
        let card: Scorecard = serde_json::from_value(json).expect("old scorecard loads");
        assert!(card.provenance.is_none());
        let bin = &card.tiers["synth-clean"].by_snr_db[0];
        assert_eq!(bin.native_decoded, None);
        assert_eq!(bin.ft8lib_decoded, None);
        // And re-serialises without the new keys.
        let out = serde_json::to_value(&card).unwrap();
        assert!(out.get("provenance").is_none(), "{out}");
        assert!(out["tiers"]["synth-clean"]["by_snr_db"][0]
            .get("native_decoded")
            .is_none());
    }

    #[test]
    fn ttfd_unsorted_input_sorted() {
        let d = TtfdDistribution::from_per_wav(vec![5.0, 1.0, 3.0, 2.0, 4.0]).unwrap();
        assert_eq!(d.per_wav_seconds, vec![1.0, 2.0, 3.0, 4.0, 5.0]);
        assert!((d.p50_seconds - 3.0).abs() < 1e-9);
        assert!((d.mean_seconds - 3.0).abs() < 1e-9);
    }
}

#[cfg(test)]
#[path = "scorecard/tests/annotation_count_tests.rs"]
mod annotation_count_tests;

#[cfg(test)]
#[path = "scorecard/tests/baseline_cache_schema_tests.rs"]
mod baseline_cache_schema_tests;
