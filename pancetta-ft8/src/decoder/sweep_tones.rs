//! PAN-584: tone magnitudes for the fallback timing-search sweep, computed
//! only for the bins the sweep reads.
//!
//! The legacy fine-timing sweep in `par_decode_candidate` mixed every
//! symbol to baseband, windowed it and ran a full `sps`-point complex FFT
//! (1920 points for FT8), then read only the `num_tones` lowest bins. For
//! one symbol starting at sample `s`, with window `w`, trial frequency `f`
//! and FFT bin `k`, that FFT output is
//!
//! ```text
//! FFT(b)[k] = Σ_m x[s+m] · w[m] · exp(-j2π f (s+m)/fs) · exp(-j2π k m / sps)
//!           = exp(-j2π f s/fs) · Σ_m x[s+m] · K_k[m]
//! K_k[m]    = w[m] · exp(-j2π (f + k·fs/sps) · m / fs)
//! ```
//!
//! The leading factor has modulus 1, so `|FFT(b)[k]| = |Σ_m x[s+m]·K_k[m]|`.
//! `K_k` depends only on the trial frequency, not on the symbol or the time
//! offset, so one table per trial frequency serves all 79 symbols of all 7
//! time offsets of a sweep: the mixing is shared, and only the bins the
//! sweep reads are computed, as real-input dot products.
//!
//! This is not the naive per-tone DFT the FFT once replaced (see
//! `Ft8Decoder::extract_symbols_complex`): that recomputed the complex
//! exponentials for every symbol. Here the window, the mix and the DFT
//! twiddles are folded into a table built at most once per trial frequency
//! per sweep, and the per-symbol work is a SIMD-friendly multiply-add over
//! that table.
//!
//! **±0.5 bin sharing.** The sweep's `-0.5` and `+0.5` trials at one time
//! offset sit exactly one tone spacing apart. When that spacing equals the
//! FFT bin width `fs/sps` (FT8 and FT2, never FT4), bin `k` at the `+0.5`
//! frequency IS bin `k+1` at the `-0.5` frequency, so the `-0.5` pass
//! computes one extra bin and the `+0.5` trial at the same offset reuses
//! its bins. The extra bin is a separate 2-wide table and kernel pass: an
//! 18-wide two-symbol kernel spills registers and measured several times
//! slower than the 16-wide kernel plus the 2-wide pass.
//!
//! **Why the frequency tracker cannot use this.** The per-candidate
//! `FrequencyTracker` rotates each symbol by an absolute sample phase and
//! by running state that changes between Costas blocks, so no table built
//! ahead of time can describe its mix. That path keeps the FFT
//! (`par_extract_symbols_complex`).
//!
//! **Bit-identity across SIMD paths.** The kernel uses plain multiply and
//! add (no `mul_add`); Rust never contracts them into FMA, so every
//! accumulator lane sums in the same order whether the baseline or the
//! AVX2 build of the kernel body runs, and the results are equal bit for
//! bit.

use std::sync::Arc;

use num_complex::Complex;

use crate::{protocol::ProtocolParams, Ft8Error, Ft8Result, NUM_TONES, SAMPLE_RATE};

/// Largest bin count per symbol: `NUM_TONES` bins plus the one extra bin
/// the `-0.5` trial computes for ±0.5 sharing.
const MAX_ROWS: usize = NUM_TONES + 1;

/// Width of the extra-bin table: one complex bin, `[Re, Im]`.
const EXTRA_WIDTH: usize = 2;

/// Frequency tolerance for the ±0.5 sharing guard, in Hz.
const SHARE_FREQ_TOLERANCE_HZ: f64 = 1e-9;

/// Which sweep frequency a trial is: the driver's `freq_offsets` index
/// 0 (`0.0`), 1 (`-0.5`) or 2 (`+0.5`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SweepSlot {
    Center,
    MinusHalf,
    PlusHalf,
}

impl SweepSlot {
    /// Map the driver's `freq_offsets` index to its slot.
    pub(super) fn from_df_index(i: usize) -> Self {
        match i {
            0 => Self::Center,
            1 => Self::MinusHalf,
            2 => Self::PlusHalf,
            _ => {
                debug_assert!(false, "sweep df index {i} out of range 0..3");
                Self::Center
            }
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Center => 0,
            Self::MinusHalf => 1,
            Self::PlusHalf => 2,
        }
    }
}

