// SPDX-License-Identifier: LicenseRef-Chromaticity-Proprietary
// SPDX-FileCopyrightText: 2026 Chromaticity

//! ADR-013 §2 source-IP allowlist and §3 inbound rate limits.
//!
//! Everything here is pure: callers pass the current [`Instant`], so the
//! limiter can be driven deterministically in tests without sleeping.
//! [`crate::adapter::UdpOscAdapter`] owns one [`SourceAllowlist`] and one
//! [`InboundRateLimiter`] and consults them on every received datagram.
//!
//! ## Semantics
//!
//! - **Allowlist (§2).** An empty list accepts every sender that can reach
//!   the bound socket: the bind address is the filter ("accept from bound
//!   interface only"). A non-empty list accepts only senders whose IP
//!   matches an entry. Entries are a single address (`192.168.1.20`,
//!   `::1`) or a CIDR block (`192.168.1.0/24`, `fd00::/8`). IPv4-mapped
//!   IPv6 sources (`::ffff:a.b.c.d`) are matched as their IPv4 form.
//!   The list is adapter-wide; ADR-013 also allows a per-mapping list,
//!   which is not implemented.
//! - **Rate limits (§3).** Two token buckets, each holding one second of
//!   burst and refilling continuously:
//!   - an adapter-wide bucket at [`ADAPTER_HARD_CAP_MSGS_PER_SEC`]
//!     (1000 msg/s), the non-configurable ceiling;
//!   - one bucket per concrete OSC address (`/controls/scene/hue`, not the
//!     bound pattern), at the per-route limit. Keying on the concrete
//!     address means each fader on a controller gets its own 100 msg/s,
//!     so ordinary multi-fader traffic is not throttled; the adapter
//!     bucket is the backstop against floods spread over many addresses.
//!
//!   A message must take a token from both buckets to pass. The per-route
//!   table is bounded at [`MAX_TRACKED_ROUTES`]; when it is full, idle
//!   (fully refilled) buckets are evicted, and if none are idle the new
//!   address is charged against the adapter bucket only.
//! - **Diagnostics.** Rejections produce [`OscDiagnostic`] records:
//!   `osc-source-rejected` for every allowlist rejection and
//!   `osc-rate-limited` at most once per second per address.

use core::net::IpAddr;
use std::collections::HashMap;
use std::fmt;
use std::time::{Duration, Instant};

use crate::defaults::DEFAULT_RATE_LIMIT_MSGS_PER_SEC;

/// Adapter-wide inbound ceiling, in messages per second (ADR-013 §3
/// bullet 1 "1000 messages/second hard cap"). Not operator-configurable.
pub const ADAPTER_HARD_CAP_MSGS_PER_SEC: u32 = 1000;

/// Upper bound on concrete OSC addresses tracked by the per-route limiter.
pub const MAX_TRACKED_ROUTES: usize = 1024;

/// Minimum spacing between two `osc-rate-limited` diagnostics for the same
/// address (ADR-013 §3 bullet 3, "no more than 1/s per route").
pub const RATE_LIMIT_DIAGNOSTIC_INTERVAL: Duration = Duration::from_secs(1);

/// One allowlist entry: an address prefix of `prefix_len` bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AllowlistEntry {
    network: IpAddr,
    prefix_len: u8,
}

/// Why an allowlist entry string was rejected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AllowlistParseError {
    /// The entry exactly as supplied.
    pub entry: String,
    /// Human-readable reason.
    pub reason: &'static str,
}

impl fmt::Display for AllowlistParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "invalid allowlist entry '{}': {}",
            self.entry, self.reason
        )
    }
}

impl std::error::Error for AllowlistParseError {}

