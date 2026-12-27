//! PAN-582: argument parsing behaviour for the `opt_profile` collector.

use super::*;

fn sv(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

#[test]
fn protocol_default_budgets() {
    assert_eq!(default_budgets_ms(Protocol::Ft8), vec![0, 1000, 250]);
    assert_eq!(default_budgets_ms(Protocol::Ft4), vec![0, 800, 250]);

    // The defaults follow --protocol, in either flag order.
    let cli = parse(&sv(&["--protocol", "ft4"])).expect("parse");
    match cli {
        Cli::Flags(a) => assert_eq!(a.budgets_ms, vec![0, 800, 250]),
        Cli::Legacy(_) => panic!("flag form"),
    }
    let cli = parse(&sv(&["--budgets", "unlimited,100", "--protocol", "ft4"])).expect("parse");
    match cli {
        Cli::Flags(a) => assert_eq!(a.budgets_ms, vec![0, 100]),
        Cli::Legacy(_) => panic!("flag form"),
    }
}

#[test]
fn window_modes_parse() {
    for (text, want) in [
        ("recorded", WindowSpec::Recorded),
        ("production", WindowSpec::Production),
        ("12345", WindowSpec::Samples(12345)),
    ] {
        let cli = parse(&sv(&["--window", text])).expect("parse");
        match cli {
            Cli::Flags(a) => assert_eq!(a.window, want, "--window {text}"),
            Cli::Legacy(_) => panic!("flag form"),
        }
    }
    assert!(parse(&sv(&["--window", "sideways"])).is_err());
}

#[test]
fn unknown_flag_is_usage_error() {
    let err = parse(&sv(&["--frobnicate"])).expect_err("usage error");
    assert!(err.0.contains("unknown flag"));
}

#[test]
fn legacy_positional_form_parses() {
    let cli = parse(&sv(&["some/dir", "prod", "0", "1", "out.tsv"])).expect("parse");
    match cli {
        Cli::Legacy(l) => {
            assert_eq!(l.wav_dir, "some/dir");
            assert_eq!(l.mode, Mode::Prod);
            assert_eq!(l.budget_ms, 0);
            assert_eq!(l.repeat, 1);
            assert_eq!(l.out_tsv.as_deref(), Some("out.tsv"));
        }
        Cli::Flags(_) => panic!("legacy form"),
    }
    // Without the TSV argument.
    let cli = parse(&sv(&["some/dir", "native", "250", "3"])).expect("parse");
    match cli {
        Cli::Legacy(l) => {
            assert_eq!(l.mode, Mode::Native);
            assert_eq!(l.budget_ms, 250);
            assert_eq!(l.repeat, 3);
            assert!(l.out_tsv.is_none());
        }
        Cli::Flags(_) => panic!("legacy form"),
    }
}

#[test]
fn stub_build_is_refused_with_submodule_hint() {
    let err = check_reference_decoder(false).expect_err("stub refused");
    assert_eq!(format!("{err}"), err.0);
    assert!(err.0.contains("git submodule update --init --recursive"));
    assert!(check_reference_decoder(true).is_ok());
}

#[test]
fn ft4_without_corpus_is_usage_error() {
    let err = check_ft4_corpus(Protocol::Ft4, None).expect_err("ft4 needs a corpus");
    assert!(err.0.contains("no FT4 recordings in the repository"));
    assert!(check_ft4_corpus(Protocol::Ft4, Some("/tmp/ft4")).is_ok());
    assert!(check_ft4_corpus(Protocol::Ft8, None).is_ok());
}

#[test]
fn flag_defaults() {
    // No arguments at all prints the usage (exit 2); one neutral flag
    // gets every default.
    assert!(parse(&sv(&[])).is_err());
    let cli = parse(&sv(&["--label", "probe"])).expect("parse");
    match cli {
        Cli::Flags(a) => {
            assert_eq!(a.protocol, Protocol::Ft8);
            assert_eq!(a.window, WindowSpec::Recorded);
            assert_eq!(a.budgets_ms, vec![0, 1000, 250]);
            assert_eq!(a.mode, Mode::Prod);
            assert_eq!(a.threads, 1);
            assert!(a.ldpc_iterations.is_none());
            assert!(a.bp_early_stop);
            assert_eq!(a.label, "probe");
            assert!(a.corpus.is_none());
            assert!(a.json.is_none());
        }
        Cli::Legacy(_) => panic!("flag form"),
    }
}

#[test]
fn station_preset_sets_default_budgets() {
    let cli = parse(&sv(&["--station-preset", "deep"])).expect("parse");
    match cli {
        Cli::Flags(a) => {
            assert_eq!(a.station_preset.as_deref(), Some("deep"));
            assert_eq!(a.budgets_ms, vec![0, 1000]);
        }
        Cli::Legacy(_) => panic!("flag form"),
    }
    let cli = parse(&sv(&["--station-preset", "standard"])).expect("parse");
    match cli {
        Cli::Flags(a) => assert_eq!(a.budgets_ms, vec![0, 250]),
        Cli::Legacy(_) => panic!("flag form"),
    }
    // An explicit --budgets wins, in either flag order.
    let cli = parse(&sv(&[
        "--budgets",
        "unlimited,1000,1000,1000",
        "--station-preset",
        "deep",
        "--candidates",
    ]))
    .expect("parse");
    match cli {
        Cli::Flags(a) => {
            assert_eq!(a.budgets_ms, vec![0, 1000, 1000, 1000]);
            assert!(a.candidates);
        }
        Cli::Legacy(_) => panic!("flag form"),
    }
    // Without the flags, nothing changes.
    let cli = parse(&sv(&["--label", "probe"])).expect("parse");
    match cli {
        Cli::Flags(a) => {
            assert!(a.station_preset.is_none());
            assert!(!a.candidates);
            assert_eq!(a.budgets_ms, vec![0, 1000, 250]);
        }
        Cli::Legacy(_) => panic!("flag form"),
    }
}

#[test]
fn station_preset_rejects_ft4_and_unknown_names() {
    let err =
        parse(&sv(&["--protocol", "ft4", "--station-preset", "deep"])).expect_err("ft4 refused");
    assert!(err.0.contains("FT8 only"), "{}", err.0);
    let err = parse(&sv(&["--station-preset", "max"])).expect_err("unknown refused");
    assert!(err.0.contains("eco"), "{}", err.0);
    let err = parse(&sv(&["--protocol", "ft4", "--candidates"])).expect_err("ft4 refused");
    assert!(err.0.contains("FT8 only"), "{}", err.0);
}

#[test]
fn bp_early_stop_parses_on_and_off() {
    for (text, want) in [("on", true), ("off", false)] {
        let cli = parse(&sv(&["--bp-early-stop", text])).expect("parse");
        match cli {
            Cli::Flags(a) => assert_eq!(a.bp_early_stop, want, "--bp-early-stop {text}"),
            Cli::Legacy(_) => panic!("flag form"),
        }
    }
    let err = parse(&sv(&["--bp-early-stop", "maybe"])).expect_err("usage error");
    assert!(
        err.0.contains("--bp-early-stop must be on or off"),
        "{}",
        err.0
    );
    let err = parse(&sv(&["--bp-early-stop"])).expect_err("needs a value");
    assert!(err.0.contains("needs a value"), "{}", err.0);
}
