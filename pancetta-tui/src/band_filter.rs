//! Band Activity display filter (PAN-566).
//!
//! One preset plus optional text, held in [`crate::app::App`] and applied
//! inside `App::displayed_messages()`, the one list the renderer, the cursor
//! and Space share. Display only: nothing here leaves `pancetta-tui`, so
//! autonomous choices, alerts, spots, logging and the UDP feed still see every
//! decode. Rows directed at us are never hidden.

/// Most characters the filter-text prompt accepts; more are ignored.
pub const BAND_FILTER_TEXT_MAX: usize = 20;

/// Most characters of the filter text the panel title shows before `…`.
pub const BAND_FILTER_TITLE_TEXT_MAX: usize = 8;

/// The one preset selection. `n` cycles it in declaration order.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BandFilterPreset {
    #[default]
    All,
    /// Rows the `+`/`!` need marker would show.
    Needed,
    /// Rows with a call not yet worked on this band.
    NotWorked,
    /// CQ calls only (the same predicate Hunt uses).
    CqOnly,
}

impl BandFilterPreset {
    /// The next preset in the `n` cycle: all → needed → not worked → CQ only → all.
    pub fn next(self) -> Self {
        match self {
            Self::All => Self::Needed,
            Self::Needed => Self::NotWorked,
            Self::NotWorked => Self::CqOnly,
            Self::CqOnly => Self::All,
        }
    }

    /// The title label, `None` for `All`.
    pub fn label(self) -> Option<&'static str> {
        match self {
            Self::All => None,
            Self::Needed => Some("needed"),
            Self::NotWorked => Some("not worked"),
            Self::CqOnly => Some("CQ only"),
        }
    }

    /// The status line shown when the preset is selected.
    pub fn status(self) -> &'static str {
        match self {
            Self::All => "Band Activity filter: off",
            Self::Needed => "Band Activity filter: needed",
            Self::NotWorked => "Band Activity filter: not worked on this band",
            Self::CqOnly => "Band Activity filter: CQ only",
        }
    }
}

/// The Band Activity filter: one preset plus free text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BandFilter {
    pub preset: BandFilterPreset,
    pub text: String,
}

impl BandFilter {
    /// Whether any part of the filter narrows the list.
    pub fn is_active(&self) -> bool {
        self.preset != BandFilterPreset::All || self.needle().is_some()
    }

    /// The trimmed filter text, `None` when empty.
    pub fn needle(&self) -> Option<&str> {
        let t = self.text.trim();
        (!t.is_empty()).then_some(t)
    }

    /// `<preset> "<text>" <shown>/<total>`, omitting the preset for `All` and
    /// the quoted text when empty; `None` when the filter is off. The quoted
    /// text shows at most [`BAND_FILTER_TITLE_TEXT_MAX`] characters, then `…`.
    pub fn label(&self, shown: usize, total: usize) -> Option<String> {
        if !self.is_active() {
            return None;
        }
        let mut parts: Vec<String> = Vec::with_capacity(3);
        if let Some(p) = self.preset.label() {
            parts.push(p.to_string());
        }
        if let Some(text) = self.needle() {
            let mut shown_text: String = text.chars().take(BAND_FILTER_TITLE_TEXT_MAX).collect();
            if text.chars().count() > BAND_FILTER_TITLE_TEXT_MAX {
                shown_text.push('…');
            }
            parts.push(format!("\"{shown_text}\""));
        }
        parts.push(format!("{shown}/{total}"));
        Some(parts.join(" "))
    }

    /// Append one typed character, ignoring control characters and anything
    /// past [`BAND_FILTER_TEXT_MAX`]. Returns whether the text changed.
    pub fn push_char(&mut self, c: char) -> bool {
        if c.is_control() || self.text.chars().count() >= BAND_FILTER_TEXT_MAX {
            return false;
        }
        self.text.push(c);
        true
    }
}

/// The open filter-text prompt and what Esc puts back.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BandFilterPrompt {
    pub visible: bool,
    /// The filter text when the prompt opened.
    pub text_before: String,
    /// The Band Activity pin when the prompt opened.
    pub pin_before: Option<String>,
}

/// Whether a decode is a CQ. Hunt and the "CQ only" preset share this so
/// they cannot disagree.
pub fn is_cq_message(message: &str) -> bool {
    message.trim_start().starts_with("CQ")
}

/// ASCII case-insensitive substring test, without allocating.
pub fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    let (h, n) = (haystack.as_bytes(), needle.as_bytes());
    if n.is_empty() {
        return true;
    }
    if n.len() > h.len() {
        return false;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

#[cfg(test)]
#[path = "band_filter/tests/band_filter_predicate_tests.rs"]
mod band_filter_predicate_tests;
