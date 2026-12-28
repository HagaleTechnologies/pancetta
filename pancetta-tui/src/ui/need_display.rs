//! Shared need glyphs and styles. Renderers only consume prepared verdicts.
use ratatui::style::{Modifier, Style};
use ratatui::text::Span;

use crate::theme::Theme;

/// The Call column's cell budget, shared by Band Activity and DX Hunter
/// (both `Constraint::Length(12)`).
pub(super) const CALL_CELL_WIDTH: usize = 12;

/// PAN-589: the never-call marker. It leads a listed station's call in
/// Band Activity (`⊘ DL1ABC`, in place of `→ `/`● `) and on the station
/// card badge (` ⊘ never call`). U+2298 has East Asian Width N, so it is
/// always one cell, unlike `→` and `●` (width A). One definition, so the
/// row and the card can never disagree.
pub(super) const NEVER_CALL_GLYPH: char = '⊘';

/// Build the callsign-prefix marker string for the DX Hunter:
/// `!` for ATNO, `+` for a needed (non-ATNO) DXCC, then `★` for notable.
/// ATNO and needed are mutually exclusive (ATNO wins). Returns `""` for a
/// plain station.
pub(super) fn need_marker(atno: bool, needed: bool, notable: bool) -> String {
    let mut s = String::new();
    if atno {
        s.push('!');
    } else if needed {
        s.push('+');
    }
    if notable {
        s.push('★');
    }
    s
}

/// ATNO already implies a new entity on this band.
pub(super) fn band_marker(band_needed: bool, atno: bool) -> &'static str {
    if band_needed && !atno {
        "▲"
    } else {
        ""
    }
}

/// PAN-575: the LoTW suffix ` L` for a table row's whole call cell.
///
/// Appended after every existing indicator (need markers, band marker,
/// pin, engagement, the call itself), with a separating space so the `L`
/// can never read as a callsign character. It is the lowest-priority
/// member of the stack: when the existing cell text plus the two cells
/// would not fit [`CALL_CELL_WIDTH`], the whole marker is omitted rather
/// than clipped. The suffix is plain text, so it reads without colour, and
/// it takes the row's existing call style.
pub(super) fn lotw_suffix(existing: &str, marked: bool) -> &'static str {
    if marked && Span::from(existing).width() + 2 <= CALL_CELL_WIDTH {
        " L"
    } else {
        ""
    }
}

pub(super) fn atno_style(theme: &Theme) -> Style {
    theme
        .atno
        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
}

pub(super) fn needed_style(theme: &Theme) -> Style {
    theme.needed.add_modifier(Modifier::BOLD)
}
