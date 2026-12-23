//! cqdx.io integration startup.
//!
//! Builds the [`crate::cqdx_bridge::CqdxBridge`] from `[network.cqdx]`,
//! runs its first load and spawns its pollers:
//!
//! - PAN-93: the bridge registers and its spot poller runs whether or not
//!   the first load succeeds; spot polling waits for the needed list.
//! - PAN-385: the all-band needed-activity poller runs only when band
//!   hopping's needed trigger is on.
//! - PAN-562: the spot poller gets the TUI message sender that
//!   `start_tui_pipeline` kept on the coordinator (`tui_msg_tx`), so cqdx
//!   live spots reach DX Hunter. Headless runs pass `None`.
//!
//! No-op (degraded mode) when cqdx.io is not configured.

use tracing::{info, warn};

use super::band_hop;
use crate::message_bus::ComponentId;

impl super::ApplicationCoordinator {
    /// Start the cqdx.io bridge and its pollers. Must run after
    /// `start_pipeline`, which opens the TUI message channel; warns if the
    /// TUI is expected but its channel is not open yet (PAN-562).
    pub(super) async fn start_cqdx_component(&mut self) {
        let config = self.config.read().await;
        if let Some(bridge) = crate::cqdx_bridge::CqdxBridge::from_config(
            &config.network.cqdx,
            self.cached_lookup.clone(),
        )
        .map(|b| {
            b.with_operating_frequency(self.operating_frequency_hz.clone())
                .with_worked_references(self.worked_references.clone())
        }) {
            drop(config);
            // PAN-93: the bridge registers and its poller runs whether or
            // not this first attempt succeeds. Whatever did not load is
            // marked unavailable on the lookup (readiness strip) and the
            // poller retries it; spot polling waits for the needed list.
            let bridge = std::sync::Arc::new(bridge);
            match bridge.startup().await {
                Ok(()) => info!("cqdx.io integration initialized"),
                Err(e) => warn!(
                    "cqdx.io startup incomplete ({e}); needed lists unavailable, retrying in the background"
                ),
            }
            if !self.headless && self.tui_msg_tx.is_none() {
                warn!(
                    "cqdx.io spots will not reach DX Hunter: the TUI channel is not open \
                     (start_cqdx_component ran before start_pipeline)"
                );
            }
            let poller_handle = bridge.spawn_spot_poller(
                self.shutdown_signal.clone(),
                self.last_decode_timestamp.clone(),
                None,
                // PAN-562: the sender start_tui_pipeline kept; None when headless.
                self.tui_msg_tx.clone(),
            );
            // Wrap the JoinHandle<()> into JoinHandle<Result<()>> for named_task_handles
            let wrapped = tokio::spawn(async move {
                poller_handle
                    .await
                    .map_err(|e| anyhow::anyhow!("cqdx poller join error: {}", e))?;
                Ok(())
            });
            self.named_task_handles
                .push((ComponentId::DxCluster, wrapped));
            // PAN-385: the all-band needed-activity poll feeds the band
            // hopper's needed trigger, so it runs only when that is on.
            let opportunity_candidates = {
                let config = self.config.read().await;
                let hopping = &config.autonomous.band_hopping;
                (hopping.enabled && hopping.needed_activity)
                    .then(|| band_hop::opportunity_candidate_bands(&config.autonomous))
            };
            if let Some(candidates) = opportunity_candidates {
                let opportunity_handle = bridge.spawn_opportunity_poller(
                    self.shutdown_signal.clone(),
                    self.last_decode_timestamp.clone(),
                    candidates,
                );
                let wrapped = tokio::spawn(async move {
                    opportunity_handle.await.map_err(|e| {
                        anyhow::anyhow!("cqdx opportunity poller join error: {}", e)
                    })?;
                    Ok(())
                });
                self.named_task_handles
                    .push((ComponentId::DxCluster, wrapped));
            }
            self.cqdx_bridge = Some(bridge);
        } else {
            drop(config);
            info!("cqdx.io integration not configured, running in degraded mode");
        }
    }
}
