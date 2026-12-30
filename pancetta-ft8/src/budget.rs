//! Wall-clock decode budget (Phase 2: "anytime decoder" plumbing).
//!
//! [`DecodeBudget`] is a deadline threaded through a decode window so later
//! stages can check whether there's still time to do low-value optional
//! work. Today it gates the optional S2-S7 candidate stages, end-of-pass
//! subtraction and every multipass pass after the first (PAN-165: the last
//! two via [`DecodeBudget::has_time_for`]). `DecodeBudget::unlimited()` (used
//! by every existing entry point) must remain the default so tests, CI, and
//! the research harness are unaffected and fully deterministic.
//!
//! PAN-313 scheduling policy (private to the decoder, no config surface):
//! the FT8 and FT4 legacy per-symbol FFT fallback (FT4 since PAN-591) —
//! the 21-trial time/frequency sweep
//! after a candidate's coarse spectrogram decode fails — is OPTIONAL work
//! admitted only while the budget still covers a conservative sweep
//! estimate, and each admitted trial re-checks a per-trial estimate
//! immediately before its extraction (see the `fft-fallback` stage row the
//! decoder publishes per pass). Floor candidates keep their coarse
//! spectrogram attempts even after the budget expires; only the optional
//! FFT refinement can be skipped. Checks happen between work items, so an
//! in-flight attempt can overrun the deadline.
//!
//! PAN-592/PAN-600 scheduling policy (FT8 and FT4): the a-priori (AP)
//! retries (AP1, one AP2 per recent call, AP3, the AP4 tokens, AP4) are
//! OPTIONAL work too.
//! They no longer run inside each candidate's attempt; the `ap-retry` stage
//! runs them after `S2-rest` for every candidate whose ordinary attempt
//! failed, checking the budget before each candidate, each frequency trial
//! and each belief-propagation (BP) run. Candidates within 31.25 Hz of the
//! QSO partner's frequency go first. With an unlimited budget the decodes
//! are the same as before. At Eco (1 ms) no budget is left after
//! the floor, so Eco runs no AP retries on either protocol. FT2 keeps
//! its in-attempt AP retry without a budget check.
//!
//! PAN-591 (FT4 only): the FT4 floor runs every candidate's coarse attempt
//! first ("S1-floor"), then the failed floor candidates' follow-ups
//! best-first ("S1-sweep": candidates clear of every coarse decode before
//! those next to one, higher sync score first). A follow-up is the budgeted
//! sweep; PAN-600 defers its AP retry to `ap-retry`. FT8 keeps its
//! whole-attempt floor and its stage rows.

use std::time::{Duration, Instant};

/// Wall-clock budget for one decode window. `deadline == None` is unlimited
/// (tests, research harness, `max` preset). Checked BETWEEN work items only.
#[derive(Debug, Clone, Copy)]
pub struct DecodeBudget {
    deadline: Option<Instant>,
}

impl DecodeBudget {
    /// No deadline: `has_time()` always returns `true`. This is the only
    /// budget used today (every existing decode entry point is
    /// byte-identical because of it).
    pub fn unlimited() -> Self {
        Self { deadline: None }
    }

    /// A budget that expires at `deadline`.
    pub fn until(deadline: Instant) -> Self {
        Self {
            deadline: Some(deadline),
        }
    }

    /// True when work may continue.
    #[inline]
    pub fn has_time(&self) -> bool {
        self.deadline.map(|d| Instant::now() < d).unwrap_or(true)
    }

    /// Deadline this budget expires at (`None` = unlimited).
    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// Time left before the deadline (`None` = unlimited; `Some(ZERO)` once expired).
    pub fn remaining(&self) -> Option<Duration> {
        self.deadline
            .map(|d| d.saturating_duration_since(Instant::now()))
    }

    /// True when at least `needed` remains before the deadline. Unlimited budgets
    /// always have time. `has_time_for(Duration::ZERO) == has_time()`.
    #[inline]
    pub fn has_time_for(&self, needed: Duration) -> bool {
        match self.deadline {
            None => true,
            Some(d) => Instant::now().checked_add(needed).is_some_and(|t| t < d),
        }
    }
}

/// Per-window telemetry filled in by the stage driver.
#[derive(Debug, Clone, Default)]
pub struct DecodeBudgetReport {
    /// (stage label, elapsed ms, items done, items skipped)
    ///
    /// Slots by label:
    /// * `S1-floor`, `S2-rest`: (wall ms, decodes, candidates skipped).
    /// * `S1-sweep` (FT4): (wall ms, follow-up sweep decodes, sweeps
    ///   refused or cut short).
    /// * `fft-fallback` (PAN-313): (summed worker ms inside admitted sweeps,
    ///   extraction attempts, sweeps refused or cut short).
    /// * `ap-retry` (PAN-592/PAN-600, FT8 and FT4, one per pass after `S2-rest`):
    ///   (wall ms, candidates an AP retry decoded, eligible candidates
    ///   refused at entry or cut short, once each).
    /// * `ap-retry-work` (PAN-592/PAN-600, FT8 and FT4, directly after `ap-retry`):
    ///   (summed worker ms inside the AP retries, a CPU-time quantity not
    ///   additive to the wall rows; candidates retried; BP runs). The
    ///   fourth slot counts BP runs, not skips.
    pub stages: Vec<(&'static str, u32, u32, u32)>,
    /// Set when the budget ran out before all optional work completed.
    pub budget_exhausted: bool,
    /// Multipass-loop iterations that started (passed every pass gate).
    /// `0` only for reports not produced by a decode call.
    pub passes_run: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unlimited_always_has_time() {
        assert!(DecodeBudget::unlimited().has_time());
    }

    #[test]
    fn expired_deadline_has_no_time() {
        let b = DecodeBudget::until(Instant::now() - std::time::Duration::from_millis(1));
        assert!(!b.has_time());
    }

    #[test]
    fn unlimited_has_no_deadline_and_has_time_for_anything() {
        let b = DecodeBudget::unlimited();
        assert!(b.deadline().is_none());
        assert!(b.remaining().is_none());
        assert!(b.has_time_for(Duration::from_secs(3600)));
    }

    #[test]
    fn has_time_for_compares_needed_against_remaining() {
        let b = DecodeBudget::until(Instant::now() + Duration::from_secs(3600));
        assert!(b.has_time_for(Duration::from_secs(1)));
        assert!(!b.has_time_for(Duration::from_secs(7200)));
        assert!(b.remaining().unwrap() > Duration::from_secs(3500));
    }

    #[test]
    fn expired_budget_has_zero_remaining_and_no_time_for_zero() {
        let b = DecodeBudget::until(Instant::now() - Duration::from_millis(1));
        assert_eq!(b.remaining(), Some(Duration::ZERO));
        assert!(!b.has_time_for(Duration::ZERO));
        assert_eq!(b.has_time_for(Duration::ZERO), b.has_time());
    }

    #[test]
    fn has_time_for_never_panics_on_overflow() {
        let b = DecodeBudget::until(Instant::now() + Duration::from_secs(60));
        assert!(!b.has_time_for(Duration::MAX));
    }
}