impl AllowlistEntry {
    /// Parse `a.b.c.d`, `a.b.c.d/n`, an IPv6 address, or `v6/n`.
    pub fn parse(raw: &str) -> Result<Self, AllowlistParseError> {
        let trimmed = raw.trim();
        let fail = |reason| AllowlistParseError {
            entry: raw.to_string(),
            reason,
        };
        let (addr_part, len_part) = match trimmed.split_once('/') {
            Some((a, l)) => (a, Some(l)),
            None => (trimmed, None),
        };
        let addr: IpAddr = addr_part
            .parse()
            .map_err(|_| fail("not an IPv4 or IPv6 address"))?;
        let addr = canonical_ip(addr);
        let max_len = max_prefix_len(addr);
        let prefix_len = match len_part {
            None => max_len,
            Some(l) => {
                let n: u8 = l
                    .parse()
                    .map_err(|_| fail("prefix length is not a number"))?;
                if n > max_len {
                    return Err(fail("prefix length is too long for the address family"));
                }
                n
            }
        };
        Ok(Self {
            network: mask(addr, prefix_len),
            prefix_len,
        })
    }

    /// `true` iff `ip` falls inside this entry.
    #[must_use]
    pub fn contains(&self, ip: IpAddr) -> bool {
        let ip = canonical_ip(ip);
        match (self.network, ip) {
            (IpAddr::V4(_), IpAddr::V4(_)) | (IpAddr::V6(_), IpAddr::V6(_)) => {
                mask(ip, self.prefix_len) == self.network
            }
            _ => false,
        }
    }
}

impl fmt::Display for AllowlistEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.network, self.prefix_len)
    }
}

/// Map IPv4-mapped IPv6 (`::ffff:a.b.c.d`) to IPv4; other addresses pass
/// through unchanged.
fn canonical_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        IpAddr::V4(_) => ip,
    }
}

fn max_prefix_len(ip: IpAddr) -> u8 {
    match ip {
        IpAddr::V4(_) => 32,
        IpAddr::V6(_) => 128,
    }
}

/// Zero every bit after the first `prefix_len`.
fn mask(ip: IpAddr, prefix_len: u8) -> IpAddr {
    match ip {
        IpAddr::V4(v4) => {
            let bits = u32::from(v4);
            let m = u32::MAX
                .checked_shl(32 - u32::from(prefix_len))
                .unwrap_or(0);
            IpAddr::V4((bits & m).into())
        }
        IpAddr::V6(v6) => {
            let bits = u128::from(v6);
            let m = u128::MAX
                .checked_shl(128 - u32::from(prefix_len))
                .unwrap_or(0);
            IpAddr::V6((bits & m).into())
        }
    }
}

/// ADR-013 §2 source-IP allowlist. Empty accepts every sender.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourceAllowlist {
    entries: Vec<AllowlistEntry>,
}

impl SourceAllowlist {
    /// Parse every entry; fails on the first malformed one so a typo never
    /// silently widens or narrows the list. Blank entries are skipped.
    pub fn parse<S: AsRef<str>>(raw: &[S]) -> Result<Self, AllowlistParseError> {
        let entries = raw
            .iter()
            .map(AsRef::as_ref)
            .filter(|s| !s.trim().is_empty())
            .map(AllowlistEntry::parse)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { entries })
    }

    /// `true` iff `ip` may send to the adapter.
    #[must_use]
    pub fn permits(&self, ip: IpAddr) -> bool {
        self.entries.is_empty() || self.entries.iter().any(|e| e.contains(ip))
    }

    /// Number of entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// `true` iff no entries are configured (the ADR-013 §2 default).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Continuous-refill token bucket holding up to one second of burst.
#[derive(Clone, Copy, Debug)]
struct TokenBucket {
    rate_per_sec: f64,
    tokens: f64,
    last: Instant,
}

impl TokenBucket {
    fn full(rate_per_sec: u32, now: Instant) -> Self {
        let rate = f64::from(rate_per_sec);
        Self {
            rate_per_sec: rate,
            tokens: rate,
            last: now,
        }
    }

    fn refill(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        self.tokens = (self.tokens + elapsed * self.rate_per_sec).min(self.rate_per_sec);
        self.last = now;
    }

    fn has_token(&self) -> bool {
        self.tokens >= 1.0
    }

    fn take(&mut self) {
        self.tokens -= 1.0;
    }

    fn is_idle(&self, now: Instant) -> bool {
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        self.tokens + elapsed * self.rate_per_sec >= self.rate_per_sec
    }
}