/// Per-worker scratch for the fallback sweep: the tone bank every default
/// trial uses, plus the FFT buffers the frequency-tracker path still needs.
pub(super) struct SweepScratch {
    /// Tracker path only: the FFT input/output buffer (`sps` long).
    pub(super) fft_buffer: Vec<Complex<f64>>,
    /// Tracker path only: caller-owned FFT scratch, so no FFT call
    /// allocates (`symbol_fft.get_inplace_scratch_len()` long).
    pub(super) fft_scratch: Vec<Complex<f64>>,
    /// Kernel-table tone magnitudes for every non-tracker trial.
    pub(super) tones: SweepToneBank,
}

impl SweepScratch {
    pub(super) fn new(pp: &ProtocolParams, symbol_fft: &Arc<dyn rustfft::Fft<f64>>) -> Self {
        let sps = pp.samples_per_symbol(SAMPLE_RATE);
        Self {
            fft_buffer: vec![Complex::new(0.0, 0.0); sps],
            fft_scratch: vec![Complex::new(0.0, 0.0); symbol_fft.get_inplace_scratch_len()],
            tones: SweepToneBank::new(pp),
        }
    }
}

/// Test-only work counters of a [`SweepToneBank`].
#[cfg(test)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct SweepToneCounters {
    /// Kernel tables built (one per slot per sweep at most, in the driver).
    pub(super) table_builds: u32,
    /// Kernel passes over a trial's 79 (FT4: 105) symbols.
    pub(super) kernel_passes: u32,
    /// `+0.5` trials served from the `-0.5` trial's extra bin row.
    pub(super) shared_reuses: u32,
}

/// Identity of the inputs a cached table or cached bin set was computed
/// from. Pointers are compared, never dereferenced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct InputKey {
    ptr: usize,
    len: usize,
}

impl InputKey {
    fn of(slice: &[f64]) -> Self {
        Self {
            ptr: slice.as_ptr() as usize,
            len: slice.len(),
        }
    }
}

/// One slot's kernel table: `sps` rows of `width` values, laid out as
/// `[Re K_0 .. Re K_{rows-1}, Im K_0 .. Im K_{rows-1}]`, plus, for the
/// sharing `-0.5` slot, an `sps × 2` table for bin `num_tones`.
#[derive(Debug, Default)]
struct SlotTable {
    data: Vec<f64>,
    width: usize,
    /// Bin `num_tones` (`[Re, Im]` per row); used only when `has_extra`.
    extra: Vec<f64>,
    has_extra: bool,
    /// `(frequency bits, window)` the table currently holds; `None` once
    /// `begin_sweep` runs or before the first build.
    built_for: Option<(u64, InputKey)>,
}

/// The `-0.5` pass whose extra-row bins a `+0.5` trial may reuse.
#[derive(Debug, Clone, Copy)]
struct SharedKey {
    time_offset: usize,
    base_frequency: f64,
    audio: InputKey,
    window: InputKey,
}

/// Tone magnitudes for the fallback sweep, computed only for the bins the
/// sweep reads. One per rayon worker, inside [`SweepScratch`]. Nothing is
/// allocated after the first sweep: tables are overwritten in place and the
/// output buffer is cleared and refilled.
pub(super) struct SweepToneBank {
    sps: usize,
    num_symbols: usize,
    num_tones: usize,
    /// `fs/sps` in Hz: the FFT bin width.
    bin_hz: f64,
    /// ±0.5 sharing is exact only when tone spacing equals the FFT bin.
    share_allowed: bool,
    /// Run-time AVX2 detection result (x86_64 only).
    avx2: bool,
    /// `tw[n] = exp(-j2πn/sps)`, built on the first table build.
    twiddles: Vec<Complex<f64>>,
    tables: [SlotTable; 3],
    /// Kernel output for non-sharing passes, `num_symbols` rows.
    raw: Vec<[f64; MAX_ROWS]>,
    /// Kernel output of the latest `-0.5` sharing pass, `num_symbols` rows.
    shared_raw: Vec<[f64; MAX_ROWS]>,
    shared_key: Option<SharedKey>,
    /// Returned magnitudes, cleared and refilled per trial.
    out: Vec<[f64; NUM_TONES]>,
    #[cfg(test)]
    counters: SweepToneCounters,
}

