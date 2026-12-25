//! PAN-610: the callsign hash table is bounded to the most recently learned
//! callsigns, ambiguity is derived only from that bound, and pinned callsigns
//! (station, active partners, engaged Foxes) win their bucket.

use super::*;
use std::collections::HashSet;

/// Callsigns the tests name explicitly; the generator never yields them.
const FIXED: &[&str] = &[
    "W5AU",
    "K0ATH",
    "K0BTW",
    "K0DUO",
    "K0AZP",
    "K1ABC",
    "KH1/KH7Z",
    "VP2V/WE9G",
];

/// Fixed-seed xorshift64 generator of distinct callsigns shaped
/// `[A-Z]{1,2}[0-9][A-Z]{1,3}`. Enumerated names clump under the FT8 hash,
/// so a pseudo-random spread exercises the buckets the way real traffic does.
struct CallGen {
    state: u64,
    seen: HashSet<String>,
}

impl CallGen {
    fn new(seed: u64) -> Self {
        Self {
            state: seed.max(1),
            seen: FIXED.iter().map(|c| c.to_string()).collect(),
        }
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        x
    }

    fn letter(&mut self) -> char {
        (b'A' + (self.next_u64() % 26) as u8) as char
    }

    fn next_call(&mut self) -> String {
        loop {
            let mut call = String::new();
            for _ in 0..1 + self.next_u64() % 2 {
                call.push(self.letter());
            }
            call.push((b'0' + (self.next_u64() % 10) as u8) as char);
            for _ in 0..1 + self.next_u64() % 3 {
                call.push(self.letter());
            }
            if self.seen.insert(call.clone()) {
                return call;
            }
        }
    }

    fn take(&mut self, n: usize) -> Vec<String> {
        (0..n).map(|_| self.next_call()).collect()
    }
}

fn distinct_callsigns(seed: u64, n: usize) -> Vec<String> {
    CallGen::new(seed).take(n)
}

fn width_hash(width: HashWidth, call: &str) -> u32 {
    width.of_n22(HashTable::calculate_n22(call))
}

/// Callsigns in `K0AAA..K0ZZZ` that share `target`'s hash at `width`.
fn colliders(width: HashWidth, target: &str, n: usize) -> Vec<String> {
    let want = width_hash(width, target);
    let mut found = Vec::new();
    for a in b'A'..=b'Z' {
        for b in b'A'..=b'Z' {
            for c in b'A'..=b'Z' {
                let call = format!("K0{}{}{}", a as char, b as char, c as char);
                if call != target && width_hash(width, &call) == want {
                    found.push(call);
                    if found.len() == n {
                        return found;
                    }
                }
            }
        }
    }
    found
}

/// i3=4 `<hashed> exact RR73` frame (nrpt 2), as 77 payload bits.
fn rr73_to_hashed(hashed: &str, exact: &str) -> BitVec {
    let bytes = crate::encoder::pack_nonstandard(hash12(hashed), pack58(exact).unwrap(), 0, 2, 0);
    (0..PAYLOAD_BITS)
        .map(|i| bytes[i / 8] & (0x80 >> (i % 8)) != 0)
        .collect()
}

fn assert_rr73_renders(parser: &MessageParser, hashed: &str, expected_slot: &str, step: &str) {
    let msg = parser
        .parse_payload(&rr73_to_hashed(hashed, "VP2V/WE9G"))
        .unwrap();
    assert_eq!(
        msg.to_string(),
        format!("{expected_slot} VP2V/WE9G RR73"),
        "{step}"
    );
    assert_eq!(msg.to_callsign.as_deref(), Some(expected_slot), "{step}");
}

#[test]
fn fixture_hashes_match_the_plan() {
    assert_eq!(hash12("W5AU"), 2353);
    assert_eq!(
        colliders(HashWidth::Bits12, "W5AU", 3),
        vec!["K0ATH", "K0BTW", "K0DUO"]
    );
    assert_eq!(hash10("KH1/KH7Z"), 201);
    assert!(colliders(HashWidth::Bits10, "KH1/KH7Z", 8).contains(&"K0AZP".to_string()));
}

