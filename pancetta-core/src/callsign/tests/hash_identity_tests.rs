use super::*;

#[test]
fn unresolved_hash_never_matches() {
    for token in ["<...>", "<...1011>"] {
        assert_eq!(resolve_hash_render(token), None);
        assert!(!callsigns_match(token, token));
        assert!(!callsigns_match(token, "VP2V/WE9G"));
    }
    assert_eq!(resolve_hash_render("<VP2V/WE9G>"), Some("VP2V/WE9G"));
}
