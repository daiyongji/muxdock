use std::{
    collections::HashMap,
    net::IpAddr,
    time::{Duration, Instant},
};

const TOKEN_UNITS: u128 = 60_000_000_000;

#[derive(Debug, Clone, Copy)]
pub struct BucketLimit {
    pub per_minute: u32,
    pub burst: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct SourceRateConfig {
    pub open: BucketLimit,
    pub join: BucketLimit,
    pub failed_join: BucketLimit,
    pub max_sources: usize,
    pub idle_ttl: Duration,
}

struct TokenBucket {
    limit: BucketLimit,
    available_units: u128,
    last_refill: Instant,
}

impl TokenBucket {
    fn new(limit: BucketLimit, now: Instant) -> Self {
        Self {
            limit,
            available_units: u128::from(limit.burst) * TOKEN_UNITS,
            last_refill: now,
        }
    }

    fn has_token(&mut self, now: Instant) -> bool {
        self.refill(now);
        self.available_units >= TOKEN_UNITS
    }

    fn try_take(&mut self, now: Instant) -> bool {
        if !self.has_token(now) {
            return false;
        }
        self.available_units -= TOKEN_UNITS;
        true
    }

    fn put_back(&mut self, now: Instant) {
        self.refill(now);
        let capacity = u128::from(self.limit.burst) * TOKEN_UNITS;
        self.available_units = self
            .available_units
            .saturating_add(TOKEN_UNITS)
            .min(capacity);
    }

    fn refill(&mut self, now: Instant) {
        let Some(elapsed) = now.checked_duration_since(self.last_refill) else {
            return;
        };
        self.last_refill = now;
        let refill = elapsed
            .as_nanos()
            .saturating_mul(u128::from(self.limit.per_minute));
        let capacity = u128::from(self.limit.burst) * TOKEN_UNITS;
        self.available_units = self.available_units.saturating_add(refill).min(capacity);
    }
}

struct SourceBuckets {
    open: TokenBucket,
    join: TokenBucket,
    failed_join: TokenBucket,
    last_seen: Instant,
}

impl SourceBuckets {
    fn new(config: SourceRateConfig, now: Instant) -> Self {
        Self {
            open: TokenBucket::new(config.open, now),
            join: TokenBucket::new(config.join, now),
            failed_join: TokenBucket::new(config.failed_join, now),
            last_seen: now,
        }
    }
}

/// Bounded per-source admission state. Source addresses are never rendered.
pub struct SourceRateLimiter {
    config: SourceRateConfig,
    sources: HashMap<IpAddr, SourceBuckets>,
}

impl SourceRateLimiter {
    pub(crate) fn new(config: SourceRateConfig) -> Self {
        Self {
            config,
            sources: HashMap::new(),
        }
    }

    pub(crate) fn allow_open(&mut self, source: IpAddr, now: Instant) -> bool {
        self.source(source, now)
            .is_some_and(|buckets| buckets.open.try_take(now))
    }

    pub(crate) fn allow_join(&mut self, source: IpAddr, now: Instant) -> bool {
        self.source(source, now)
            .is_some_and(|buckets| buckets.join.try_take(now) && buckets.failed_join.try_take(now))
    }

    pub(crate) fn refund_failed_join(&mut self, source: IpAddr, now: Instant) {
        if let Some(buckets) = self.sources.get_mut(&source) {
            buckets.last_seen = now;
            buckets.failed_join.put_back(now);
        }
    }

    pub(crate) fn prune(&mut self, now: Instant) {
        let idle_ttl = self.config.idle_ttl;
        self.sources.retain(|_, buckets| {
            now.checked_duration_since(buckets.last_seen)
                .is_none_or(|idle| idle < idle_ttl)
        });
    }

    fn source(&mut self, source: IpAddr, now: Instant) -> Option<&mut SourceBuckets> {
        if self.sources.contains_key(&source) {
            let buckets = self.sources.get_mut(&source)?;
            buckets.last_seen = now;
            return Some(buckets);
        }
        if self.sources.len() >= self.config.max_sources {
            self.prune(now);
        }
        if self.sources.len() >= self.config.max_sources {
            return None;
        }
        self.sources
            .insert(source, SourceBuckets::new(self.config, now));
        self.sources.get_mut(&source)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use std::net::{IpAddr, Ipv4Addr};

    fn source(last_octet: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(192, 0, 2, last_octet))
    }

    fn config() -> SourceRateConfig {
        SourceRateConfig {
            open: BucketLimit {
                per_minute: 60,
                burst: 2,
            },
            join: BucketLimit {
                per_minute: 120,
                burst: 3,
            },
            failed_join: BucketLimit {
                per_minute: 60,
                burst: 1,
            },
            max_sources: 2,
            idle_ttl: Duration::from_secs(10),
        }
    }

    #[test]
    fn token_bucket_enforces_burst_and_refills_continuously() {
        let now = Instant::now();
        let mut limiter = SourceRateLimiter::new(config());
        assert!(limiter.allow_open(source(1), now));
        assert!(limiter.allow_open(source(1), now));
        assert!(!limiter.allow_open(source(1), now));
        assert!(limiter.allow_open(source(1), now + Duration::from_secs(1)));
    }

    #[test]
    fn join_reserves_failed_budget_and_refund_restores_it() {
        let now = Instant::now();
        let mut limiter = SourceRateLimiter::new(config());
        assert!(limiter.allow_open(source(1), now));
        assert!(limiter.allow_join(source(1), now));
        assert!(!limiter.allow_join(source(1), now));
        limiter.refund_failed_join(source(1), now);
        assert!(limiter.allow_join(source(1), now));
        assert!(limiter.allow_join(source(1), now + Duration::from_secs(1)));
    }

    #[test]
    fn source_table_is_bounded_and_reuses_expired_slots() {
        let now = Instant::now();
        let mut config = config();
        config.max_sources = 1;
        let mut limiter = SourceRateLimiter::new(config);
        assert!(limiter.allow_open(source(1), now));
        assert!(!limiter.allow_open(source(2), now));
        assert!(limiter.allow_open(source(2), now + Duration::from_secs(10)));
        assert_eq!(limiter.sources.len(), 1);
        assert!(limiter.sources.contains_key(&source(2)));
    }
}