impl SweepToneBank {
    /// Cheap: allocates no table, twiddle or output memory yet.
    pub(super) fn new(pp: &ProtocolParams) -> Self {
        let sps = pp.samples_per_symbol(SAMPLE_RATE);
        let bin_hz = SAMPLE_RATE as f64 / sps as f64;
        debug_assert!(
            pp.num_tones <= NUM_TONES,
            "protocol tone count {} exceeds NUM_TONES",
            pp.num_tones
        );
        Self {
            sps,
            num_symbols: pp.num_symbols,
            num_tones: pp.num_tones.min(NUM_TONES),
            bin_hz,
            share_allowed: pp.tone_spacing == bin_hz,
            avx2: detect_avx2(),
            twiddles: Vec::new(),
            tables: Default::default(),
            raw: Vec::new(),
            shared_raw: Vec::new(),
            shared_key: None,
            out: Vec::new(),
            #[cfg(test)]
            counters: SweepToneCounters::default(),
        }
    }

    /// Forget every built table and the shared bins. Called once at the
    /// start of each sweep; keeps the allocations.
    pub(super) fn begin_sweep(&mut self) {
        for table in &mut self.tables {
            table.built_for = None;
        }
        self.shared_key = None;
    }

    /// The per-symbol magnitudes of bins `0..num_tones` for one sweep
    /// trial, equal (to ~1e-13 of the symbol's largest tone) to the legacy
    /// `par_extract_symbols_complex` output with the tracker off. Tones at
    /// or above `num_tones` are `0.0`. Returns `InsufficientData` with the
    /// legacy values, before any table or kernel work, when the trial runs
    /// past the end of `audio`.
    pub(super) fn tone_magnitudes(
        &mut self,
        audio: &[f64],
        time_offset_samples: usize,
        base_frequency: f64,
        symbol_window: &[f64],
        slot: SweepSlot,
    ) -> Ft8Result<&[[f64; NUM_TONES]]> {
        let end_sample = time_offset_samples + self.num_symbols * self.sps;
        if end_sample > audio.len() {
            return Err(Ft8Error::InsufficientData {
                needed: end_sample,
                available: audio.len(),
            });
        }
        debug_assert!(symbol_window.len() >= self.sps);

        let audio_key = InputKey::of(audio);
        let window_key = InputKey::of(symbol_window);
        let nsym = self.num_symbols;
        let nt = self.num_tones;

        if slot == SweepSlot::PlusHalf && self.share_allowed {
            if let Some(key) = self.shared_key {
                if key.time_offset == time_offset_samples
                    && key.audio == audio_key
                    && key.window == window_key
                    && (base_frequency - (key.base_frequency + self.bin_hz)).abs()
                        <= SHARE_FREQ_TOLERANCE_HZ
                {
                    self.out.clear();
                    for row in &self.shared_raw[..nsym] {
                        let mut mags = [0.0f64; NUM_TONES];
                        mags[..nt].copy_from_slice(&row[1..=nt]);
                        self.out.push(mags);
                    }
                    #[cfg(test)]
                    {
                        self.counters.shared_reuses += 1;
                    }
                    return Ok(&self.out);
                }
            }
        }

        let share_this = slot == SweepSlot::MinusHalf && self.share_allowed;
        let width = kernel_width(nt);
        self.ensure_table(
            slot,
            base_frequency,
            width,
            share_this,
            symbol_window,
            window_key,
        );

        let target = if share_this {
            &mut self.shared_raw
        } else {
            &mut self.raw
        };
        if target.len() != nsym {
            target.resize(nsym, [0.0; MAX_ROWS]);
        }
        let table = &self.tables[slot.index()];
        run_kernel(
            self.avx2,
            width,
            0,
            audio,
            time_offset_samples,
            self.sps,
            nsym,
            &table.data,
            target,
        );
        if share_this {
            run_kernel(
                self.avx2,
                EXTRA_WIDTH,
                nt,
                audio,
                time_offset_samples,
                self.sps,
                nsym,
                &table.extra,
                target,
            );
        }
        #[cfg(test)]
        {
            self.counters.kernel_passes += 1;
        }

        let source = if share_this {
            self.shared_key = Some(SharedKey {
                time_offset: time_offset_samples,
                base_frequency,
                audio: audio_key,
                window: window_key,
            });
            &self.shared_raw
        } else {
            &self.raw
        };
        self.out.clear();
        for row in &source[..nsym] {
            let mut mags = [0.0f64; NUM_TONES];
            mags[..nt].copy_from_slice(&row[..nt]);
            self.out.push(mags);
        }
        Ok(&self.out)
    }

