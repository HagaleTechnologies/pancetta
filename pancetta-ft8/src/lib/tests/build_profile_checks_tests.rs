//! PAN-648: the decoder's tests keep overflow checks and debug assertions.
//!
//! `[profile.dev.package.pancetta-ft8]` turns both off so a development
//! build decodes at release speed. The test profile inherits dev, so
//! `[profile.test.package.pancetta-ft8]` turns them back on. These tests
//! fail if that override goes. A release-family profile (`cargo test
//! --release`, `--profile release-fast`, `cargo bench`) builds the decoder
//! without the checks on purpose, so there they assert nothing.

/// Cargo's `PROFILE` for this build, emitted by `build.rs`: `debug` for dev,
/// test and profiles inheriting them, `release` for the release family.
fn development_family_profile() -> bool {
    env!("PANCETTA_FT8_BUILD_PROFILE") == "debug"
}

/// The panic message `probe` raised, or `None` if it returned normally.
fn panic_message(probe: impl FnOnce() + std::panic::UnwindSafe) -> Option<String> {
    let payload = std::panic::catch_unwind(probe).err()?;
    Some(
        payload
            .downcast_ref::<&str>()
            .map(|s| (*s).to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_default(),
    )
}

#[test]
fn decoder_tests_run_with_debug_assertions() {
    if !development_family_profile() {
        return;
    }
    let message = panic_message(|| debug_assert!(std::hint::black_box(false), "PAN-648 probe"))
        .expect(
            "debug_assert! did not fire in pancetta-ft8's test build: \
             [profile.test.package.pancetta-ft8] must set debug-assertions = true",
        );
    assert!(message.contains("PAN-648 probe"), "{message}");
}

#[test]
fn decoder_tests_run_with_overflow_checks() {
    if !development_family_profile() {
        return;
    }
    let max = std::hint::black_box(u8::MAX);
    let message = panic_message(move || {
        let _ = max + std::hint::black_box(1u8);
    })
    .expect(
        "u8::MAX + 1 wrapped in pancetta-ft8's test build: \
         [profile.test.package.pancetta-ft8] must set overflow-checks = true",
    );
    assert!(
        message.contains("attempt to add with overflow"),
        "{message}"
    );
}
