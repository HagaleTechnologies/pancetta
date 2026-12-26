# SuperFox receive — clean-room algorithm and protocol spec

PAN-579. This file tells a contributor who has never read WSJT-X source what a
SuperFox transmission looks like on the air, how to find it, how its symbols
carry bits, what the bits mean, and how its check digits and one-time password
work. Every fact carries a source tag (see § Sources and tags). Facts that no
permitted source settles are listed in § Unknowns, each with a way to test it.

The spec adds no capability. README's capability table still lists SuperFox as
not supported (`README.md:393`), and that stays true until a decoder ships.

## Source attribution

Public prose (primary; no license stated, cited sparingly, not redistributed):

- [UG] "SuperFox User Guide", Joe Taylor K1JT, Steve Franke K9AN, Charlie
  Suckling DL3WDG, dated 2025-02-17, 3 pages.
  URL: https://wsjt.sourceforge.io/SuperFox_User_Guide.pdf
  Read end to end: 2026-12-26.
- [PERF] "SuperFox and FT8: Weak-Signal Performance", Joe Taylor K1JT and
  Steve Franke K9AN, dated 2024-09-06, 2 pages.
  URL: https://wsjt.sourceforge.io/SuperFox_Performance.pdf
  Read end to end: 2026-12-26.
- [QEX] "The FT4 and FT8 Communication Protocols", Franke, Somerville and
  Taylor, QEX July/August 2020. URL: https://wsjt.sourceforge.io/FT4_FT8_QEX.pdf
  Used only for the FT8 field encodings SuperFox reuses (28-bit standard call,
  58-bit nonstandard call, 15-bit grid, 71-bit free text) and FT8's own
  modulation parameters, all already implemented in pancetta.
- [RFC4226] and [RFC6238]: IETF HOTP and TOTP one-time-password standards.
  URLs: https://www.rfc-editor.org/rfc/rfc4226 and
  https://www.rfc-editor.org/rfc/rfc6238
- [LOOKUP3] Bob Jenkins, `lookup3.c`, public domain.
  URL: https://burtleburtle.net/bob/c/lookup3.c

In-repo prose (MIT/Apache-2.0 tree):

- [MSHV] `research/specs/catalog-mshv.md` § 8 (MSHV 2.76.1 Super Fox decoder
  catalog entry; GPL source read by an earlier Reader, prose only).
- [SURVEY] `research/experiments/2026-05-25-corpus-expansion-survey.md:29`
  (the outline "24 sync syms + 127 polar-code syms, OTP-authenticated"; it had
  no source when written; R1 below confirms both counts).
- [RESEARCH] PAN-579 research document, filed in the thoughts pool as
  `thoughts/shared/research/2026-12-26-PAN-579-operators-should-be-able-to-work-superfox-dxpeditions-so.md`.

GPL Reader pass (approved; see § Clean-room boundary):

- [R1] Reader pass R1. Details below.
- Origin: WSJT-X mainline (K1JT et al., upstream)
- Repository: https://sourceforge.net/p/wsjt/wsjtx/ci/master/tree/
  (git `https://git.code.sf.net/p/wsjt/wsjtx`, branch `master`, commit
  `b4f9a431bcf6449df8f37b56de79d48b665b044c`, committed 2025-02-04)
- Files (traceability only; NOT quoted):
  `lib/superfox/sfrx_sub.f90`, `lib/superfox/sfox_mod.f90`,
  `lib/superfox/qpc_sync.f90`, `lib/superfox/qpc_decode2.f90`,
  `lib/superfox/sfox_demod.f90`, `lib/superfox/qpc_likelihoods2.f90`,
  `lib/superfox/qpc_snr.f90`, `lib/superfox/sfox_ana.f90`,
  `lib/superfox/twkfreq2.f90`, `lib/superfox/sfox_remove_ft8.f90` (header
  and structure only), `lib/superfox/sfox_remove_tone.f90`,
  `lib/superfox/sfox_unpack.f90`, `lib/superfox/sfox_pack.f90`,
  `lib/superfox/sftx_sub.f90`, `lib/superfox/sfox_gen_gfsk.f90`,
  `lib/superfox/sfox_wave_gfsk.f90`, `lib/superfox/superfox_qpc_2.txt`
  (bit-packing design note), `lib/superfox/qpc/np_qpc.c`,
  `lib/superfox/qpc/np_qpc.h`, `lib/superfox/qpc/qpc_fwht.c` (header only),
  `lib/superfox/qpc/nhash2.c` (header and entry point only),
  `lib/superfox/qpc/qpc_n127k50q128.c` (license header only; the table values
  were NOT read), `lib/decoder.f90` (the SuperFox dispatch branch only),
  `Network/FoxVerifier.hpp`, `Network/FoxVerifier.cpp`,
  `widgets/mainwindow.cpp` (OTP generation, `sfox_tx` and the Hound-side
  verify branch only), `NEWS` (the 2.7.0 release-note section on SuperFox and
  OTP).
- Also read in the same repository, under a different license:
  `otpgenerator.cpp` and `otpgenerator.h`, MIT, (c) 2023 Dominik Chrastecky,
  from `RikudouSage/QtOneTimePassword`. Not GPL; recorded so the OTP facts are
  traceable.
- License: GPL-3.0 (WSJT-X). `lib/superfox/qpc/qpc_n127k50q128.c` carries a
  stricter notice of its own: its author says it is not free software, that
  only WSJT-X may use it, and that any derived work needs his written
  permission (see § Coding, R1, and Unknown U2).
- Reader date: 2026-12-26
- Reader: the catalyst-agent session that ran the PAN-579 implement phase
  on 2026-12-26 (model Claude Opus 5.5). It is also the author of this spec,
  which Tony's rule permits (see § Clean-room boundary). Its copies of the
  GPL files lived only in that session's ephemeral container.
- Reader thread: clean-room extraction (prose only)

Reader pass R2 (validation corrections, 2026-12-26):

- [R2] A second reading of the same pinned commit, made to check findings
  from the PAN-579 validation report.
- Files (traceability only; NOT quoted), all already listed under R1:
  `lib/superfox/sfox_demod.f90`, `lib/superfox/sfox_unpack.f90`,
  `lib/superfox/qpc_decode2.f90` (the frequency shift before demodulation
  only), `lib/superfox/twkfreq2.f90`, `lib/superfox/sfrx_sub.f90` (the
  decode call and the reported frequency only), `lib/superfox/sfox_mod.f90`
  (parameter definitions only).
- [MSHV-NOTES] Also read: MSHV `README.txt`, the release-note section for
  version 2.76.1 (2025-02-25), LZ2HV,
  https://github.com/LZ2HV/MSHV/blob/main/README.txt. Prose release notes in
  a GPL repository; paraphrased, NOT quoted. No MSHV source file was opened.
- License: GPL-3.0 (WSJT-X); MSHV is GPL as well.
- Reader date: 2026-12-26
- Reader: the catalyst-agent session that ran the PAN-579 remediate phase on
  2026-12-26 (model Claude Opus 5.5), also the editor of this spec's
  corrections. Its copies of these files lived only in that session's
  ephemeral container.
- Reader thread: clean-room extraction (prose only)

