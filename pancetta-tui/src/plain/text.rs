//! PAN-571: every word the plain front end prints. One ASCII fold for all
//! output, and the formatting of decode, band, policy and readiness lines.

use crate::app::{App, DecodedMessageView};
use crate::readiness::{TxMuteCause, Verdict};

/// Fold any text to printable ASCII for a screen reader and a plain
/// terminal: em and en dashes become `-`, the ellipsis becomes `...`, curly
/// quotes become straight ones, a tab becomes a space; every other non-ASCII
/// character and every control character (0x00-0x1F, 0x7F: ESC, BEL, CR...)
/// is dropped; runs of spaces collapse and the ends are trimmed. Decode and
/// WSJT-X text is untrusted, so nothing it carries can reach the terminal
/// as a control sequence.
pub fn fold(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\u{2014}' | '\u{2013}' | '\u{2012}' | '\u{2010}' | '\u{2011}' | '\u{2212}' => {
                out.push('-')
            }
            '\u{2026}' => out.push_str("..."),
            '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{2032}' => out.push('\''),
            '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{2033}' => out.push('"'),
            '\t' => out.push(' '),
            c if (' '..='~').contains(&c) => out.push(c),
            _ => {}
        }
    }
    let mut collapsed = String::with_capacity(out.len());
    let mut last_space = false;
    for ch in out.chars() {
        if ch == ' ' {
            if !last_space {
                collapsed.push(' ');
            }
            last_space = true;
        } else {
            collapsed.push(ch);
            last_space = false;
        }
    }
    collapsed.trim().to_string()
}

/// An SNR in words: `minus 7 dB`, `zero dB`, `plus 3 dB`.
pub fn snr_words(snr: i32) -> String {
    match snr {
        s if s < 0 => format!("minus {} dB", s.unsigned_abs()),
        0 => "zero dB".to_string(),
        s => format!("plus {} dB", s),
    }
}

/// What one decode line says about a station, besides its text and SNR.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DecodeFlags {
    /// The decode is directed at our callsign.
    pub calling_us: bool,
    /// The DXCC entity name, when the callsign resolves.
    pub country: Option<String>,
    /// Shown as needed (the same flag the TUI shows as `+`).
    pub needed: bool,
    /// Shown as an all-time new one (the TUI's `!`).
    pub atno: bool,
}

impl DecodeFlags {
    /// The flags the TUI would show for `view`, read through the same
    /// `App::dx_need_flags_shown` the Band Activity panel uses.
    pub fn for_view(app: &App, view: &DecodedMessageView) -> Self {
        let (needed, atno) = match view.call_sign.as_deref() {
            Some(call) => app.dx_need_flags_shown(call, view.needed, view.atno),
            None => (view.needed, view.atno),
        };
        let country = view
            .call_sign
            .as_deref()
            .and_then(pancetta_core::dxcc::entity_for_callsign)
            .map(str::to_string);
        Self {
            calling_us: view.is_directed_at_us,
            country,
            needed,
            atno,
        }
    }
}

/// One decode as a line: `3. CQ DL1ABC JO31, Fed. Rep. of Germany, minus
/// 7 dB, needed`. The number is omitted for a decode with no callsign.
pub fn decode_line(number: Option<usize>, message: &str, snr: i32, flags: &DecodeFlags) -> String {
    let mut line = String::new();
    if let Some(n) = number {
        line.push_str(&format!("{n}. "));
    }
    line.push_str(&fold(message));
    if flags.calling_us {
        line.push_str(", calling you");
    }
    if let Some(country) = &flags.country {
        line.push_str(", ");
        line.push_str(&fold(country));
    }
    line.push_str(", ");
    line.push_str(&snr_words(snr));
    if flags.needed {
        line.push_str(", needed");
    }
    if flags.atno {
        line.push_str(", all-time new one");
    }
    line
}

/// The band line: `band 20M, 14.074 MHz, FT8`.
pub fn band_line(app: &App) -> String {
    let band = app
        .config
        .bands
        .bands
        .get(app.current_band_index)
        .map(|b| b.name.clone())
        .unwrap_or_else(|| "unknown".to_string());
    fold(&format!(
        "band {}, {:.3} MHz, {}",
        band, app.station_info.operating_frequency, app.station_info.mode
    ))
}

/// The configured band names, lower case, for `band` help and errors.
pub fn band_names(app: &App) -> String {
    app.config
        .bands
        .bands
        .iter()
        .map(|b| b.name.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join(" ")
}

/// TX policy in words.
pub fn policy_words(policy: pancetta_core::TxPolicy) -> &'static str {
    match policy {
        pancetta_core::TxPolicy::Full => "full",
        pancetta_core::TxPolicy::RespondOnly => "respond only",
        pancetta_core::TxPolicy::Disabled => "disabled",
    }
}

/// One TX hard-mute cause in words.
pub fn mute_cause_words(cause: TxMuteCause) -> &'static str {
    match cause {
        TxMuteCause::RigRestarting => "rig restarting",
        TxMuteCause::RigNotReady => "rig not ready",
        TxMuteCause::RigDisconnected => "rig disconnected",
        TxMuteCause::AudioOutputDead => "audio output stopped",
        TxMuteCause::RigControlOff => "rig control off",
        TxMuteCause::RigStatePending => "rig state pending",
        TxMuteCause::RigCommandInFlight => "rig command in progress",
        TxMuteCause::ReceiveGainUnconfirmed => "receive gain unconfirmed",
        TxMuteCause::RigDataModeNotReady => "rig data mode not ready",
        TxMuteCause::PolicyDisabled => "transmit policy disabled",
    }
}

/// The readiness verdict in words, with its mute causes, from the same
/// `readiness::verdict` the TUI's readiness strip shows.
pub fn readiness_line(app: &App) -> String {
    let causes = app
        .station_readiness
        .as_ref()
        .map(|r| {
            r.tx_mute_causes
                .iter()
                .map(|c| mute_cause_words(*c))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    match crate::readiness::verdict(app) {
        Verdict::Checking => "transmit check pending".to_string(),
        Verdict::Held => format!("transmit held: {causes}"),
        Verdict::RxOnly => format!("receive only: {causes}"),
        Verdict::Wait => format!("transmit waiting: {causes}"),
        Verdict::Open => "transmit open with warnings".to_string(),
        Verdict::Ready => "transmit ready".to_string(),
    }
}

/// The help text, one command per line.
pub fn help_lines(app: &App) -> Vec<String> {
    vec![
        "help: read this list.".to_string(),
        "list: read the stations heard recently, with their numbers.".to_string(),
        "needed: read the needed stations heard recently.".to_string(),
        "call N: call station number N, the same as Space in the full-screen view.".to_string(),
        "cq: call CQ.".to_string(),
        "stop: stop the current transmission.".to_string(),
        "estop: emergency stop. Stops transmitting, turns autonomous off and disables transmit."
            .to_string(),
        format!("band 20m: change band. Bands: {}.", band_names(app)),
        "status: read band, mode, transmit state and active QSOs.".to_string(),
        "quiet: read only stations calling you and needed stations. This is the default."
            .to_string(),
        "all: read every decode.".to_string(),
        "quit: stop transmitting and exit. End of input does the same.".to_string(),
    ]
}
