//! A request handler whose catalog can be replaced while the server is
//! running (hot reload), with optional per-source rate limiting.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use governor::{DefaultKeyedRateLimiter, Quota, RateLimiter};

use crate::net::runtime::Time;
use crate::net::xfer::Protocol;
use crate::proto::op::{Header, OpCode, ResponseCode};
use crate::proto::rr::LowerName;
use crate::server::{Request, RequestHandler, ResponseHandler, ResponseInfo};
use crate::zone_handler::{Catalog, MessageResponseBuilder};

/// Per-source query budget. IPv4 sources are counted per address, IPv6
/// sources per /64 (a single subscriber commonly owns a whole /64).
#[derive(Clone, Copy, Debug)]
pub struct RateLimitConfig {
    pub queries_per_second: u32,
    pub burst: u32,
    /// Response Rate Limiting "slip": every `slip`-th over-budget UDP query is answered with an
    /// empty truncated (TC=1) response instead of being dropped, so a legitimate client that
    /// shares a (spoofed) address with a flood can retry over TCP. The retry
    /// shares the source budget, so it may receive REFUSED until the budget
    /// refills. The small UDP response gives a reflection attacker no
    /// amplification. 0 = always drop, 1 = always truncate.
    pub slip: u32,
}

fn limiter_key(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(v4) => match v4.to_ipv6_mapped().to_ipv4_mapped() {
            Some(v) => IpAddr::V4(v),
            None => IpAddr::V4(v4),
        },
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return IpAddr::V4(v4);
            }
            let mut seg = v6.segments();
            for s in seg.iter_mut().skip(4) {
                *s = 0;
            }
            IpAddr::V6(seg.into())
        }
    }
}

fn zone_is_expired(expired: &HashSet<LowerName>, query_name: &LowerName) -> bool {
    expired.iter().any(|zone| zone.zone_of(query_name))
}

#[derive(Debug, PartialEq, Eq)]
enum LimitResponse {
    Drop,
    Truncate,
    Refuse,
}

fn limited_response(protocol: Protocol, slip: u32, count: u64) -> LimitResponse {
    if protocol.is_stream() {
        LimitResponse::Refuse
    } else if slip > 0 && count % u64::from(slip) == 0 {
        LimitResponse::Truncate
    } else {
        LimitResponse::Drop
    }
}

fn is_expired_query(expired: &HashSet<LowerName>, request: &Request) -> bool {
    request.op_code() == OpCode::Query
        && request
            .queries()
            .iter()
            .any(|query| zone_is_expired(expired, query.name()))
}

struct Shared {
    catalog: RwLock<Arc<Catalog>>,
    limiter: Option<DefaultKeyedRateLimiter<IpAddr>>,
    limited: AtomicU64,
    slipped: AtomicU64,
    slip: u32,
    reloads: AtomicU64,
    zone_fingerprints: RwLock<HashMap<String, String>>,
    expired_zones: RwLock<HashSet<LowerName>>,
}

/// Cheap to clone; all clones share the same catalog and limiter.
#[derive(Clone)]
pub struct SwapHandler {
    shared: Arc<Shared>,
}

impl SwapHandler {
    pub fn new(catalog: Catalog, limit: Option<RateLimitConfig>) -> Self {
        let limiter = limit.and_then(|l| {
            let qps = NonZeroU32::new(l.queries_per_second)?;
            let burst = NonZeroU32::new(l.burst.max(l.queries_per_second))?;
            Some(RateLimiter::keyed(
                Quota::per_second(qps).allow_burst(burst),
            ))
        });
        Self {
            shared: Arc::new(Shared {
                catalog: RwLock::new(Arc::new(catalog)),
                limiter,
                limited: AtomicU64::new(0),
                slipped: AtomicU64::new(0),
                slip: limit.map(|l| l.slip).unwrap_or(0),
                reloads: AtomicU64::new(0),
                zone_fingerprints: RwLock::new(HashMap::new()),
                expired_zones: RwLock::new(HashSet::new()),
            }),
        }
    }

    /// Atomically replace the catalog. Requests already being served finish on
    /// the catalog they started with.
    pub fn swap(&self, catalog: Catalog) {
        *self
            .shared
            .catalog
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Arc::new(catalog);
        self.shared.reloads.fetch_add(1, Ordering::Relaxed);
    }

    /// Number of queries dropped by the rate limiter so far.
    pub fn rate_limited(&self) -> u64 {
        self.shared.limited.load(Ordering::Relaxed)
    }

    /// Number of over-budget queries answered with a truncated response (slip).
    pub fn slipped(&self) -> u64 {
        self.shared.slipped.load(Ordering::Relaxed)
    }

    /// Number of successful hot reloads so far.
    pub fn reloads(&self) -> u64 {
        self.shared.reloads.load(Ordering::Relaxed)
    }

    /// Snapshot of the currently serving catalog.
    pub fn current_catalog(&self) -> Arc<Catalog> {
        self.current()
    }

    /// Last successful fingerprint for a zone file.
    pub fn zone_fingerprint(&self, zone: &str) -> Option<String> {
        self.shared
            .zone_fingerprints
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(zone)
            .cloned()
    }

    /// Record fingerprints for all successfully loaded zones.
    pub fn set_zone_fingerprints(&self, fingerprints: HashMap<String, String>) {
        *self
            .shared
            .zone_fingerprints
            .write()
            .unwrap_or_else(|e| e.into_inner()) = fingerprints;
    }

    /// Mark a secondary zone expired so queries fail closed instead of serving stale data.
    pub fn mark_zone_expired(&self, zone: LowerName) {
        self.shared
            .expired_zones
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(zone);
    }