    /// Build `slot`'s table (and, with `extra`, its bin-`num_tones` table)
    /// for `frequency` unless it already holds it.
    fn ensure_table(
        &mut self,
        slot: SweepSlot,
        frequency: f64,
        width: usize,
        extra: bool,
        window: &[f64],
        window_key: InputKey,
    ) {
        let sps = self.sps;
        let nt = self.num_tones;
        let wanted = Some((frequency.to_bits(), window_key));
        let table = &mut self.tables[slot.index()];
        if table.built_for == wanted && table.width == width && table.has_extra == extra {
            return;
        }
        if self.twiddles.len() != sps {
            let step = -2.0 * std::f64::consts::PI / sps as f64;
            self.twiddles = (0..sps)
                .map(|n| {
                    let a = step * n as f64;
                    Complex::new(a.cos(), a.sin())
                })
                .collect();
        }
        if table.data.len() != sps * width {
            table.data.resize(sps * width, 0.0);
        }
        table.width = width;
        build_table(
            frequency,
            window,
            &self.twiddles,
            sps,
            0,
            width,
            &mut table.data,
        );
        if extra {
            if table.extra.len() != sps * EXTRA_WIDTH {
                table.extra.resize(sps * EXTRA_WIDTH, 0.0);
            }
            build_table(
                frequency,
                window,
                &self.twiddles,
                sps,
                nt,
                EXTRA_WIDTH,
                &mut table.extra,
            );
        }
        table.has_extra = extra;
        table.built_for = wanted;
        #[cfg(test)]
        {
            self.counters.table_builds += 1;
        }
    }

    #[cfg(test)]
    pub(super) fn counters(&self) -> SweepToneCounters {
        self.counters
    }

    /// Bytes held by the kernel tables (capacity, not length).
    #[cfg(test)]
    pub(super) fn allocated_table_bytes(&self) -> usize {
        self.tables
            .iter()
            .map(|t| (t.data.capacity() + t.extra.capacity()) * std::mem::size_of::<f64>())
            .sum()
    }

    /// Force the baseline (non-AVX2) kernel build.
    #[cfg(test)]
    pub(super) fn force_baseline_kernel(&mut self) {
        self.avx2 = false;
    }

    #[cfg(test)]
    pub(super) fn uses_avx2(&self) -> bool {
        self.avx2
    }
}

/// Main-table width (`2 × rows`) for a tone count, rounded up to one of
/// the monomorphized kernel widths (8 or 16). Padding rows are real DFT
/// bins nobody reads, so any protocol with at most `NUM_TONES` tones is
/// served.
fn kernel_width(rows: usize) -> usize {
    debug_assert!(rows <= NUM_TONES);
    if rows <= 4 {
        8
    } else {
        2 * NUM_TONES
    }
}

#[cfg(target_arch = "x86_64")]
fn detect_avx2() -> bool {
    std::is_x86_feature_detected!("avx2")
}

#[cfg(not(target_arch = "x86_64"))]
fn detect_avx2() -> bool {
    false
}

/// Fill `data` (`sps × width`) with `K_b[m] = c[m] · tw[(b·m) mod sps]`
/// for bins `b = first_bin .. first_bin + width/2`, where
/// `c[m] = w[m] · exp(-j2π f m / fs)`, each `m` with its own `cos`/`sin`.
fn build_table(
    frequency: f64,
    window: &[f64],
    twiddles: &[Complex<f64>],
    sps: usize,
    first_bin: usize,
    width: usize,
    data: &mut [f64],
) {
    let rows = width / 2;
    debug_assert!(rows <= MAX_ROWS);
    let theta = -2.0 * std::f64::consts::PI * frequency / SAMPLE_RATE as f64;
    // idx[k] = ((first_bin + k) · m) mod sps, advanced incrementally.
    let mut idx = [0usize; MAX_ROWS];
    for (m, row) in data.chunks_exact_mut(width).enumerate().take(sps) {
        let p = theta * m as f64;
        let c = Complex::new(window[m] * p.cos(), window[m] * p.sin());
        for k in 0..rows {
            let z = c * twiddles[idx[k]];
            row[k] = z.re;
            row[rows + k] = z.im;
            idx[k] += (first_bin + k) % sps;
            if idx[k] >= sps {
                idx[k] -= sps;
            }
        }
    }
}

