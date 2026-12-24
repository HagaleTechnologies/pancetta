//! PAN-361 / PAN-570: the resolve-time private-target guard shared by every
//! HTTP client whose address the operator writes (alert webhooks, Wavelog).
//!
//! The config-time half lives in `pancetta_config::alerts::restricted_url`;
//! this half filters the addresses a connection really uses, so a public name
//! that resolves (or is rebound) to the station's own network is refused.
use std::net::SocketAddr;
use std::sync::Arc;

/// A DNS lookup for a guarded client (the system resolver in production, a
/// fixed answer in tests).
pub type TargetLookup = Arc<
    dyn Fn(
            String,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = std::io::Result<Vec<SocketAddr>>> + Send>,
        > + Send
        + Sync,
>;

/// The system resolver.
pub fn system_lookup() -> TargetLookup {
    Arc::new(|name| {
        Box::pin(async move { Ok(tokio::net::lookup_host((name.as_str(), 0)).await?.collect()) })
    })
}

/// Keeps only the resolved addresses a guarded client may reach, judged by
/// the same rules as an address written in the URL. Fails when none is left,
/// so a name that resolves only to the station's own network is never
/// contacted. The name is not in the error; it can be part of a secret URL.
pub fn public_addrs(addrs: Vec<SocketAddr>) -> Result<Vec<SocketAddr>, std::io::Error> {
    let public: Vec<SocketAddr> = addrs
        .into_iter()
        .filter(|addr| pancetta_config::alerts::restricted_ip(addr.ip()).is_none())
        .collect();
    if public.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "host resolved to no public address",
        ));
    }
    Ok(public)
}

/// A guarded client's resolver. With `public_only` (no
/// `allow_private_targets`) it keeps only [`public_addrs`]. Filtering at
/// resolve time, on the addresses the connection then uses, also covers a
/// name rebound to a private address after validation.
pub struct PublicOnlyResolver {
    lookup: TargetLookup,
    public_only: bool,
}

impl PublicOnlyResolver {
    /// A resolver over `lookup`; `public_only` drops private answers.
    pub fn new(lookup: TargetLookup, public_only: bool) -> Self {
        Self {
            lookup,
            public_only,
        }
    }
}

impl reqwest::dns::Resolve for PublicOnlyResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let lookup = (self.lookup)(name.as_str().to_owned());
        let public_only = self.public_only;
        Box::pin(async move {
            let mut addrs = lookup.await?;
            if public_only {
                addrs = public_addrs(addrs)?;
            }
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// Installs the resolve-time guard on `builder`. Without
/// `allow_private_targets` the resolver keeps only public addresses and the
/// client ignores proxy environment variables, because a proxy would resolve
/// the target itself and bypass the guard.
pub fn guard_builder(
    builder: reqwest::ClientBuilder,
    allow_private_targets: bool,
    lookup: TargetLookup,
) -> reqwest::ClientBuilder {
    let public_only = !allow_private_targets;
    let builder = builder.dns_resolver(PublicOnlyResolver::new(lookup, public_only));
    if public_only {
        builder.no_proxy()
    } else {
        builder
    }
}