## Sources and tags

A sentence ending in a tag states a fact from that source. `[UG p.N]` and
`[PERF p.N]` give the PDF page. `[R1: file]` and `[R2: file]` name the WSJT-X
file the Reader took the fact from, for traceability only; nothing from that
file is quoted. `[MSHV-NOTES]` marks a paraphrase of MSHV's release notes.
`[derived]` marks arithmetic on tagged facts, with the inputs named. A
statement with no tag is this spec's own guidance or decision and says so.

## Clean-room boundary

- Decision on record: Tony's decision of 2026-12-23, relayed on the PAN-579
  ticket, applies the clean-room process of `docs/PROVENANCE.md` to SuperFox
  receive. One contributor may read the GPL source and write the prose spec.
  A different contributor, who has not read that source, implements from the
  spec alone. The spec must contain no source code, tables or comments taken
  from a GPL project.
- This file holds prose only. It has no code blocks, no reproduced arrays and
  no quoted comments. Where WSJT-X holds a value-level table the public prose
  does not publish (the sync symbol positions, the polar code's
  information-position map and frozen-symbol values, the dither schedules and
  random seeds), this spec withholds it and lists it in § Unknowns with a test.
  Single scalar parameters (a symbol length, a hash seed, a threshold) are
  stated in prose, because an interoperable receiver cannot work without
  them. The basis is the clean-room firewall of `docs/PROVENANCE.md` item 3
  (a Reader writes a prose-only spec from the GPL peer; a different
  implementer writes the code from the spec alone), as Tony's decision
  applies it to SuperFox. `docs/PROVENANCE.md` item 2 does not cover these
  values: it covers FT8 constants published in the QEX paper, and every
  SuperFox value tagged [R1] here comes from the Reader pass, not from public
  prose. Where to draw the line between a stated scalar and a withheld table
  is this spec's decision S1.
- The decoder implementer must not open any file listed under [R1] or [R2]
  above, any other WSJT-X, JTDX or MSHV source, or the Reader's scratch
  material. They may use: this spec; [UG], [PERF], [QEX], the RFCs and
  [LOOKUP3]; pancetta's own MIT/Apache code; and recordings.
- Agent sessions share the name catalyst-agent, so the name alone cannot show
  that the implementer differs from the Reader. The decoder ticket's
  implementer must be a different person or a fresh agent session that never
  held any [R1] file in its context. It states that in the `clean-room`
  header affirmation `docs/PROVENANCE.md` item 3 requires, naming its own
  ticket, phase and date, and the decoder PR's review checks that its diff
  and session cite no WSJT-X, JTDX or MSHV source path.
- The message field layouts in § Message layout are written in this spec's
  own words and bit numbering, under the same item 3 basis. They are protocol
  facts every interoperable receiver must share. They are like the FT8
  message schema that item 2 covers, but item 2 does not reach them, because
  no public prose publishes them.

## 1. Waveform

Public sources:

- A SuperFox station sends one full-power, constant-envelope signal 1512 Hz
  wide, in place of the old Fox's up to five concurrent FT8 signals of 50 Hz
  each [UG p.1].
- The lowest tone is transmitted at 750 Hz audio [UG p.1].
- The tone spacing is "nearly twice that of FT8" [PERF p.2]. FT8's tone
  spacing is 6.25 Hz [QEX].
- The SuperFox decoder uses only noncoherent demodulation of the transmitted
  symbols [PERF p.2].
- On AWGN and on the ITU Mid-latitude Moderate channel (Doppler spread 0.5 Hz,
  differential delay 1 ms), single-stream FT8 decodes signals 3 to 4 dB weaker
  than SuperFox [PERF p.1]. Splitting FT8 into 2, 3, 4 or 5 streams costs each
  stream 6, 9.5, 12 or 14 dB, so SuperFox wins against every multi-stream
  Fox [PERF p.2]. At a SuperFox SNR of -14 dB on the MM channel the decode
  probability is above 90 % [PERF p.2].

Reader findings (R1, 2026-12-26):

- Sample-rate frame: the receiver works on 15 s of audio at 12 000 samples/s,
  the same capture FT8 uses [R1: sfrx_sub, sfox_mod].
- Symbol length: 1024 samples at 12 kHz, so 85.333 ms per symbol and a baud
  rate of 11.71875 symbols/s [R1: sfox_mod, qpc_sync, sfox_gen_gfsk].
- Tone spacing equals the baud rate: 12 000 / 1024 = 11.71875 Hz (modulation
  index 1) [R1: sfox_gen_gfsk, qpc_sync]. That is 1.875 times FT8's spacing,
  which matches "nearly twice" in [PERF p.2] [derived: 11.71875 / 6.25].
- Alphabet: 129 tones. Tone 0, the lowest, carries only sync symbols. A data
  symbol with value v (0 to 127, 7 bits) is sent on tone v + 1, so data never
  uses tone 0 [R1: sftx_sub, sfox_gen_gfsk, sfox_demod].
- Occupied span: 129 tones at 11.71875 Hz is 1511.7 Hz, which matches the
  public 1512 Hz [derived: R1 tone count and spacing against UG p.1].
- Frame length: 151 channel symbols, 24 sync and 127 data, which confirms the
  [SURVEY] counts [R1: sfrx_sub, sftx_sub]. 151 symbols last 12.885 s
  [derived].
- Tone frequencies on transmit: tone k sits at 750 Hz + k x 11.71875 Hz, so
  the top data tone is near 2250 Hz [R1: sfox_wave_gfsk] [derived]. The
  transmitter always places tone 0 at 750 Hz; only rig and dial offsets move
  it at the receiver [R1: sfox_wave_gfsk].
- Modulation: continuous-phase GFSK with modulation index 1. The frequency
  pulse is the same Gaussian-filtered rectangular pulse FT8 uses, but with
  bandwidth-time product BT = 8 instead of FT8's BT = 2 [QEX], so transitions
  between tones are much sharper than FT8's [R1: sfox_gen_gfsk,
  sfox_wave_gfsk].
- Edges: the transmit buffer adds one guard symbol period before the first
  symbol and one after the last. Each guard is silent except for a
  raised-cosine amplitude ramp one eighth of a symbol long (128 samples at
  12 kHz, about 10.7 ms) next to the signal, so the envelope is constant
  everywhere except these two short ramps [R1: sfox_gen_gfsk,
  sfox_wave_gfsk]. Whether the guard symbol shifts the on-air start of
  symbol 1 is Unknown U3.
- Because exactly one tone sounds at a time, the envelope is constant, which
  is the property [UG p.1] states [derived].

## 2. Slot structure and sync

Public sources:

- Hounds decode SuperFox in even reception intervals, those starting at 00 s
  and 30 s of each UTC minute, and decode normal FT8 in odd intervals
  [UG p.1]. The Fox therefore owns the even 15 s slots and Hounds transmit
  normal FT8 in the odd slots, on the same 15 s grid as FT8 [UG p.1].
- The decoder responds to SuperFox signals within plus or minus F Tol of the
  selected lowest-tone frequency, normally 750 Hz [UG p.1].

Reader findings (R1, 2026-12-26):