/// Dispatch to the kernel monomorphized for `width`; it writes bins
/// `first_bin .. first_bin + width/2` of each output row.
// rationale: one kernel call's full DSP context; a params struct would add
// a layer without simplifying the two call sites.
#[allow(clippy::too_many_arguments)]
fn run_kernel(
    avx2: bool,
    width: usize,
    first_bin: usize,
    audio: &[f64],
    offset: usize,
    sps: usize,
    nsym: usize,
    table: &[f64],
    out: &mut [[f64; MAX_ROWS]],
) {
    match width {
        EXTRA_WIDTH => {
            dispatch::<EXTRA_WIDTH>(avx2, first_bin, audio, offset, sps, nsym, table, out)
        }
        8 => dispatch::<8>(avx2, first_bin, audio, offset, sps, nsym, table, out),
        16 => dispatch::<16>(avx2, first_bin, audio, offset, sps, nsym, table, out),
        _ => unreachable!("table widths are 2, 8 or 16"),
    }
}

// rationale: see `run_kernel`.
#[allow(clippy::too_many_arguments)]
fn dispatch<const W: usize>(
    avx2: bool,
    first_bin: usize,
    audio: &[f64],
    offset: usize,
    sps: usize,
    nsym: usize,
    table: &[f64],
    out: &mut [[f64; MAX_ROWS]],
) {
    let (rows, _) = table.as_chunks::<W>();
    #[cfg(target_arch = "x86_64")]
    if avx2 {
        // SAFETY: `avx2` is true only when `is_x86_feature_detected!("avx2")`
        // returned true in `SweepToneBank::new` on this host, so the AVX2
        // build of the kernel body runs on a CPU that supports it.
        unsafe { kernel_avx2::<W>(first_bin, audio, offset, sps, nsym, rows, out) };
        return;
    }
    let _ = avx2;
    kernel_body::<W>(first_bin, audio, offset, sps, nsym, rows, out);
}

/// The AVX2 build of [`kernel_body`]: the same source, so the same per-lane
/// summation order, compiled with 256-bit vectors.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn kernel_avx2<const W: usize>(
    first_bin: usize,
    audio: &[f64],
    offset: usize,
    sps: usize,
    nsym: usize,
    table: &[[f64; W]],
    out: &mut [[f64; MAX_ROWS]],
) {
    kernel_body::<W>(first_bin, audio, offset, sps, nsym, table, out);
}

/// `out[s][first_bin + k] = |Σ_m x[off + s·sps + m] · K[m][k]|` for
/// `k < W/2`. Two symbols share each table-row read. Plain multiply and
/// add only.
#[inline(always)]
fn kernel_body<const W: usize>(
    first_bin: usize,
    audio: &[f64],
    offset: usize,
    sps: usize,
    nsym: usize,
    table: &[[f64; W]],
    out: &mut [[f64; MAX_ROWS]],
) {
    let table = &table[..sps];
    let mut s = 0;
    while s + 1 < nsym {
        let start = offset + s * sps;
        let xa = &audio[start..start + sps];
        let xb = &audio[start + sps..start + 2 * sps];
        let mut aa = [0.0f64; W];
        let mut ab = [0.0f64; W];
        for ((row, &a), &b) in table.iter().zip(xa).zip(xb) {
            for j in 0..W {
                aa[j] += a * row[j];
            }
            for j in 0..W {
                ab[j] += b * row[j];
            }
        }
        finish::<W>(&aa, first_bin, &mut out[s]);
        finish::<W>(&ab, first_bin, &mut out[s + 1]);
        s += 2;
    }
    if s < nsym {
        let start = offset + s * sps;
        let xa = &audio[start..start + sps];
        let mut aa = [0.0f64; W];
        for (row, &a) in table.iter().zip(xa) {
            for j in 0..W {
                aa[j] += a * row[j];
            }
        }
        finish::<W>(&aa, first_bin, &mut out[s]);
    }
}

/// Magnitudes of the `W/2` complex accumulators, as `Complex::norm` does.
#[inline(always)]
fn finish<const W: usize>(acc: &[f64; W], first_bin: usize, dst: &mut [f64; MAX_ROWS]) {
    let rows = W / 2;
    for k in 0..rows {
        dst[first_bin + k] = acc[k].hypot(acc[rows + k]);
    }
}