#[derive(Clone, Copy, Debug)]
struct RouteState {
    bucket: TokenBucket,
    last_diagnostic: Option<Instant>,
}

/// Outcome of offering one message to [`InboundRateLimiter::admit`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RateDecision {
    /// The message may be dispatched.
    Admit,
    /// Dropped; `emit_diagnostic` is `true` when the per-address throttle
    /// allows an `osc-rate-limited` diagnostic for this drop.
    Drop {
        /// Whether this drop should be reported.
        emit_diagnostic: bool,
    },
}

/// ADR-013 §3 adapter-wide plus per-address rate limiter.
#[derive(Debug)]
pub struct InboundRateLimiter {
    per_route_limit: u32,
    adapter: Option<TokenBucket>,
    routes: HashMap<String, RouteState>,
    adapter_last_diagnostic: Option<Instant>,
}

impl Default for InboundRateLimiter {
    fn default() -> Self {
        Self::new(DEFAULT_RATE_LIMIT_MSGS_PER_SEC)
    }
}

impl InboundRateLimiter {
    /// Limiter with the given per-address limit (clamped to 1 ..= the
    /// adapter hard cap).
    #[must_use]
    pub fn new(per_route_limit: u32) -> Self {
        Self {
            per_route_limit: per_route_limit.clamp(1, ADAPTER_HARD_CAP_MSGS_PER_SEC),
            adapter: None,
            routes: HashMap::new(),
            adapter_last_diagnostic: None,
        }
    }

    /// Effective per-address limit in messages per second.
    #[must_use]
    pub fn per_route_limit(&self) -> u32 {
        self.per_route_limit
    }

    /// Number of addresses currently tracked.
    #[must_use]
    pub fn tracked_routes(&self) -> usize {
        self.routes.len()
    }

    /// Offer one message addressed to `addr` at time `now`.
    pub fn admit(&mut self, addr: &str, now: Instant) -> RateDecision {
        let adapter = self
            .adapter
            .get_or_insert_with(|| TokenBucket::full(ADAPTER_HARD_CAP_MSGS_PER_SEC, now));
        adapter.refill(now);
        let adapter_ok = adapter.has_token();

        if !self.routes.contains_key(addr) && self.routes.len() >= MAX_TRACKED_ROUTES {
            self.routes.retain(|_, s| !s.bucket.is_idle(now));
        }
        let can_track = self.routes.contains_key(addr) || self.routes.len() < MAX_TRACKED_ROUTES;

        if can_track {
            let limit = self.per_route_limit;
            let route = self.routes.entry(addr.to_string()).or_insert(RouteState {
                bucket: TokenBucket::full(limit, now),
                last_diagnostic: None,
            });
            route.bucket.refill(now);
            if adapter_ok && route.bucket.has_token() {
                route.bucket.take();
                if let Some(a) = self.adapter.as_mut() {
                    a.take();
                }
                return RateDecision::Admit;
            }
            let emit = throttle(&mut route.last_diagnostic, now);
            return RateDecision::Drop {
                emit_diagnostic: emit,
            };
        }

        // Table saturated with active addresses: charge the adapter bucket
        // only, and throttle diagnostics on one shared slot.
        if adapter_ok {
            if let Some(a) = self.adapter.as_mut() {
                a.take();
            }
            return RateDecision::Admit;
        }
        let emit = throttle(&mut self.adapter_last_diagnostic, now);
        RateDecision::Drop {
            emit_diagnostic: emit,
        }
    }
}

fn throttle(last: &mut Option<Instant>, now: Instant) -> bool {
    let due =
        last.is_none_or(|t| now.saturating_duration_since(t) >= RATE_LIMIT_DIAGNOSTIC_INTERVAL);
    if due {
        *last = Some(now);
    }
    due
}

