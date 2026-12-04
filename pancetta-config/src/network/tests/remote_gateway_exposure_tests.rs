//! PAN-524: the gateway's network-exposure opt-in is one policy, shared by
//! config validation and the coordinator's bind path.

use super::*;
use std::net::SocketAddr;

fn gateway(allow_network_exposure: bool) -> RemoteGatewayConfig {
    RemoteGatewayConfig {
        allow_network_exposure,
        ..RemoteGatewayConfig::default()
    }
}

fn addr(text: &str) -> SocketAddr {
    text.parse().unwrap()
}

#[test]
fn bind_exposure_requires_opt_in_only_off_loopback() {
    for bind in ["127.0.0.1:4080", "[::1]:4080"] {
        assert!(
            gateway(false).check_bind_exposure(addr(bind)).is_ok(),
            "loopback {bind} needs no opt-in"
        );
    }
    for bind in ["0.0.0.0:4080", "[::]:4080", "[::ffff:127.0.0.1]:4080"] {
        assert!(
            gateway(false).check_bind_exposure(addr(bind)).is_err(),
            "non-loopback {bind} needs the opt-in"
        );
        assert!(
            gateway(true).check_bind_exposure(addr(bind)).is_ok(),
            "opted-in {bind} is allowed"
        );
    }
    assert_eq!(
        gateway(false)
            .check_bind_exposure(addr("0.0.0.0:4080"))
            .unwrap_err()
            .to_string(),
        ConfigError::Validation("network.remote_gateway.bind_addr 0.0.0.0:4080 is not a loopback address, so station and contact data would be served unencrypted to the network; bind to 127.0.0.1 or [::1], or set network.remote_gateway.allow_network_exposure = true to accept that".into()).to_string()
    );
}
