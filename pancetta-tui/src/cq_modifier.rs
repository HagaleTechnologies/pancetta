//! The CQ modifier prompt (PAN-573).
//!
//! `Shift+J` opens a small text prompt on the QSO Status panel's bottom
//! border. The operator types a modifier (`DX`, `POTA`, `123`); Enter
//! validates it through the one shared validator,
//! [`pancetta_core::ft8_tokens::normalize_cq_modifier`], and the stored value
//! rides every later `c` (`TuiCommand::StartCq { modifier, .. }`). The value
//! lives on `App` for the session only: no config key, nothing on disk.

use pancetta_core::ft8_tokens::{normalize_cq_modifier, CqModifierError};

/// Most characters the prompt accepts. Longer than any valid modifier (4), so
/// an invalid entry such as `TOOLONG` can be typed whole and refused with the
/// rule on Enter rather than silently truncated.
pub const MAX_PROMPT_CHARS: usize = 8;

/// The prompt's state while it is open.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CqModifierPrompt {
    /// Whether the prompt is drawn and owns character input.
    pub visible: bool,
    /// What the operator has typed so far.
    pub text: String,
}

/// What Enter on the prompt decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CqModifierSubmit {
    /// A valid modifier, normalised (trimmed, uppercased): store it.
    Set(String),
    /// A blank entry: clear the stored modifier.
    Cleared,
    /// An invalid entry: keep the prompt open and the stored value unchanged.
    Invalid(CqModifierError),
}

impl CqModifierPrompt {
    /// The prompt opened empty.
    pub fn opened() -> Self {
        Self {
            visible: true,
            text: String::new(),
        }
    }

    /// Append `c` unless the text is already at [`MAX_PROMPT_CHARS`] or `c` is
    /// a control character. Returns whether it was taken.
    pub fn push(&mut self, c: char) -> bool {
        if c.is_control() || self.text.chars().count() >= MAX_PROMPT_CHARS {
            return false;
        }
        self.text.push(c);
        true
    }

    /// Remove the last typed character.
    pub fn pop(&mut self) {
        self.text.pop();
    }

    /// Validate the typed text through the shared validator.
    pub fn submit(&self) -> CqModifierSubmit {
        match normalize_cq_modifier(&self.text) {
            Ok(Some(modifier)) => CqModifierSubmit::Set(modifier),
            Ok(None) => CqModifierSubmit::Cleared,
            Err(err) => CqModifierSubmit::Invalid(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_caps_at_eight() {
        let mut prompt = CqModifierPrompt::opened();
        for c in "TOOLONGXYZ".chars() {
            prompt.push(c);
        }
        assert_eq!(prompt.text, "TOOLONGX");
        assert!(!prompt.push('Z'));
        assert!(!CqModifierPrompt::opened().push('\n'));
        prompt.pop();
        assert_eq!(prompt.text, "TOOLONG");
    }

    #[test]
    fn submit_normalizes_and_clears() {
        let mut prompt = CqModifierPrompt::opened();
        for c in " pota ".chars() {
            prompt.push(c);
        }
        assert_eq!(prompt.submit(), CqModifierSubmit::Set("POTA".into()));
        assert_eq!(
            CqModifierPrompt::opened().submit(),
            CqModifierSubmit::Cleared
        );
        let mut bad = CqModifierPrompt::opened();
        for c in "TOOLONG".chars() {
            bad.push(c);
        }
        match bad.submit() {
            CqModifierSubmit::Invalid(err) => assert_eq!(
                err.to_string(),
                "A CQ modifier is 1 to 4 letters (DX, POTA) or exactly 3 digits (123)"
            ),
            other => panic!("expected Invalid, got {other:?}"),
        }
    }
}
