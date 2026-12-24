//! PAN-565: never-call matcher tests (AC2, AC3, AC17).

use super::*;

fn list(entries: &[&str]) -> NeverCallList {
    NeverCallList::from_entries(entries.iter().copied())
}

#[test]
fn exact_entry_covers_portable_forms_and_hash_render() {
    let l = list(&["DL1ABC"]);
    for call in ["DL1ABC", "DL1ABC/P", "dl1abc/qrp", "W1/DL1ABC", "<DL1ABC>"] {
        assert_eq!(
            l.check(call),
            Some(NeverCallHit {
                entry: "DL1ABC".to_string()
            }),
            "{call} should be covered by DL1ABC"
        );
    }
    // The match is symmetric: a portable entry covers the base call.
    assert!(list(&["DL1ABC/P"]).check("DL1ABC").is_some());
}

#[test]
fn exact_entry_never_matches_a_neighbour_or_unresolved_hash() {
    let l = list(&["DL1ABC"]);
    for call in ["DL1ABD", "<...>", "DL1AB", "", "<...1011>"] {
        assert_eq!(l.check(call), None, "{call} must not match DL1ABC");
    }
}

#[test]
fn prefix_entry_matches_raw_or_base_call() {
    let l = list(&["X9*"]);
    for call in ["X91AA", "X9/K1ABC", "x91aa/p", "<X91AA>"] {
        assert_eq!(
            l.check(call).map(|h| h.entry),
            Some("X9*".to_string()),
            "{call} should be covered by X9*"
        );
    }
    for call in ["K1ABC", "K1ABC/X9", "<...>", ""] {
        assert_eq!(l.check(call), None, "{call} must not match X9*");
    }
}

#[test]
fn normalize_rejects_malformed_entries() {
    for bad in ["", "   ", "*", "X*9", "DL1-ABC", "**", "DL1 ABC"] {
        assert!(normalize_entry(bad).is_err(), "{bad:?} should be rejected");
    }
    assert_eq!(normalize_entry(" dl1abc ").unwrap(), "DL1ABC");
    assert_eq!(normalize_entry("x9*").unwrap(), "X9*");
    assert_eq!(normalize_entry("W1/DL1ABC").unwrap(), "W1/DL1ABC");
    assert_eq!(
        normalize_entry("X*9").unwrap_err().to_string(),
        "Not a callsign or prefix*: X*9 (a * may only end the entry)"
    );
}

#[test]
fn insert_remove_and_covering_entry() {
    let mut l = NeverCallList::new();
    assert!(l.is_empty());
    assert_eq!(l.insert("dl1abc"), Ok(true));
    assert_eq!(l.insert("DL1ABC"), Ok(false));
    assert!(l.insert("X*9").is_err());
    assert_eq!(l.insert("X9*"), Ok(true));
    assert_eq!(l.entries(), vec!["DL1ABC".to_string(), "X9*".to_string()]);
    assert_eq!(l.covering_entry("X91AA"), Some("X9*"));
    assert_eq!(l.covering_entry("DL1ABC/P"), Some("DL1ABC"));
    assert!(l.remove("dl1abc"));
    assert!(!l.remove("DL1ABC"));
    assert_eq!(l.covering_entry("DL1ABC"), None);
    assert_eq!(l.entries(), vec!["X9*".to_string()]);
}

#[test]
fn shared_check_fails_closed_on_poison() {
    let shared_list = shared(list(&["DL1ABC"]));
    assert!(shared_check(&shared_list, "K1ABC").is_none());
    assert!(shared_check(&shared_list, "DL1ABC").is_some());

    let poisoner = Arc::clone(&shared_list);
    let _ = std::thread::spawn(move || {
        let _guard = poisoner.write().unwrap();
        panic!("poison the never-call lock");
    })
    .join();
    assert!(shared_list.is_poisoned());
    assert_eq!(
        shared_check(&shared_list, "K1ABC"),
        Some(NeverCallHit {
            entry: UNAVAILABLE_ENTRY.to_string()
        })
    );
}

#[test]
fn status_text_names_a_covering_entry() {
    let hit = NeverCallHit {
        entry: "DL1ABC".to_string(),
    };
    assert_eq!(
        status_text("dl1abc", &hit),
        "DL1ABC is on the never-call list"
    );
    let hit = NeverCallHit {
        entry: "X9*".to_string(),
    };
    assert_eq!(
        status_text("X91AA", &hit),
        "X91AA is on the never-call list (X9*)"
    );
}
