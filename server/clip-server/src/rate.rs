//! Request limits, kept in memory. One server instance is assumed.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::Instant;

use uuid::Uuid;

use crate::error::{Error, Result};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Who {
    Ip(IpAddr),
    User(Uuid),
}

/// `burst` requests at once, then one more every `every` seconds.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rule {
    name: &'static str,
    burst: u32,
    every: u32,
}

const fn rule(name: &'static str, burst: u32, every: u32) -> Rule {
    Rule { name, burst, every }
}

pub const LOGIN: Rule = rule("login", 20, 10);
pub const UPLOAD: Rule = rule("upload", 60, 20);
pub const WRITE: Rule = rule("write", 60, 2);
pub const FRIEND: Rule = rule("friend", 20, 60);
pub const REPORT: Rule = rule("report", 10, 300);
pub const ALIVE: Rule = rule("alive", 30, 10);
pub const REDEEM: Rule = rule("redeem", 120, 1);
/// Applied to every request, per address and per second.
const ANY_BURST: f64 = 200.0;
const ANY_PER_SECOND: f64 = 20.0;

const MAX_KEYS: usize = 100_000;

struct Bucket {
    tokens: f64,
    at: Instant,
    full_after: f64,
}

#[derive(Default)]
pub struct Limiter {
    buckets: Mutex<HashMap<(Who, &'static str), Bucket>>,
}

fn network(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => {
            let mut s = v6.segments();
            s[4..].fill(0);
            IpAddr::from(s)
        }
        v4 => v4,
    }
}

impl Who {
    /// An IPv6 customer owns a whole /64, so it counts as one address.
    pub fn network(self) -> Self {
        match self {
            Self::Ip(ip) => Self::Ip(network(ip)),
            user => user,
        }
    }
}

impl Limiter {
    pub fn any(&self, ip: IpAddr) -> Result<()> {
        self.take(Who::Ip(ip), "any", ANY_BURST, ANY_PER_SECOND)
    }

    pub fn check(&self, who: Who, rule: Rule) -> Result<()> {
        self.take(who, rule.name, f64::from(rule.burst), 1.0 / f64::from(rule.every))
    }

    fn take(&self, who: Who, name: &'static str, burst: f64, per_second: f64) -> Result<()> {
        let who = who.network();
        let now = Instant::now();
        let mut buckets = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        if buckets.len() >= MAX_KEYS && !buckets.contains_key(&(who, name)) {
            buckets.retain(|_, b| now.duration_since(b.at).as_secs_f64() < b.full_after);
            if buckets.len() >= MAX_KEYS {
                return Err(Error::TooMany);
            }
        }
        let bucket =
            buckets.entry((who, name)).or_insert(Bucket { tokens: burst, at: now, full_after: burst / per_second });
        bucket.tokens = (bucket.tokens + now.duration_since(bucket.at).as_secs_f64() * per_second).min(burst);
        bucket.at = now;
        if bucket.tokens < 1.0 {
            return Err(Error::TooMany);
        }
        bucket.tokens -= 1.0;
        Ok(())
    }

    /// Forgets addresses that are back to a full allowance.
    pub fn sweep(&self) {
        let now = Instant::now();
        let mut buckets = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        buckets.retain(|_, b| now.duration_since(b.at).as_secs_f64() < b.full_after);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stops_after_the_burst_and_counts_a_whole_ipv6_network_once() {
        let limiter = Limiter::default();
        for i in 0..REPORT.burst {
            let ip = format!("2001:db8:1:2::{i:x}").parse().unwrap();
            limiter.check(Who::Ip(ip), REPORT).unwrap();
        }
        assert!(limiter.check(Who::Ip("2001:db8:1:2:ffff::1".parse().unwrap()), REPORT).is_err());
        limiter.check(Who::Ip("2001:db8:1:3::1".parse().unwrap()), REPORT).unwrap();
        limiter.check(Who::Ip("2001:db8:1:2::1".parse().unwrap()), LOGIN).unwrap();
    }
}
