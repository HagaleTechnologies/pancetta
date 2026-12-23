//! PAN-571: the ASCII fold.

use super::text::fold;

#[test]
fn fold_turns_dashes_to_hyphens_and_drops_glyphs_and_controls() {
    assert_eq!(
        fold("\u{26a0} RF present but no decodes \u{2014} check mode/clock?"),
        "RF present but no decodes - check mode/clock?"
    );
    assert_eq!(fold("a \u{2013} b\u{2026}"), "a - b...");
    assert_eq!(fold("\u{201c}hi\u{201d} \u{2018}x\u{2019}"), "\"hi\" 'x'");
    assert_eq!(fold("\u{2713} TX READY"), "TX READY");
    assert_eq!(fold("a\tb"), "a b");
}

#[test]
fn hostile_decode_text_cannot_reach_the_terminal() {
    let hostile = "CQ \u{1b}[31mDL1ABC\u{7}\r JO31\u{7f}\u{0}\u{9b}2J";
    let folded = fold(hostile);
    assert!(
        folded.bytes().all(|b| (0x20..=0x7e).contains(&b)),
        "{folded:?}"
    );
    assert_eq!(folded, "CQ [31mDL1ABC JO312J");
}
