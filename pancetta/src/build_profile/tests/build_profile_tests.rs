//! PAN-588: the compile-time build profile and its operator-facing name.
use super::*;

#[test]
fn debug_is_development_and_release_is_not() {
    assert!(is_development_profile("debug"));
    assert_eq!(profile_label("debug"), "development");
    assert!(!is_development_profile("release"));
    assert_eq!(profile_label("release"), "release");
}

#[test]
fn build_profile_matches_debug_assertions() {
    // Every workspace profile that turns debug assertions on inherits dev,
    // so Cargo reports `debug` exactly for those builds.
    assert_eq!(BUILD_PROFILE == "debug", cfg!(debug_assertions));
    assert_eq!(is_development_build(), cfg!(debug_assertions));
    assert_eq!(
        profile_label(BUILD_PROFILE),
        if cfg!(debug_assertions) {
            "development"
        } else {
            "release"
        }
    );
}