/// A rejection worth surfacing to operators (ADR-013 §2, §3, §6).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OscDiagnostic {
    /// `osc-source-rejected`: a sender outside the allowlist.
    SourceRejected {
        /// Sender address.
        source: IpAddr,
        /// First OSC address in the packet, when it parsed.
        route: Option<String>,
    },
    /// `osc-rate-limited`: messages to `route` exceeded a rate limit.
    RateLimited {
        /// The concrete OSC address that was throttled.
        route: String,
    },
}

impl OscDiagnostic {
    /// Stable diagnostic code from ADR-013.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::SourceRejected { .. } => "osc-source-rejected",
            Self::RateLimited { .. } => "osc-rate-limited",
        }
    }
}

impl fmt::Display for OscDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SourceRejected { source, route } => match route {
                Some(r) => write!(f, "{}: {source} -> {r}", self.code()),
                None => write!(f, "{}: {source}", self.code()),
            },
            Self::RateLimited { route } => write!(f, "{}: {route}", self.code()),
        }
    }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
mod tests {
    //! Evidence: EV-NET-HARDENING (T1) — ADR-013 §2 CIDR allowlist matching
    //! and §3 token-bucket rate limits, driven with injected time.

    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn empty_allowlist_accepts_every_sender() {
        let list = SourceAllowlist::default();
        assert!(list.permits(ip("127.0.0.1")));
        assert!(list.permits(ip("203.0.113.9")));
        assert!(list.permits(ip("::1")));
    }

    #[test]
    fn cidr_entry_matches_its_subnet_only() {
        let list = SourceAllowlist::parse(&["192.168.1.0/24"]).unwrap();
        assert!(list.permits(ip("192.168.1.1")));
        assert!(list.permits(ip("192.168.1.255")));
        assert!(!list.permits(ip("192.168.2.1")));
        assert!(!list.permits(ip("127.0.0.1")));
    }

    #[test]
    fn bare_address_is_a_host_entry() {
        let list = SourceAllowlist::parse(&["10.0.0.5"]).unwrap();
        assert!(list.permits(ip("10.0.0.5")));
        assert!(!list.permits(ip("10.0.0.6")));
    }

    #[test]
    fn host_bits_in_a_cidr_entry_are_masked() {
        let e = AllowlistEntry::parse("10.1.2.3/8").unwrap();
        assert_eq!(e.to_string(), "10.0.0.0/8");
        assert!(e.contains(ip("10.200.0.1")));
    }

    #[test]
    fn zero_prefix_matches_the_whole_family() {
        let list = SourceAllowlist::parse(&["0.0.0.0/0"]).unwrap();
        assert!(list.permits(ip("8.8.8.8")));
        assert!(!list.permits(ip("2001:db8::1")));
    }

    #[test]
    fn ipv4_mapped_ipv6_source_matches_ipv4_entry() {
        let list = SourceAllowlist::parse(&["192.168.1.0/24"]).unwrap();
        assert!(list.permits(ip("::ffff:192.168.1.7")));
    }

    #[test]
    fn ipv6_cidr_entry() {
        let list = SourceAllowlist::parse(&["fd00::/8", "::1"]).unwrap();
        assert!(list.permits(ip("fd12:3456::1")));
        assert!(list.permits(ip("::1")));
        assert!(!list.permits(ip("fe80::1")));
        assert!(!list.permits(ip("127.0.0.1")));
    }

    #[test]
    fn malformed_entries_are_rejected() {
        for bad in [
            "192.168.1",
            "10.0.0.0/33",
            "::/129",
            "host.local",
            "10.0.0.0/x",
        ] {
            assert!(SourceAllowlist::parse(&[bad]).is_err(), "{bad} should fail");
        }
        assert!(SourceAllowlist::parse(&["", "  "]).unwrap().is_empty());
    }

    #[test]
    fn per_route_limit_admits_one_second_of_burst_then_drops() {
        let t0 = Instant::now();
        let mut rl = InboundRateLimiter::default();
        let admitted = (0..150)
            .filter(|_| rl.admit("/controls/scene/hue", t0) == RateDecision::Admit)
            .count();
        assert_eq!(admitted, 100);
    }