- The 2.7.0 release notes advise keeping the receive frequency near the sync
  frequency, for example 750 Hz plus or minus 50 Hz, and say that switching
  to SuperHound mode sets the receive frequency to 750 Hz and restores the
  previous one afterwards [R1: NEWS].
- In SuperHound mode with SuperFox enabled, WSJT-X runs the SuperFox decoder
  in place of the FT8 decoder on even slots. It runs once per slot, on the
  final decode pass, over the whole 15 s buffer; there is no early decode
  [R1: decoder.f90].
- Sync symbols: 24 of the 151 symbol positions are sync symbols. Every sync
  symbol is sent on tone 0 (750 Hz nominal). The positions are fixed and
  irregularly spaced. The first symbol of the frame is a sync symbol, all 24
  lie within the first 89 positions, and the last 62 positions are all data
  [R1: sftx_sub, qpc_decode2]. The exact position list is a value-level
  table and is withheld (Unknown U1). It can be measured from one clean
  recording, because data symbols never use tone 0.
- Nominal timing: the receiver assumes symbol 1 starts 0.5 s after the slot
  boundary, as in FT8, and searches start-time offsets within plus or minus
  1.5 s of that [R1: qpc_sync, sfox_demod].
- Frequency acquisition, step 1 (coarse): take the first 9 s of the analytic
  (complex, negative frequencies removed) signal, compute one long FFT
  (resolution 1/9 Hz), form the power spectrum, smooth it four times with a
  three-point 1-2-1 kernel, and pick the strongest bin within plus or minus
  F Tol of the selected frequency. Because 24 of 151 symbols sit on tone 0
  while data spreads over 128 tones, tone 0 is the strongest spectral line
  [R1: qpc_sync, sfox_ana] [derived].
- Frequency acquisition, step 2 (refine): replace the peak with the
  power-weighted centroid of the spectrum within plus or minus one tone
  spacing of it. The result, minus 750 Hz, is the frequency offset of the
  signal [R1: qpc_sync].
- Time acquisition: keep only the spectrum within plus or minus one tone
  spacing of the refined sync frequency, shift it to 0 Hz, inverse-transform
  it to a complex baseband series decimated by 16 (750 samples/s, 64 samples
  per symbol), and build its running sum. For each candidate start lag (one
  decimated sample, 1.33 ms, per step, across plus or minus 1.5 s) add up, over
  the 24 sync positions, the squared magnitude of the complex sum across that
  symbol. That is coherent within a symbol and noncoherent across symbols. The
  lag with the largest total is the time estimate [R1: qpc_sync].
- Sync quality: the sync SNR is the peak total minus the mean of the lag
  curve, divided by its standard deviation, both taken over lags at least
  one symbol away from the peak. The decoder uses it to decide how hard to
  search (see § Coding, retries) [R1: qpc_sync, qpc_decode2].
- Reported values: a decode reports the refined sync-tone frequency in Hz
  (750 plus the offset) and the start-time offset relative to the nominal
  0.5 s [R1: sfrx_sub, sfox_unpack].

Interference handling before sync (R1, 2026-12-26):

- Ordinary FT8 removal: before the SuperFox search, WSJT-X looks for ordinary
  FT8 signals in the even slot (stations calling out of turn), decodes them
  with an FT8 decoder, and subtracts their reconstructed waveforms from the
  audio [R1: sfox_remove_ft8, header and structure only]. Pancetta already
  has FT8 decode and subtraction; how it reuses them is a decoder-ticket
  choice.
- Steady-carrier removal: in the analytic signal, find the strongest
  spectral line from 50 Hz below the sync frequency to 1550 Hz above it,
  refine it by centroid, and measure its RMS spectral width over plus or
  minus one tone spacing. If the width is under 2.5 Hz the line is a carrier
  (a birdie), not SuperFox. It is removed by mixing it to 0 Hz, narrow
  low-pass filtering, mixing back and subtracting. At most one carrier is
  removed per slot [R1: sfox_remove_tone, sfrx_sub]. WSJT-X marks this step
  as needing testing [R1: sfrx_sub].

## 3. Coding

Public sources:

- Noncoherent demodulation only [PERF p.2]. No public prose names the channel
  code. A third-party README cited in [RESEARCH] § 3 describes the polar-code
  tables as "not free software".

Reader findings (R1, 2026-12-26):

- Code family: a q-ary polar code designed by Nico Palermo, IV3NWV, with
  alphabet size 128 (7-bit symbols), mother length 128 symbols, 50
  information symbols, shortened by one symbol to 127 transmitted symbols.
  WSJT-X calls it the (127,50) Q=128 polar code [R1: superfox_qpc_2.txt,
  np_qpc.h, sftx_sub].
- Information budget: 50 symbols of 7 bits is 350 bits. The first 47 symbols
  carry the 329-bit payload and the last 3 carry a 21-bit check value
  [R1: superfox_qpc_2.txt, sfox_pack]. See § 5 for the check value.
- Symbol order into the encoder: the 50-symbol information vector (payload
  symbols first, check symbols last) is reversed before encoding, so the
  encoder's first information symbol is the last check symbol
  [R1: sfox_pack]. The decoder output is reversed back before the check
  [R1: qpc_decode2].
- Encoder structure: the 50 information symbols are placed into 50 of the 128
  input positions by a fixed position map. The other 78 input positions are
  frozen and hold fixed symbol values, which are not necessarily zero. The
  128-symbol input then passes through 7 butterfly stages. In stage s
  (s = 0 to 6) each pair of positions i and i + 2^s, where bit s of i is 0,
  is updated by replacing the symbol at the higher position with the bitwise
  XOR of the two 7-bit symbols; the lower one is unchanged. This is the
  Arikan polar transform applied over 7-bit symbols with XOR as the group
  operation [R1: np_qpc.c]. The position map and the frozen values are a
  value-level table (Unknown U2).
- Shortening: position 0 never changes during the transform, so codeword
  symbol 0 equals input symbol 0, which is frozen. The transmitter drops
  codeword symbol 0 and sends codeword symbols 1 to 127 in order. The
  receiver treats symbol 0 as known with certainty at its frozen value
  [R1: np_qpc.c, sftx_sub]. WSJT-X's comments call this puncturing; it
  behaves as shortening because the dropped value is known.
- Channel mapping: codeword symbols 1 to 127 fill the 127 data positions of
  the frame in order, skipping sync positions; value v goes on tone v + 1
  [R1: sftx_sub].
- Demodulation: shift the signal so the data tones line up with FFT bins, cut
  each of the 151 symbols at the acquired timing, and take a 1024-point FFT
  per symbol with no window, keeping the power in the 128 data-tone bins
  [R1: sfox_demod, qpc_decode2, twkfreq2]. Normalise all power values by
  their median [R1: sfox_demod].
