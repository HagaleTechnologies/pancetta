//! PAN-588: the Cargo profile that built this binary.
//!
//! A development build compiles the code outside the decoder at
//! `opt-level = 1` with debug assertions and overflow checks. Since PAN-648
//! it compiles the decoder as release does, at `opt-level = 3` without
//! either check, so its decoder CPU is within 5 % of release on the fixture
//! recordings. The station still says it is a development build at startup,
//! in the TUI and in `pancetta info`.

/// Cargo's `PROFILE` for this build: `debug` for the dev and test profiles,
/// `release` for release, release-fast and bench (emitted by `build.rs`).
pub const BUILD_PROFILE: &str = env!("PANCETTA_BUILD_PROFILE");

/// Whether a Cargo `PROFILE` value names a development build.
pub fn is_development_profile(profile: &str) -> bool {
    profile == "debug"
}

/// Whether this binary is a development build.
pub fn is_development_build() -> bool {
    is_development_profile(BUILD_PROFILE)
}

/// The operator-facing name of a Cargo `PROFILE` value: `development` for
/// `debug`, the value itself otherwise.
pub fn profile_label(profile: &str) -> &str {
    if is_development_profile(profile) {
        "development"
    } else {
        profile
    }
}

#[cfg(test)]
#[path = "build_profile/tests/build_profile_tests.rs"]
mod build_profile_tests;
