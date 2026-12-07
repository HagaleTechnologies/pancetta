#![forbid(unsafe_code)]
//! # pancetta-hamlib
//!
//! Hamlib CAT control over `rigctld` — frequency, mode, and PTT for the
//! Yaesu FTdx10 and any other rig hamlib supports.
//!
//! Two paths used to live in this crate: a native libhamlib FFI binding
//! and a `rigctld` TCP client. The FFI path was never validated on real
//! hardware and has been removed; what's left is the active rigctld path
//! plus a pure-Rust mock for unit tests.
//!
//! ## Quick start
//!
//! ```no_run
//! use pancetta_hamlib::{RigctldClient, RigctldConfig, RigControl, Vfo};
//!
//! #[tokio::main]
//! async fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let rig = RigctldClient::new(RigctldConfig {
//!         host: "127.0.0.1".to_string(),
//!         port: 4532,
//!         ..Default::default()
//!     });
//!     rig.connect().await?;
//!     let freq = rig.get_frequency(Vfo::Current).await?;
//!     println!("On {:.3} MHz", freq as f64 / 1_000_000.0);
//!     Ok(())
//! }
//! ```
//!
//! ## Mock rig for testing
//!
//! ```
//! use pancetta_hamlib::{MockRig, RigControl, Vfo};
//!
//! #[tokio::main]
//! async fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let rig = MockRig::default();
//!     rig.connect().await?;
//!     rig.set_frequency(Vfo::A, 14_200_000).await?;
//!     assert_eq!(rig.get_frequency(Vfo::A).await?, 14_200_000);
//!     Ok(())
//! }
//! ```

#![deny(missing_docs)]
#![warn(clippy::all)]

pub mod data_mode;
pub mod error;
pub mod model_catalog;
mod model_catalog_generated;
pub mod models;
pub mod rig;
pub mod rigctld;

#[cfg(feature = "mock-rig")]
pub mod mock;

// Public surface — what the rest of the workspace depends on.
pub use data_mode::{DataModePolicy, DataModeReadiness};
pub use error::{ContextualError, ContextualResult, ErrorContext, ErrorSeverity, HamlibError};
pub use model_catalog::{
    catalog_id_by_macro, resolve_model, CatalogEntry, ModelResolutionError, HAMLIB_MODEL_CATALOG,
};
pub use models::{
    find_supported_rig, normalize_rig_model, render_supported_rigs_markdown, Band, HardwareTest,
    Mode, RigCapabilities, RigModelType, SupportedRig, Vfo, SUPPORTED_RIGS,
};
pub use rig::{
    ConnectionState, PttState, ReceiveGain, ReceiveGainCapabilities, RigConfig, RigControl,
    RigStatus, TxMeter, TxMeterLevels,
};
pub use rigctld::{ManagedPttAuthority, RigctldClient, RigctldConfig};

#[cfg(feature = "mock-rig")]
pub use mock::{MockRig, MockRigConfig, MockTxMeters};

/// Convenience `Result` alias bound to [`HamlibError`].
pub type HamlibResult<T> = std::result::Result<T, HamlibError>;

/// Crate version, taken from `Cargo.toml` at compile time.
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_version() {
        let v = version();
        assert!(!v.is_empty());
        assert!(v.chars().any(|c| c.is_ascii_digit()));
    }
}