- Birdie suppression in the symbol spectra, as the pinned routine does it.
  Number the 128 bins of a symbol spectrum by data value, 0 to 127, so bin v
  holds tone v + 1 [R2: qpc_decode2, twkfreq2, sfox_demod]. The routine scans
  152 spectrum columns: the 151 symbols, sync symbols included, plus an
  all-zero column for the dropped codeword symbol 0. In each column it finds
  the strongest bin among bins 1 to 127; bin 0, next to the sync tone, is
  never searched. It then records each peak one bin low: a peak found in bin
  k adds one to the counter of bin k - 1. The counter of bin 0, which
  therefore holds the peaks found in bin 1, is cleared. Every bin whose
  counter exceeds 12 is flattened to the median level (1 after the
  normalisation above) in every column [R2: sfox_demod]. So an isolated
  carrier in bin 6 that is the peak in 13 symbols flattens bin 5 and leaves
  bin 6 untouched, and peaks found in bin 1 are never acted on [derived:
  R2 indexing].
- Wideband interference, from the same counters: total the counters over
  every run of 4 adjacent counter positions h to h + 3 (h = 0 to 123), which
  holds the peaks found in bins h + 1 to h + 4. If the largest total exceeds
  20, flatten 8 bins the same way: bins h - 1 to h + 6 when h is 1 or more,
  bins 0 to 7 when h is 0, and bins 120 to 127 when h - 1 would pass 120
  [R2: sfox_demod]. Measured in the bins where the peaks were found, the
  block reaches two bins below the run and two bins above it, except at the
  two edges [derived: R2 indexing].