    #[test]
    fn per_route_bucket_refills_at_the_limit_rate() {
        let t0 = Instant::now();
        let mut rl = InboundRateLimiter::default();
        for _ in 0..100 {
            assert_eq!(rl.admit("/a", t0), RateDecision::Admit);
        }
        assert!(matches!(rl.admit("/a", t0), RateDecision::Drop { .. }));
        // 100 msg/s refills one token every 10 ms.
        let t1 = t0 + Duration::from_millis(10);
        assert_eq!(rl.admit("/a", t1), RateDecision::Admit);
        assert!(matches!(rl.admit("/a", t1), RateDecision::Drop { .. }));
    }

    #[test]
    fn distinct_addresses_have_independent_budgets() {
        let t0 = Instant::now();
        let mut rl = InboundRateLimiter::default();
        for _ in 0..100 {
            assert_eq!(rl.admit("/a", t0), RateDecision::Admit);
            assert_eq!(rl.admit("/b", t0), RateDecision::Admit);
        }
    }

    #[test]
    fn adapter_hard_cap_bounds_traffic_spread_over_many_addresses() {
        let t0 = Instant::now();
        let mut rl = InboundRateLimiter::default();
        let mut admitted = 0;
        for i in 0..20 {
            for _ in 0..100 {
                if rl.admit(&format!("/r/{i}"), t0) == RateDecision::Admit {
                    admitted += 1;
                }
            }
        }
        assert_eq!(admitted, ADAPTER_HARD_CAP_MSGS_PER_SEC as usize);
    }

    #[test]
    fn rate_limited_diagnostic_is_throttled_to_once_per_second_per_route() {
        let t0 = Instant::now();
        let mut rl = InboundRateLimiter::default();
        // Offer 300 messages at `t`: the bucket holds at most 100, so at
        // least 200 are drops; count how many of those may report.
        let emits_at = |rl: &mut InboundRateLimiter, t| {
            (0..300)
                .filter(|_| {
                    matches!(
                        rl.admit("/a", t),
                        RateDecision::Drop {
                            emit_diagnostic: true
                        }
                    )
                })
                .count()
        };
        assert_eq!(emits_at(&mut rl, t0), 1);
        assert_eq!(emits_at(&mut rl, t0 + Duration::from_millis(500)), 0);
        assert_eq!(emits_at(&mut rl, t0 + Duration::from_millis(1000)), 1);
        // Another address keeps its own throttle.
        let others = (0..300)
            .filter(|_| {
                matches!(
                    rl.admit("/b", t0 + Duration::from_millis(1000)),
                    RateDecision::Drop {
                        emit_diagnostic: true
                    }
                )
            })
            .count();
        assert_eq!(others, 1);
    }

    #[test]
    fn route_table_is_bounded_and_evicts_idle_addresses() {
        let t0 = Instant::now();
        let mut rl = InboundRateLimiter::new(ADAPTER_HARD_CAP_MSGS_PER_SEC);
        for i in 0..MAX_TRACKED_ROUTES {
            rl.admit(&format!("/r/{i}"), t0);
        }
        assert_eq!(rl.tracked_routes(), MAX_TRACKED_ROUTES);
        // A second later every bucket has refilled, so a new address
        // evicts the idle ones instead of growing the table.
        let t1 = t0 + Duration::from_secs(1);
        assert_eq!(rl.admit("/fresh", t1), RateDecision::Admit);
        assert!(rl.tracked_routes() <= MAX_TRACKED_ROUTES);
        assert!(rl.tracked_routes() < 10);
    }

    #[test]
    fn per_route_limit_is_clamped_to_the_hard_cap() {
        assert_eq!(InboundRateLimiter::new(5000).per_route_limit(), 1000);
        assert_eq!(InboundRateLimiter::new(0).per_route_limit(), 1);
    }

    #[test]
    fn diagnostic_codes_match_adr_013() {
        let d = OscDiagnostic::RateLimited { route: "/a".into() };
        assert_eq!(d.code(), "osc-rate-limited");
        let d = OscDiagnostic::SourceRejected {
            source: ip("10.0.0.1"),
            route: None,
        };
        assert_eq!(d.code(), "osc-source-rejected");
    }
}