/// AC1: the station callsign wins its 12-bit bucket over a learned collider,
/// in either order, after re-learning, after 20,000 more learned callsigns
/// and after a `learned_callsigns()` replay.
#[test]
fn station_callsign_wins_its_12bit_bucket_over_learned_collider() {
    assert_eq!(hash12("K0ATH"), hash12("W5AU"));

    let mut station_first = MessageParser::new();
    station_first.set_station_callsign("W5AU");
    station_first.add_callsign("K0ATH");
    assert_rr73_renders(&station_first, "W5AU", "<W5AU>", "station then collider");

    let mut parser = MessageParser::new();
    parser.add_callsign("K0ATH");
    parser.set_station_callsign("W5AU");
    assert_rr73_renders(&parser, "W5AU", "<W5AU>", "collider then station");

    parser.add_callsign("K0ATH");
    assert_rr73_renders(&parser, "W5AU", "<W5AU>", "collider learned again");

    for call in distinct_callsigns(0x5EED_0610, 20_000) {
        parser.add_callsign(&call);
    }
    assert_rr73_renders(&parser, "W5AU", "<W5AU>", "after 20,000 learned");

    parser.add_callsign("K0ATH");
    let mut rebuilt = MessageParser::new();
    for call in parser.learned_callsigns() {
        rebuilt.add_callsign(&call);
    }
    rebuilt.set_station_callsign("W5AU");
    assert_rr73_renders(&rebuilt, "W5AU", "<W5AU>", "after replay into rebuilt");
}

/// AC3: after 20,000 learned callsigns, a callsign learned next whose 12-bit
/// bucket holds no other retained callsign resolves, even though its bucket
/// was shared by callsigns learned earlier and since aged out.
#[test]
fn hash_resolution_does_not_decay_after_20000_learned() {
    let mut generator = CallGen::new(0xC0FFEE);
    let mut parser = MessageParser::new();
    let mut ever_learned = Vec::new();
    for call in generator.take(20_000) {
        parser.add_callsign(&call);
        ever_learned.push(call);
    }
    let retained: HashSet<String> = parser.learned_callsigns().into_iter().collect();
    assert_eq!(retained.len(), LEARNED_CALLSIGN_LIMIT);
    let retained_buckets: HashSet<u32> = retained.iter().map(|c| hash12(c)).collect();

    let candidate = (0..10_000)
        .map(|_| generator.next_call())
        .find(|c| {
            let bucket = hash12(c);
            !retained_buckets.contains(&bucket)
                && ever_learned
                    .iter()
                    .any(|old| hash12(old) == bucket && !retained.contains(old))
        })
        .expect("a candidate meeting both preconditions");

    // Preconditions, asserted before the outcome.
    let bucket = hash12(&candidate);
    assert!(
        retained.iter().all(|c| hash12(c) != bucket),
        "no retained callsign shares the candidate's bucket"
    );
    assert!(
        ever_learned
            .iter()
            .any(|old| hash12(old) == bucket && !retained.contains(old)),
        "an aged-out callsign shared the candidate's bucket"
    );

    parser.add_callsign(&candidate);
    assert_eq!(
        parser.hash_table.lookup_12bit_hash(bucket),
        Some(candidate.clone())
    );
    assert_rr73_renders(
        &parser,
        &candidate,
        &format!("<{candidate}>"),
        "just-learned callsign after 20,000",
    );
}

/// AC5: after 200,000 distinct callsigns the table holds exactly the limit,
/// in learn order, and no bucket index leaks entries.
#[test]
fn learned_table_stays_bounded_after_200000_callsigns() {
    let calls = distinct_callsigns(0xB0_0B1E5, 200_000);
    let mut table = HashTable::new();
    for call in &calls {
        table.add_callsign(call);
    }
    let learned = table.learned_callsigns();
    assert_eq!(learned.len(), LEARNED_CALLSIGN_LIMIT);
    assert_eq!(
        learned,
        calls[calls.len() - LEARNED_CALLSIGN_LIMIT..].to_vec()
    );
    for width in HashWidth::ALL {
        let total: usize = table.buckets(width).values().map(Vec::len).sum();
        assert_eq!(total, LEARNED_CALLSIGN_LIMIT, "{width:?} bucket entries");
    }
    assert_eq!(table.learned.len(), LEARNED_CALLSIGN_LIMIT);
    assert_eq!(table.recency.len(), LEARNED_CALLSIGN_LIMIT);
}

/// AC7: two retained learned callsigns in one bucket stay ambiguous until
/// one of them ages out.
#[test]
fn two_retained_learned_callsigns_stay_ambiguous_until_one_ages_out() {
    let bucket = hash12("W5AU");
    let mut table = HashTable::new();
    table.add_callsign("K0ATH");
    table.add_callsign("K0BTW");
    assert_eq!(table.lookup_12bit_hash(bucket), None);

    let mut generator = CallGen::new(0xA6E);
    let others: Vec<String> = std::iter::from_fn(|| Some(generator.next_call()))
        .filter(|c| hash12(c) != bucket)
        .take(LEARNED_CALLSIGN_LIMIT - 1)
        .collect();
    assert!(others.iter().all(|c| hash12(c) != bucket));
    for call in &others[..others.len() - 1] {
        table.add_callsign(call);
    }
    assert_eq!(
        table.lookup_12bit_hash(bucket),
        None,
        "both still retained at exactly the limit"
    );
    table.add_callsign(&others[others.len() - 1]);
    assert!(!table.learned_callsigns().contains(&"K0ATH".to_string()));
    assert_eq!(table.lookup_12bit_hash(bucket), Some("K0BTW".to_string()));
}

