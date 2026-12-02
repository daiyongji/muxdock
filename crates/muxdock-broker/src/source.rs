//! Client sources for per-source admission limits (ADR-0253).
//!
//! A source is the address that rate limits and per-source caps count
//! against. Source addresses are never rendered in events or metrics.

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv6Addr},
    sync::{Arc, Mutex, PoisonError},
};

use axum::http::HeaderMap;

/// Return the source key for one connection.
///
/// With `trust_proxy_headers`, the first valid `X-Forwarded-For` entry wins;
/// the deployment's proxy must overwrite that header. IPv4 and IPv4-mapped
/// IPv6 addresses are used as they are. Other IPv6 addresses are reduced to
/// their /64 prefix, because one subscriber usually holds a whole /64 and
/// could otherwise present a new address for every connection.
pub fn source_key(peer: IpAddr, headers: &HeaderMap, trust_proxy_headers: bool) -> IpAddr {
    if trust_proxy_headers {
        let forwarded = headers
            .get("x-forwarded-for")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(',').next())
            .map(str::trim)
            .and_then(|value| value.parse::<IpAddr>().ok());
        if let Some(forwarded) = forwarded {
            return normalize(forwarded);
        }
    }
    normalize(peer)
}

fn normalize(source: IpAddr) -> IpAddr {
    match source {
        IpAddr::V4(_) => source,
        IpAddr::V6(address) => {
            if let Some(mapped) = address.to_ipv4_mapped() {
                return IpAddr::V4(mapped);
            }
            if address.is_loopback() {
                return source;
            }
            let [a, b, c, d, ..] = address.segments();
            IpAddr::V6(Ipv6Addr::new(a, b, c, d, 0, 0, 0, 0))
        }
    }
}

/// Whether per-source caps apply to `source`.
///
/// A loopback source means the broker cannot tell clients apart: a local
/// proxy that does not pass a trusted `X-Forwarded-For`, or a local test.
/// Capping it would turn every per-source cap into a global one.
pub fn is_capped(source: IpAddr) -> bool {
    !source.is_loopback()
}

/// Live uses per source, refused past a fixed limit.
pub struct SourceCounter {
    limit: usize,
    counts: Mutex<HashMap<IpAddr, usize>>,
}

impl SourceCounter {
    pub fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            limit,
            counts: Mutex::new(HashMap::new()),
        })
    }

    /// Take one use for `source`, or `None` when it already holds the limit.
    /// Uncapped sources always get a permit that counts nothing.
    pub fn try_acquire(self: &Arc<Self>, source: IpAddr) -> Option<SourcePermit> {
        if !is_capped(source) {
            return Some(SourcePermit {
                counter: None,
                source,
            });
        }
        let mut counts = self.counts.lock().unwrap_or_else(PoisonError::into_inner);
        let count = counts.entry(source).or_insert(0);
        if *count >= self.limit {
            return None;
        }
        *count += 1;
        drop(counts);
        Some(SourcePermit {
            counter: Some(Arc::clone(self)),
            source,
        })
    }

    #[cfg(test)]
    fn count(&self, source: IpAddr) -> usize {
        self.counts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&source)
            .copied()
            .unwrap_or(0)
    }

    #[cfg(test)]
    fn tracked_sources(&self) -> usize {
        self.counts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

/// One use of a [`SourceCounter`], released on drop.
pub struct SourcePermit {
    counter: Option<Arc<SourceCounter>>,
    source: IpAddr,
}

impl Drop for SourcePermit {
    fn drop(&mut self) {
        let Some(counter) = self.counter.take() else {
            return;
        };
        let mut counts = counter
            .counts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(count) = counts.get_mut(&self.source) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                counts.remove(&self.source);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use std::net::Ipv4Addr;

    fn v4(last: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(203, 0, 113, last))
    }

    #[test]
    fn proxy_source_is_ignored_by_default() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "203.0.113.7".parse().unwrap());
        let peer = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));
        assert_eq!(source_key(peer, &headers, false), peer);
    }

    #[test]
    fn trusted_proxy_uses_first_valid_forwarded_source() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "203.0.113.7, 192.0.2.5".parse().unwrap());
        let peer = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));
        assert_eq!(source_key(peer, &headers, true), v4(7));
    }

    #[test]
    fn malformed_proxy_source_falls_back_and_mapped_ipv6_is_normalized() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-for", "not-an-ip".parse().unwrap());
        let peer = IpAddr::V6(Ipv4Addr::new(192, 0, 2, 9).to_ipv6_mapped());
        assert_eq!(
            source_key(peer, &headers, true),
            IpAddr::V4(Ipv4Addr::new(192, 0, 2, 9))
        );
    }

    #[test]
    fn ipv6_sources_share_their_slash_64() {
        let headers = HeaderMap::new();
        let first: IpAddr = "2001:db8:1:2:aaaa::1".parse().unwrap();
        let second: IpAddr = "2001:db8:1:2:bbbb::2".parse().unwrap();
        let other: IpAddr = "2001:db8:1:3::1".parse().unwrap();
        let prefix: IpAddr = "2001:db8:1:2::".parse().unwrap();
        assert_eq!(source_key(first, &headers, false), prefix);
        assert_eq!(source_key(second, &headers, false), prefix);
        assert_ne!(source_key(other, &headers, false), prefix);
    }

    #[test]
    fn loopback_stays_loopback_and_is_not_capped() {
        let headers = HeaderMap::new();
        let v6_loopback = IpAddr::V6(Ipv6Addr::LOCALHOST);
        assert_eq!(source_key(v6_loopback, &headers, false), v6_loopback);
        assert!(!is_capped(v6_loopback));
        assert!(!is_capped(IpAddr::V4(Ipv4Addr::LOCALHOST)));
        assert!(is_capped(v4(1)));
    }

    #[test]
    fn counter_refuses_past_the_limit_and_releases_on_drop() {
        let counter = SourceCounter::new(2);
        let first = counter.try_acquire(v4(1)).unwrap();
        let _second = counter.try_acquire(v4(1)).unwrap();
        assert!(counter.try_acquire(v4(1)).is_none());
        assert!(counter.try_acquire(v4(2)).is_some());
        drop(first);
        assert_eq!(counter.count(v4(1)), 1);
        assert!(counter.try_acquire(v4(1)).is_some());
    }

    #[test]
    fn counter_forgets_idle_sources_and_never_counts_loopback() {
        let counter = SourceCounter::new(1);
        let permit = counter.try_acquire(v4(1)).unwrap();
        drop(permit);
        assert_eq!(counter.tracked_sources(), 0);
        let loopback = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let _held: Vec<_> = (0..4)
            .map(|_| counter.try_acquire(loopback).unwrap())
            .collect();
        assert_eq!(counter.tracked_sources(), 0);
    }
}
