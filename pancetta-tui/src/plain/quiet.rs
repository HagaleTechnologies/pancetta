//! PAN-571: which decodes of one period are read aloud.

/// One decode of a period, as the selection needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeriodDecode {
    /// Directed at our callsign.
    pub calling_us: bool,
    /// Shown as needed.
    pub needed: bool,
    /// Shown as an all-time new one.
    pub atno: bool,
    /// The coordinator's display priority, when known.
    pub priority_score: Option<u32>,
    /// Decode SNR in dB.
    pub snr: i32,
}

/// The lines of one flushed period: indices into the period's decodes, in
/// reading order, and the optional summary line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PeriodSelection {
    /// Indices of the decodes to read, in order.
    pub lines: Vec<usize>,
    /// The summary line, when some decodes were not read.
    pub summary: Option<String>,
}

/// At most this many decode lines in quiet mode; with the summary, five.
pub const QUIET_DECODE_LINES: usize = 4;

/// Order for needed decodes: ATNO first, then priority, then SNR.
fn needed_order(decodes: &[PeriodDecode], a: usize, b: usize) -> std::cmp::Ordering {
    let (x, y) = (&decodes[a], &decodes[b]);
    y.atno
        .cmp(&x.atno)
        .then(
            y.priority_score
                .unwrap_or(0)
                .cmp(&x.priority_score.unwrap_or(0)),
        )
        .then(y.snr.cmp(&x.snr))
}

/// Choose the period's lines. Quiet mode reads callers (arrival order),
/// then needed decodes, at most [`QUIET_DECODE_LINES`] lines, then a
/// summary when anything was left unread; a period with no caller and
/// nothing needed reads nothing. `all` mode reads every decode, callers
/// first, with no summary.
pub fn select_period_lines(decodes: &[PeriodDecode], all: bool) -> PeriodSelection {
    let callers: Vec<usize> = (0..decodes.len())
        .filter(|&i| decodes[i].calling_us)
        .collect();
    if all {
        let mut lines = callers;
        lines.extend((0..decodes.len()).filter(|&i| !decodes[i].calling_us));
        return PeriodSelection {
            lines,
            summary: None,
        };
    }
    let mut needed: Vec<usize> = (0..decodes.len())
        .filter(|&i| decodes[i].needed && !decodes[i].calling_us)
        .collect();
    needed.sort_by(|&a, &b| needed_order(decodes, a, b));
    if callers.is_empty() && needed.is_empty() {
        return PeriodSelection::default();
    }
    let mut lines = callers.clone();
    lines.extend(needed);
    lines.truncate(QUIET_DECODE_LINES);
    let summary = (lines.len() < decodes.len()).then(|| {
        let needed_total = decodes.iter().filter(|d| d.needed).count();
        let mut s = format!("{} decoded, {} needed", decodes.len(), needed_total);
        if !callers.is_empty() {
            s.push_str(&format!(", {} calling you", callers.len()));
        }
        s.push_str(". Type list to hear the rest.");
        s
    });
    PeriodSelection { lines, summary }
}