- A pancetta receiver follows both rules exactly as written above, one-bin
  offset included (this spec's decision S5). The offset leaves an isolated
  interfering bin in place and is probably unintended, but it also means
  peaks found in bin 1, two tones above the sync tone, are never treated as
  interference, which may matter for strong signals whose sync tone leaks
  into nearby bins [derived: R2 indexing]. U12 tests a same-bin variant
  before any departure.
- Then drop the 24 sync symbols, leaving a 127 x 128 power matrix, and
  normalise by its median again [R1: sfox_demod].
- Optional frequency smoothing: each symbol's 128 powers may be smoothed
  across neighbouring bins with centre weight 1 and side weight b. The
  decoder tries b = 0, 0.4, 0.5 and 0.6 in turn, which helps on paths with
  Doppler spread [R1: qpc_decode2].
- Likelihoods: for each symbol, the probability of value v is proportional
  to exp(L x S(v)), where S(v) is the normalised power in v's bin and
  L = (E/(E+1))/N with assumed symbol SNR E = 3.16 (about 5 dB) and noise
  level N = 1. Each symbol's 128 probabilities are scaled to sum to 1
  [R1: qpc_likelihoods2, qpc_decode2].
- Decoding: successive-cancellation decoding on 128-ary probability vectors,
  recursive over the butterfly structure. For a block split into a lower and
  an upper half: (a) the upper half's input is decoded first, from the
  XOR-convolution of the lower and upper halves' probability vectors; (b)
  with the upper half decided, the lower half's probability is the product of
  its own vector and the upper vector re-indexed by XOR with the decision;
  (c) the lower half is decoded; (d) the upper half's codeword values are
  updated by XOR with the lower half's. XOR-convolution of two 128-point
  probability vectors is computed with the fast Walsh-Hadamard transform:
  transform both, multiply pointwise, transform back, divide by 128. At a
  single symbol, a frozen position takes its known value and an information
  position takes the most probable value. Products that sum to zero fall back
  to a uniform vector [R1: np_qpc.c, qpc_fwht.c header]. Because of the
  butterfly orientation above, decisions run from the highest input position
  to the lowest, the reverse of the textbook order [derived].
- Cost: one decode takes about 5 ms on a current x86 PC, in a fixed
  time, and always returns a candidate; the check value then rejects all but
  about one in two million false candidates [R1: superfox_qpc_2.txt]
  [derived: 2^21 is about 2.1 million].
- Acceptance: a candidate is accepted when its check value matches (§ 5) and
  its estimated SNR is at least -16.5 dB. A candidate that passes the check
  but fails the SNR test ends the search with no decode [R1: qpc_decode2].
- SNR estimate: sum the normalised power at the decoded value's bin over the
  127 data symbols, divide by 127, convert to dB, subtract 10 log10(127)
  (about 21.04 dB), and subtract a further 4 dB [R1: qpc_snr]. The -4 dB term
  is an empirical calibration; whether it matches WSJT-X's reported SNR on
  real signals is Unknown U10.
- Attempt sequence, nested in this order [R1: qpc_decode2, sfrx_sub]:
  (1) the outer loop walks a 10 x 10 grid of frequency and time offsets
  around the sync estimate: frequency from -2.5 to +2.0 Hz in 0.5 Hz steps,
  time from -5 to +4 steps of 8/1024 s (7.8125 ms, about 1/11 of a symbol),
  starting at the estimate and moving outward. The grid is walked only when
  the sync SNR is at least 4; otherwise only the estimate is tried.
  (2) For each offset, the four smoothing weights in turn.
  (3) For each smoothing weight, up to D decoding attempts with different
  probability inputs. Attempt 1 uses probabilities simply proportional to
  the normalised powers (the strong-signal metric). Attempt 2 uses the
  exponential likelihoods above. Attempts 3 to D perturb the exponential
  likelihoods: every probability above 0.5 is left alone, each smaller one is
  scaled by (1 + u) with u uniform in -1 to +1, and each symbol is
  renormalised. The random generator restarts from a fixed seed for each
  smoothing weight, so the decoder is deterministic.
  D applies only at the first offset; every later offset gets attempt 1
  only. WSJT-X's SuperFox decoder runs at depth 3, which sets D = 100. The
  search stops at the first candidate whose check value matches.
- The visiting order of the grid and the seed values are tuning tables and
  are withheld; an implementer chooses their own.
- License notice on the code tables: the file that defines the position map
  and frozen values says it is not free software, that only WSJT-X may use
  it, and that any derived work needs its author's written permission. The
  same notice says the file is published to document the encoding, so that
  anyone can decode SuperFox signals [R1: qpc_n127k50q128.c license
  header]. The Reader did not read the values.
  This is a licensing question beyond the GPL firewall; see Unknown U2 and
  § Decisions.

## 4. Message layout

Public sources:

- A standard SuperFox message carries up to 9 Hound callsigns. Up to four
  Hounds get numerical signal reports to start a QSO and the rest get RR73 to
  confirm a logged QSO [UG p.3].
- With More CQs checked, every SuperFox message also carries a CQ [UG p.3].
- A stand-alone CQ message may carry free text, and free text, at most 26
  characters, may also go with a message to up to four Hounds carrying
  reports or RR73s [UG p.3].
- If SuperFox uses a compound callsign, a Hound may first decode only the
  base callsign [UG p.2] (Unknown U5).
- SuperFox does not make robotic QSOs [UG p.1].
- In WSJT-X, SuperFox is a special-activity setting inside FT8 mode, not a
  separate mode [R1: mainwindow.cpp]. A Hound's contacts are therefore logged
  as FT8, which also matches the Hound's own FT8 transmissions [derived].

Reader findings (R1, 2026-12-26):

Bit numbering in this section is this spec's own. The payload is 329 bits,
numbered 1 to 329. Bit 1 is the most significant bit of payload symbol 0;
payload symbol j (0 to 46) holds bits 7j + 1 to 7j + 7, most significant
first [R1: sfox_pack, sfox_unpack]. Field encodings named c28, c58, g15 and
t71 are the FT8 encodings of [QEX]: 28-bit standard callsign, 58-bit
11-character callsign, 15-bit grid and 71-bit 13-character free text. Pancetta
already implements them: `pack28` (`pancetta-ft8/src/encoder.rs:975`),
`encode_free_text` (`pancetta-ft8/src/encoder.rs:912`), `pack58`
(`pancetta-ft8/src/message.rs:1846`), `unpack28`
(`pancetta-ft8/src/message.rs:2363`) and `unpackgrid`
(`pancetta-ft8/src/message.rs:2475`).

Fields in every message type [R1: superfox_qpc_2.txt, sfox_pack,
sfox_unpack]:

- Bits 327 to 329: the message type, a 3-bit unsigned number. Only types 0,
  2 and 3 are defined for receive. A frame of type 1 or 4 to 7 that passes
  the check must be reported as undecodable and never passed to the QSO
  engine. (The R1 receiver has no branch for these types and parses them as
  type 0, which would show invented Hound lines for a type 1 frame
  [R1: sfox_unpack].) This rule is this spec's guidance.
- Bits 307 to 326: the one-time password, a 20-bit unsigned number holding
  the 6-digit decimal code. 0 means the Fox sent no password (§ 5).
- Bit 306: the More CQs flag.

Type 0, standard message [R1: superfox_qpc_2.txt, sfox_pack, sfox_unpack]:

- Bits 1 to 28: the Fox callsign, c28.
- Bits 29 to 280: nine Hound callsign slots of 28 bits each. Slot i
  (1 to 9) occupies bits 28i + 1 to 28i + 28.
- Slots 1 to 5 are acknowledged with RR73; no report field is sent for them.
- Bits 281 to 300: four 5-bit report fields, for slots 6, 7, 8 and 9 in
  that order.
- Bits 301 to 305: unused.
- The transmitter fills slots 1 to 5 with up to five RR73 Hounds and slots 6
  to 9 with up to four report Hounds, at most nine in total.
- Unused Hound slots carry the c28 value of the placeholder callsign
  `QU1RKS` (pack it with pancetta's own c28 packer). A receiver skips a slot
  holding that value or 0.

Report fields (types 0 and 2) [R1: sfox_pack, sfox_unpack]:

- A 5-bit unsigned value n. n = 31 means RR73. Any other n means a report of
  n - 18 dB, shown with a sign and two digits.
- The transmitter clamps reports to -18 to +12 dB. The design note says
  unused report fields are 0 and calls that -20 dB, but the receiver shows
  0 as -18; this spec follows the receiver.

Type 1, Fox with a compound callsign [R1: superfox_qpc_2.txt, sfox_pack,
sfox_unpack]:

- The design note defines a variant with a 58-bit Fox callsign and room for
  eight Hounds. The R1 transmitter never produces type 1 and the R1 receiver
  has no special handling for it. Treat type 1 as reserved and drop it as
  the type rule above says (Unknown U4).

Type 2, free text with up to four Hounds [R1: superfox_qpc_2.txt, sfox_pack,
sfox_unpack]:

- Bits 1 to 28: the Fox callsign, c28.
- Bits 29 to 140: four Hound slots, slot i at bits 28i + 1 to 28i + 28.
- Bits 141 to 160: four report fields; field i belongs to slot i. They
  default to RR73 (all ones).
- Bits 161 to 231 and 232 to 302: two t71 free-text fields of 13 characters
  each, joined into 26 characters. The transmitter pads short text with `.`
  and the receiver strips trailing `.` characters.
- Bits 303 to 305: unused.
- Unused Hound slots are 0 (no placeholder fill in this type).

Type 3, CQ with grid and free text [R1: superfox_qpc_2.txt, sfox_pack,
sfox_unpack]:

- Bits 1 to 58: the Fox callsign as 11 characters in base 38, first character
  most significant, over the FT8 58-bit callsign alphabet of [QEX] (space,
  digits, letters, slash).
- Bits 59 to 73: the Fox grid, g15.
- Bits 74 to 144 and 145 to 215: two t71 free-text fields, joined and
  stripped as in type 2.
- Bits 216 to 305: unused.
- With no free text, the transmitter fills bits 74 to 297 with seven 32-bit
  words, each holding the placeholder `QU1RKS` c28 value as a 32-bit number. A
  receiver that finds that value in bits 74 to 105 shows no free text.

Display rules [R1: sfox_unpack]:

- One output line per Hound: `<Hound> <Fox> RR73` or `<Hound> <Fox> <report>`
  [R1: sfox_unpack, superfox_qpc_2.txt]. So the content of an old-style
  type 0.1 frame such as `K1ABC RR73; W9XYZ <KH7Z> -08` (the example in
  pancetta's own `CHANGELOG.md:177`) shows as two lines, one per Hound
  [derived].
- The two CQ rules below apply only to the layouts that have Hound slots,
  types 0 and 2. Type 3 has no Hound slots: the receiver shows its own lines
  and goes straight to the password step, skipping both rules
  [R2: sfox_unpack].
- In types 0 and 2, a Hound slot may hold a CQ token (c28 can encode CQ);
  the receiver shows `CQ <Fox>` at most once.
- In types 0 and 2, if the More CQs bit is set and no slot held a CQ, the
  receiver adds a `CQ <Fox>` line. A type 3 frame never gets this extra
  line, whatever its More CQs bit says, because it already shows its own CQ
  with the grid [R2: sfox_unpack].
- Type 3 shows `CQ <Fox> <grid>` and then the free text on its own line if
  it is not empty. Type 2 shows the free text line and the up to four Hound
  lines.
- With OTP display on, the receiver adds `$VERIFY$ <Fox> <code>` for every
  message type, type 3 included, with the code zero-padded to 6 digits (§ 5)
  [R2: sfox_unpack].

Version compatibility [R1: NEWS]: from 2.7.0-rc7 on, unused payload fields
are filled with fixed nonzero values, and the release notes warn that rc6 and
earlier cannot decode rc7 and later transmissions. A receiver built from this
spec targets the rc7-and-later layout.

## 5. Check digits and authentication

Public sources:

- Each transmission includes a one-time password (OTP) that receiving
  software can use to check that the SuperFox is legitimate, so pirate
  transmissions can be recognised [UG p.1]. What a server match actually
  shows is narrower; see "What a match shows" below.
- The decoder tests the OTP; if it was valid at the time of transmission,
  the SuperFox callsign is marked "verified" [UG p.2].
- Automatic verification sends the received OTP to a dedicated server, by
  default `https://www.9dx.cc`. It needs internet access and the OpenSSL
  libraries on the Hound's computer [UG p.2].
- Offline, the operator can show OTP messages, for example
  `$VERIFY$ DL3WDG 687863`, and check later by entering callsign, date and
  time into a browser URL of the form
  `https://www.9dx.cc/check/DL3WDG/2024-12-22T16:54:30Z` [UG p.2].
- The Northern California DX Foundation issues keys ahead of time to
  approved DXpeditions and makes them known to the default server;
  requests go through `https://ncdxf.org` [UG p.2 to p.3]. Only the Fox
  set-up asks for a key; the Hound set-up asks for none [UG p.1 to p.2].

Reader findings (R1, 2026-12-26):

Check digits (21-bit CRC):

- The check value is Bob Jenkins's `hashlittle` hash from [LOOKUP3], computed
  over 47 bytes, one per payload symbol in order, each byte holding the 7-bit
  symbol value (0 to 127), with initial value 571. The low 21 bits of the
  32-bit result are the check value [R1: sfox_pack, qpc_decode2, nhash2.c
  header and entry point]. WSJT-X's copy is a renamed `hashlittle` with the
  same initialisation [R1: nhash2.c].
- The 21 bits are split into three 7-bit symbols, most significant first,
  placed as information symbols 47, 48 and 49 before the order reversal of
  § 3 [R1: sfox_pack].
- On receive, the decoded 50 symbols are reversed back, the hash is recomputed
  over symbols 0 to 46, and the decode is accepted only if its low 21 bits
  equal the 21 bits read from symbols 47 to 49 (and the SNR test of § 3
  passes) [R1: qpc_decode2].
- [LOOKUP3] is public domain, so the implementer may use it directly. A test
  vector from a recorded frame is still needed (Unknown U2 covers decoding a
  first frame).

One-time password:

- Derivation: the OTP is a standard TOTP [RFC6238]: HOTP [RFC4226] with
  HMAC-SHA1, a 30-second time step counted from the Unix epoch, and 6 decimal
  digits [R1: otpgenerator.cpp (MIT), mainwindow.cpp]. The Fox's secret is a
  16-character base32 seed (80 bits) entered in its settings; without a valid
  seed the Fox sends 000000 [R1: mainwindow.cpp].
- When it is computed: the Fox computes the code when it builds each
  SuperFox transmission and puts it in payload bits 307 to 326 (§ 4)
  [R1: mainwindow.cpp, sfox_pack].
- What a match shows: a TOTP code is computed from the secret and the
  30-second time step only [RFC6238 § 4]; the message content is not an
  input [R1: otpgenerator.cpp, sfox_pack]. A server answer of VERIFIED
  therefore shows only that the received 6-digit code equals the code the
  server expects for that Fox callsign and time [UG p.2] [derived]. It does
  not show that the station sending the received audio holds the key. A
  station that relays a genuine frame's audio live, in the same slot, passes
  the check (U7). A frame or code replayed in a later slot passes only if
  the server accepts neighbouring time steps (U6): each 30 s step holds one
  even slot, and the code can be read only after that slot's frame has
  ended, so a copied code cannot reach the air again within its own step
  [derived: UG p.1 slot timing, § 1 frame length]. A guessed code matches
  about once in a million tries, more often if the server accepts
  neighbouring steps (U6). It does not authenticate the decoded message
  either: the Hound list, reports and free text are not covered [derived:
  RFC6238 inputs against the R1 payload]. A pancetta display should say
  that the code matched, not that the station or the message is
  authenticated (guidance for the follow-up ticket).
- Receiver display: the code shows zero-padded to 6 digits as
  `$VERIFY$ <Fox> <code>` [R1: sfox_unpack]. A code of 000000 is never sent
  to the server [R1: mainwindow.cpp].
- Receiver verification: an HTTPS GET to
  `<base>/check/<Fox call, percent-encoded>/<ISO-8601 UTC timestamp>/<code>.text`,
  where the base defaults to `https://www.9dx.cc` and is configurable, and the
  timestamp is the decoded slot's start time. A 2xx response whose body ends
  in ` VERIFIED` marks the Fox verified; one ending in ` INVALID` marks it
  invalid. The default timeout is 5 s [R1: FoxVerifier.cpp, FoxVerifier.hpp,
  mainwindow.cpp]. The browser URL in [UG p.2] is the same path without the
  code and suffix.
- Key material at the receiver: none. WSJT-X holds no key for verifying;
  every Hound-side check is a server round trip [R1: FoxVerifier.cpp,
  mainwindow.cpp]. This settles research unknown 6 for WSJT-X. The MSHV note
  below explains why the [MSHV] catalog's key claim does not reopen it, and
  U8 checks MSHV's Super Fox frames on the air.
- Old-style Fox: the same OTP system also covers ordinary FT8 Fox-and-Hound,
  where the Fox sends the code inside an FT8 message of the form
  `<call>.<6 digits>` [R1: NEWS, mainwindow.cpp]. That is outside this spec
  but uses the same verifier.

Premise correction (ticket wording): the ticket's follow-up item says
"digital-signature display". WSJT-X's own design note does label the 20-bit
field a digital signature [R1: superfox_qpc_2.txt], which is probably where
the term came from. The field carries a TOTP code, not a cryptographic
signature over the message [R1: sfox_pack, otpgenerator.cpp]. The guide
calls it a one-time password and names no signature algorithm [UG p.1 to
p.2]. The follow-up is "OTP display and verification".

MSHV note: the [MSHV] catalog entry describes "a 16-character key emitted on
the second slot". MSHV's own 2.76.1 release notes tie that extra-slot
emission to the OTP option of MSHV's multistream DXpedition protocol (its
old-style Fox, which sends several concurrent FT8 streams). With that option
on, the number of transmit slots grows by one, and with a one-slot limit the
OTP goes out in a second slot [MSHV-NOTES]. "Slot" there means one of the
concurrent streams, not a time slot [derived: MSHV-NOTES wording]. Super Fox
is a sub-mode reached from inside that same DXpedition protocol, with its
own option: the operator enters a 16-character OTP key in the network
settings and turns on OTP transmission for Super Fox. The notes say nothing
about Super Fox sending anything in a second slot, and they do not say
whether the multistream option still adds one while Super Fox is on
[MSHV-NOTES]. The catalog entry merges the two options. For Super Fox, the
16-character key matches WSJT-X's 16-character secret seed, which is never
transmitted; WSJT-X puts the 6-digit code in every frame [R1: mainwindow.cpp,
sfox_pack]. The multistream extra slot resembles WSJT-X's old-style Fox
verification message above, which is outside this spec. Whether MSHV's Super
Fox frames match this spec's layout, password field included, and whether
the multistream option adds anything while Super Fox is on, is Unknown U8.

## 6. Hound-side QSO flow (what receive-only support must do)

Hounds transmit normal FT8 [UG p.1], which pancetta already sends, so no
transmit change is needed. The receive side has to carry the whole exchange:

1. Decode a SuperFox frame from the Fox in an even slot. Hounds may call only
   after decoding SuperFox [UG p.2]; WSJT-X enforces this and starts a QSO only
   from a double-click on a SuperFox decode [R1: NEWS].
2. Call with normal FT8 in an odd slot, anywhere in 200 to 3000 Hz, or the
   wider range the Fox announces, up to 200 to 5000 Hz [UG p.1 to p.2].
3. Stay on frequency. The Hound is not moved after being called and the whole
   QSO runs on the original calling frequency [UG p.2]. Pancetta's spot-call
   QSY (I38) and Hound audio-region settings must not move a SuperFox QSO
   (guidance for the follow-up ticket).
4. Decode the Fox's report to this station; it arrives inside a SuperFox frame
   (report slots of type 0, or type 2) [UG p.3] [R1: sfox_unpack].
5. Send the R-report as normal FT8 on the same frequency [UG p.1 to p.2].
6. Decode the Fox's RR73 inside a later SuperFox frame. That is the
   confirmation that the Fox logged the QSO [UG p.3]. The contact is logged
   as FT8 (§ 4).
7. Optionally show or verify the OTP (§ 5).

Steps 4 and 6 mean a receive-only build needs the full decoder, not just a
detector: the Fox's side of the exchange exists only inside SuperFox frames
[derived].

## 7. Implementation notes for pancetta (guidance, not GPL-derived)

These notes come from pancetta's own tree and [RESEARCH] § 4. They hold no
WSJT-X facts.

- Feature gate: copy the `ft2` pattern. A `superfox = []` feature in
  `pancetta-ft8/Cargo.toml` (as `ft2` at line 142), forwarded by
  `pancetta/Cargo.toml` (as `ft2` at line 134), with cfg-gated items and an
  `is_superfox()` style helper like `Protocol::is_ft2` at
  `pancetta-ft8/src/protocol.rs:39`. The default build then never compiles it,
  which keeps I22 (FT8 byte-identical) intact.
- Reuse: c28, c58, g15 and t71 packing already exist in
  `pancetta-ft8/src/encoder.rs` and `pancetta-ft8/src/message.rs` (§ 4);
  [LOOKUP3] is public domain; TOTP is an RFC.
  The FT8-specific tables (Costas arrays, LDPC(174,91), CRC-14, the 79-symbol
  frame constants) do not apply.
- Decode type: each displayed SuperFox line (`<Hound> <Fox> RR73` and so on)
  reads like an FT8 standard message, so the existing decode path can carry
  it. Adding a public field to `DecodedMessage`, or any other item pinned by
  `pancetta-ft8/tests/stable_api_guard.rs`, is an I23 change: minor version
  bump, README list, guard and CHANGELOG in one PR, proposed in dispensa
  first.
- Gates that apply unchanged: I26 (drop decodes from a different band than
  the live dial) and I48 (never-call) apply to SuperFox decodes like any
  other acting input.
- Fixtures: follow the PAN-259 rule. A test vector needs an independent
  reference (a recording, or audio from WSJT-X's practice transmitter), never
  only a round trip through pancetta's own encoder and decoder.
- Transmit: out of scope by ticket. A SuperFox signal generator may exist only
  in tests or research code, once U1 and U2 are settled.

## 8. Unknowns (each with a way to test it)

Research seeded seven unknowns ([RESEARCH], "Facts not settle-able from
public prose"). Their disposition after R1:

- Research 1, symbol structure: settled in § 1 and § 2 (151 symbols, 24 sync
  plus 127 data, 85.333 ms each, sync on tone 0). The exact sync positions
  remain open as U1.
- Research 2, exact tone spacing: settled in § 1 (11.71875 Hz).
- Research 3, channel code: family, sizes, encoder and decoder structure
  settled in § 3. The table values remain open as U2.
- Research 4, bit-level layout: settled in § 4 for types 0, 2 and 3. Type 1
  and compound-call handling remain open as U4 and U5.
- Research 5, OTP derivation and scope: derivation settled in § 5 (TOTP,
  HMAC-SHA1, 30 s, 6 digits); scope settled in § 5 (time window and key
  only). The server's acceptance rules remain open as U6 and U7.
- Research 6, key material at receivers: settled in § 5 for WSJT-X (none;
  server only). The [MSHV] catalog's second-slot key comes from the OTP
  option of MSHV's multistream mode (§ 5, MSHV note); U8 checks MSHV's Super
  Fox frames on the air, including whether that option acts while Super Fox
  is on.
- Research 7, even-slot coexistence damage: still open as U9.

Open items:

- U1. Exact sync symbol positions. Known: 24 positions, the first symbol
  included, all within the first 89, all on tone 0 (§ 2). Withheld as a
  value-level table.
  How to test: recording analysis. Take a high-SNR SuperFox frame (WSJT-X
  practice transmission into an audio loopback, or an off-air capture). After
  acquiring frequency and timing, compute the 151 per-symbol spectra and mark
  every symbol whose energy sits on tone 0; data symbols never use tone 0.
  Confirm that the same 24 positions appear in at least 10 frames with
  different content.

- U2. Polar code tables: which 50 of the 128 input positions carry
  information, in what order, and the values of the 78 frozen symbols. Also
  the right to use them.
  How to test: two routes. (a) Licensing: ask IV3NWV for written permission
  to use the table WSJT-X publishes; the test is a written grant on file. (b)
  Derivation: differential practice-signal capture. Record WSJT-X practice
  transmissions whose messages are known, and demodulate each frame at high
  SNR to its 127 hard data symbols. The full 50-symbol information vector of
  each frame is known, because the 21-bit check comes from the public hash
  (§ 5). The transform is XOR-linear bit by bit, so each information bit
  adds a fixed pattern to the codeword and the frozen symbols add a constant.
  Vary every field across the capture: Hound calls, reports, message type,
  free text, the Fox callsign (change My Call between runs) and the
  password (enter any made-up 16-character base32 seed; its codes change
  every frame and simply fail server verification). Some bits still never
  vary, such as the unused fields and the top bit of the type field; they
  fold into the constant, and the system is solved only for the bits that
  vary, so the needed rank is the number of varying bits plus one (a few
  hundred frames, a few hours of even slots). Every information symbol keeps
  at least one varying bit once the Fox call and password vary, and one is
  enough, because all 7 bits of a symbol share one input position: that
  position is the transform row the bit's pattern matches. The frozen values
  come from applying the transform to the constant (the transform is its own
  inverse), with one gap: input 0 feeds every codeword symbol, and codeword
  symbol 0 is never sent, so every derived frozen value is off by the same
  unknown 7-bit XOR, the frozen value at input 0. Find it by trying all 128
  candidates against held-out frames and keeping the one whose 21-bit check
  passes. Accept a derived table only if it decodes held-out frames, off-air
  ones included, with the check passing. Using a derived table also needs
  Tony's decision (§ Decisions).

- U3. On-air start time of symbol 1. The receiver assumes 0.5 s after the slot
  boundary and searches plus or minus 1.5 s (§ 2), but the transmit buffer
  starts with a guard symbol (§ 1).
  How to test: recording analysis. Measure the start offset of decoded frames
  in practice and off-air recordings, and compare with the time offset WSJT-X
  reports for the same audio.

- U4. Message type 1 (compound Fox callsign, eight Hounds). Defined in the
  design note, but not produced or specially decoded in R1.
  How to test: differential practice-signal capture. Set a compound Fox
  callsign in the newest WSJT-X release, record its transmissions, and check
  the type bits. Repeat on off-air captures of any DXpedition that uses a
  compound call.

- U5. How a receiver gets the full callsign when the Fox or a Hound has a
  compound or nonstandard call in a c28 field, which can carry only a hash for
  such calls [QEX], given that the guide says a Hound may first see only the
  base call [UG p.2].
  How to test: differential practice-signal capture with a compound Fox call
  and a nonstandard Hound call, noting what WSJT-X displays in each message
  type, followed by an off-air check.

- U6. The server's acceptance rules: whether the timestamp must be the slot
  start exactly, how many 30 s steps of drift it allows, its response format
  beyond the trailing `VERIFIED` or `INVALID`, and any rate limits.
  How to test: black-box OTP probing. Take an OTP and slot time from a
  recording of a keyed DXpedition, then query the public check endpoint with
  the true timestamp, with the timestamp shifted by 15, 30 and 60 s either
  way, and with one digit changed. Record status codes and bodies. No source
  is needed.

- U7. Replay: whether the server accepts the same OTP for the same callsign
  and time more than once. If it does, a pirate who relays a real frame
  live, in the same slot, would show as verified (§ 5).
  How to test: black-box OTP probing. Query the same recorded valid
  triple twice, minutes apart, and compare the answers.

- U8. Whether MSHV's Super Fox transmissions match this spec on the air,
  password field included, and whether MSHV sends anything else alongside
  them. The [MSHV] catalog's second-slot key comes from the OTP option of
  MSHV's multistream DXpedition protocol, not from Super Fox (§ 5, MSHV
  note), so the only open part is whether that option also acts while Super
  Fox is on.
  How to test: recording analysis against labeled recordings. Set MSHV to
  Super Fox with a known Fox callsign, a made-up 16-character base32 OTP key
  and OTP transmission on. Send known Hound lists, reports, free text and
  More CQs settings into an audio loopback, and log each slot's UTC start
  time and message content as the label. For every frame, check that (a)
  WSJT-X in SuperHound mode decodes it to the labeled content, (b) the
  password field equals the RFC 6238 code computed independently from the
  made-up key and the slot start time, and (c) once a receiver built from
  this spec exists, it decodes the same fields. Record each run twice, with
  the multistream OTP option off and on, over 200 to 5000 Hz, and note any
  transmission other than the Super Fox frame in either slot. A frame that
  fails any check, or any extra transmission, is an interoperability
  difference to record here. Repeat (a) and (c) on off-air captures of a
  DXpedition known to run MSHV.

- U9. Even-slot coexistence damage: whether the 750 to 2262 Hz SuperFox
  signal makes pancetta's FT8 decoder miss or corrupt decodes, or produce
  false ones, in the even slots it covers.
  How to test: a controlled mix with labeled frames. The labels are even-slot
  FT8 audio whose messages are known: frames from an independent generator
  (WSJT-X's own FT8 transmitter, per the PAN-259 fixture rule) at logged
  frequencies, time offsets and SNRs spread over 200 to 3000 Hz, or recorded
  even slots with no SuperFox present, labeled by the decodes pancetta and
  jt9 agree on. The interferer must be clean: a SuperFox signal from WSJT-X's
  practice transmitter into an audio loopback, with no band noise or other
  stations in it. An off-air capture (the ticket's external step) brings its
  own noise and FT8 signals, which would count as damage, so it serves only
  as a later check of the levels to test. Decode each slot with pancetta at
  HEAD twice, once as it is and once with the SuperFox signal added at
  several levels, everything else identical. The clean
  decode of the same input is the control, so a difference in band activity
  between slots cannot pass for damage. For each level, and separately for
  frequencies inside and outside 750 to 2262 Hz, count: missed (a label
  decoded clean but not mixed), corrupted (a mixed decode at a label's
  frequency and time with a different message) and false (a mixed decode
  that matches no label and is absent from the clean decode). Labels the
  clean decode already misses are reported as the baseline, not as damage.

- U10. SNR calibration and sensitivity parity: whether a clean-room receiver
  reports the same SNR as WSJT-X and reaches the published sensitivity (above
  90 % at -14 dB on the MM channel [PERF p.2]).
  How to test: run pancetta and WSJT-X on the same recordings and compare SNR
  per decode. Once U1 and U2 are settled, sweep synthetic frames through AWGN
  and MM channels and compare the decode-probability curve with [PERF].

- U11. Drift between the R1 revision (master, 2025-02-04) and current
  releases. Secondary press reports WSJT-X 3.0.0 GA in 2026 [RESEARCH] § 2.
  How to test: a Reader states in prose whether any `lib/superfox/` file or
  the verifier changed after the R1 commit, appended to this file as a dated
  version note, and a recording from a current-release Fox is decoded with a
  receiver built from this spec.

- U12. Birdie suppression offset: whether a same-bin variant decodes more
  frames than the pinned rule (§ 3, decision S5). The variant counts each
  peak in the bin where it was found, still ignores peaks found in bin 1,
  flattens a found bin whose count exceeds 12, and flattens the 8 bins from
  two below to two above the busiest run of 4 found bins (clipped to bins 0
  to 127) when that run holds more than 20 peaks.
  How to test: recording analysis with a labeled control. Record
  practice-transmitter frames with logged content through an audio
  loopback. Make three sets: the frames as they are; copies with a
  steady carrier added on a data-tone frequency at several levels; and
  strong copies (high SNR) with small frequency offsets of a fraction of a
  tone and no carrier. Decode every copy with both variants and count, per
  set and variant, the frames whose decoded content matches the label with
  the check value passing. Adopt the variant only if it decodes at least as
  many frames as the pinned rule in every set.

## Decisions recorded in this spec

- S1. Value-level boundary. The spec states structure, algorithms and single
  scalar parameters, and withholds value-level tables: the sync positions, the
  polar code's position map and frozen values, and the dither order and seeds.
  Reason: this is the strictest reading of "no source code, tables or
  comments taken from a GPL project" in Tony's decision. The withheld items
  are U1 and U2, each with a test.
- S2. The code tables are a separate licensing question. Their file claims
  rights beyond the GPL (§ 3). Default until Tony decides: no decoder work
  uses the WSJT-X table, and a derived table (U2 route b) is used only after
  Tony approves that route. Reason: the clean-room decision covers GPL source,
  and this file's notice is not GPL.
- S3. OTP, not digital signature, in all follow-up work (§ 5).
- S4. Receive only. Pancetta never transmits SuperFox (ticket out of scope).
  A test-only signal generator is allowed once U1 and U2 are settled.
- S5. Birdie suppression follows the pinned rule of § 3, one-bin offset
  included, until U12 shows that a same-bin variant decodes at least as many
  frames. Reason: the pinned rule is the behaviour WSJT-X ships, so it keeps
  decodes comparable with WSJT-X (U10), and its offset also keeps peaks found
  in bin 1 from being treated as interference.

## Version notes

- 2026-12-26: first version. Public prose ([UG], [PERF]) and Reader pass R1
  over WSJT-X master `b4f9a431bcf6449df8f37b56de79d48b665b044c`. Later
  readings are appended as dated notes; earlier text is not rewritten.
- 2026-12-26, validation corrections (Reader pass R2), made before the first
  version merged, so they replace the wrong text in place. § 3 birdie
  suppression now states the pinned routine's one-bin offset; decision S5
  keeps it and U12 tests a same-bin variant. § 4 display rules limit the CQ
  rules to types 0 and 2. § 5 "What a match shows" no longer claims that a
  matching code proves the sender holds the key. The MSHV note and U8
  separate MSHV's multistream OTP option from Super Fox; R2 read MSHV's
  release notes for this, not its source. U9 now measures damage against
  labeled frames, a clean interferer and a clean control.