/// AC7: two pins of the same rank in one bucket stay ambiguous.
#[test]
fn same_rank_pins_in_one_bucket_stay_ambiguous() {
    let mut table = HashTable::new();
    table.set_partners(&["K0ATH".into(), "K0BTW".into()]);
    assert_eq!(table.lookup_12bit_hash(2353), None);

    let mut foxes = HashTable::new();
    foxes.set_foxes(&["KH1/KH7Z".into(), "K0AZP".into()]);
    assert_eq!(hash10("K0AZP"), 201);
    assert_eq!(foxes.lookup_10bit_hash(201), None);
}

/// AC7: the station callsign outranks a partner in a shared bucket.
#[test]
fn station_outranks_partner_in_shared_bucket() {
    let mut table = HashTable::new();
    table.set_station_callsign("W5AU");
    table.set_partners(&["K0ATH".into()]);
    assert_eq!(table.lookup_12bit_hash(2353), Some("W5AU".to_string()));
    assert_eq!(
        table.lookup_22bit_hash(hash22("K0ATH")),
        Some("K0ATH".to_string()),
        "different 22-bit buckets: the partner still resolves there"
    );
}

/// AC4: an engaged Fox wins its 10-bit bucket over a learned callsign and
/// over the station callsign; disengaging leaves the bucket ambiguous.
#[test]
fn engaged_fox_wins_its_10bit_bucket() {
    let mut parser = MessageParser::new();
    parser.set_hound_foxes(&["KH1/KH7Z".into()]);
    parser.add_callsign("K0AZP");
    assert_eq!(
        parser.hash_table.lookup_10bit_hash(201),
        Some("KH1/KH7Z".to_string())
    );

    let mut station_collides = MessageParser::new();
    station_collides.set_station_callsign("K0AZP");
    station_collides.set_hound_foxes(&["KH1/KH7Z".into()]);
    assert_eq!(
        station_collides.hash_table.lookup_10bit_hash(201),
        Some("KH1/KH7Z".to_string())
    );
    for call in distinct_callsigns(0xF0C5, 5_000) {
        station_collides.add_callsign(&call);
    }
    assert_eq!(
        station_collides.hash_table.lookup_10bit_hash(201),
        Some("KH1/KH7Z".to_string()),
        "after 5,000 more learned"
    );

    parser.set_hound_foxes(&[]);
    assert!(parser.learned_callsigns().contains(&"KH1/KH7Z".to_string()));
    assert!(parser.learned_callsigns().contains(&"K0AZP".to_string()));
    assert_eq!(parser.hash_table.lookup_10bit_hash(201), None);
}

/// AC9: each `set_active_partners` call replaces the previous set.
#[test]
fn partner_pins_are_replaced_not_accumulated() {
    let mut parser = MessageParser::new();
    parser.add_callsign("K0BTW");
    parser.set_active_partners(&["K0ATH".into()]);
    assert_eq!(
        parser.hash_table.lookup_12bit_hash(2353),
        Some("K0ATH".to_string())
    );
    assert_ne!(hash12("K1ABC"), 2353);
    parser.set_active_partners(&["K1ABC".into()]);
    assert_eq!(parser.hash_table.lookup_12bit_hash(2353), None);
    parser.set_active_partners(&[]);
    assert_eq!(parser.hash_table.lookup_12bit_hash(2353), None);
}

/// AC8: replaying `learned_callsigns()` reproduces order and resolution in
/// all three widths.
#[test]
fn learned_callsigns_round_trip_preserves_order_and_resolution() {
    let mut original = HashTable::new();
    for call in distinct_callsigns(0x0EB1D, 1_000) {
        original.add_callsign(&call);
    }
    original.add_callsign("K0ATH");
    original.add_callsign("K0BTW");

    let mut replayed = HashTable::new();
    for call in original.learned_callsigns() {
        replayed.add_callsign(&call);
    }
    assert_eq!(original.learned_callsigns(), replayed.learned_callsigns());
    for hash in 0..4096 {
        assert_eq!(
            original.lookup_12bit_hash(hash),
            replayed.lookup_12bit_hash(hash),
            "12-bit {hash}"
        );
    }
    for hash in 0..1024 {
        assert_eq!(
            original.lookup_10bit_hash(hash),
            replayed.lookup_10bit_hash(hash),
            "10-bit {hash}"
        );
    }
    for call in original.learned_callsigns() {
        let hash = hash22(&call);
        assert_eq!(
            original.lookup_22bit_hash(hash),
            replayed.lookup_22bit_hash(hash),
            "22-bit {call}"
        );
    }
    assert_eq!(replayed.lookup_12bit_hash(2353), None, "collision kept");
}