    /// Clear the expired state after a successful primary refresh.
    pub fn mark_zone_fresh(&self, zone: &LowerName) {
        self.shared
            .expired_zones
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(zone);
    }

    fn current(&self) -> Arc<Catalog> {
        self.shared
            .catalog
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Bound the limiter's memory (called opportunistically).
    fn allow(&self, ip: IpAddr) -> bool {
        match &self.shared.limiter {
            None => true,
            Some(l) => {
                if l.len() > 100_000 {
                    l.retain_recent();
                    l.shrink_to_fit();
                }
                l.check_key(&limiter_key(ip)).is_ok()
            }
        }
    }
}

#[async_trait::async_trait]
impl RequestHandler for SwapHandler {
    async fn handle_request<R: ResponseHandler, T: Time>(
        &self,
        request: &Request,
        response_handle: R,
    ) -> ResponseInfo {
        if !self.allow(request.src().ip()) {
            // Over budget. Replying with a full answer (or even REFUSED) would let spoofed-source
            // floods reflect traffic at the victim, so the query is dropped, except for the
            // occasional tiny TC=1 "slip" that lets a real client retry over TCP.
            let n = self.shared.limited.fetch_add(1, Ordering::Relaxed) + 1;
            let mut header = Header::response_from_request(request.header());
            match limited_response(request.protocol(), self.shared.slip, n) {
                LimitResponse::Drop => {
                    header.set_response_code(ResponseCode::Refused);
                    return ResponseInfo::from(header);
                }
                LimitResponse::Truncate => {
                    self.shared.slipped.fetch_add(1, Ordering::Relaxed);
                    header.set_truncated(true);
                }
                LimitResponse::Refuse => {
                    header.set_response_code(ResponseCode::Refused);
                }
            }
            let response =
                MessageResponseBuilder::new(request.raw_queries(), None).build_no_records(header);
            let mut response_handle = response_handle;
            return match response_handle.send_response(response).await {
                Ok(info) => info,
                Err(_) => ResponseInfo::from(header),
            };
        }
        let expired_query = {
            let expired_zones = self
                .shared
                .expired_zones
                .read()
                .unwrap_or_else(|e| e.into_inner());
            is_expired_query(&expired_zones, request)
        };
        if expired_query {
            let mut header = Header::response_from_request(request.header());
            header.set_response_code(ResponseCode::ServFail);
            let response =
                MessageResponseBuilder::new(request.raw_queries(), None).build_no_records(header);
            let mut response_handle = response_handle;
            return match response_handle.send_response(response).await {
                Ok(info) => info,
                Err(_) => ResponseInfo::from(header),
            };
        }
        self.current()
            .handle_request::<R, T>(request, response_handle)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::rr::LowerName;
    use crate::proto::rr::Name;

    #[test]
    fn ipv6_sources_share_a_budget_per_slash_64() {
        let a = limiter_key("2001:db8:1:2:aaaa::1".parse().unwrap());
        let b = limiter_key("2001:db8:1:2:bbbb::9".parse().unwrap());
        let c = limiter_key("2001:db8:1:3::1".parse().unwrap());
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(
            limiter_key("::ffff:192.0.2.1".parse().unwrap()),
            "192.0.2.1".parse::<IpAddr>().unwrap()
        );
    }

    #[test]
    fn limiter_enforces_burst_then_blocks_per_source() {
        let h = SwapHandler::new(
            Catalog::new(),
            Some(RateLimitConfig {
                queries_per_second: 1,
                burst: 5,
                slip: 0,
            }),
        );
        let a: IpAddr = "192.0.2.1".parse().unwrap();
        let b: IpAddr = "192.0.2.2".parse().unwrap();
        let allowed = (0..20).filter(|_| h.allow(a)).count();
        assert!(
            (5..=6).contains(&allowed),
            "burst of 5 (+ at most one refill): {allowed}"
        );
        assert!(h.allow(b), "other sources are unaffected");
        let off = SwapHandler::new(Catalog::new(), None);
        assert!((0..1000).all(|_| off.allow(a)), "no limiter configured");
    }

    #[test]
    fn transport_limit_responses_do_not_amplify_udp_and_refuse_streams() {
        assert_eq!(limited_response(Protocol::Udp, 0, 1), LimitResponse::Drop);
        assert_eq!(limited_response(Protocol::Udp, 3, 2), LimitResponse::Drop);
        assert_eq!(
            limited_response(Protocol::Udp, 3, 3),
            LimitResponse::Truncate
        );
        assert_eq!(limited_response(Protocol::Tcp, 3, 3), LimitResponse::Refuse);
        #[cfg(feature = "__tls")]
        assert_eq!(limited_response(Protocol::Tls, 3, 3), LimitResponse::Refuse);
    }

    #[test]
    fn swap_replaces_the_catalog() {
        let h = SwapHandler::new(Catalog::new(), None);
        let before = Arc::as_ptr(&h.current());
        h.swap(Catalog::new());
        assert_ne!(before, Arc::as_ptr(&h.current()));
        assert_eq!(h.reloads(), 1);
    }

    #[test]
    fn expired_zone_rejects_its_apex_and_children_but_not_siblings() {
        let zone = LowerName::from(Name::from_ascii("example.test.").unwrap());
        let expired = HashSet::from([zone]);
        assert!(zone_is_expired(
            &expired,
            &Name::from_ascii("example.test.").unwrap().into()
        ));
        assert!(zone_is_expired(
            &expired,
            &Name::from_ascii("www.example.test.").unwrap().into()
        ));
        assert!(!zone_is_expired(
            &expired,
            &Name::from_ascii("notexample.test.").unwrap().into()
        ));
    }
}
