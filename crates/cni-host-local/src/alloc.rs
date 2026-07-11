use ipnetwork::Ipv4Network;
use std::collections::HashSet;
use std::net::Ipv4Addr;

use ipnetwork::Ipv6Network;
use std::net::Ipv6Addr;

/// Pure IP allocator over a single subnet. Excludes the network address,
/// the broadcast address, and the gateway. No I/O.
pub struct Allocator {
    net: Ipv4Network,
    gateway: Ipv4Addr,
}

impl Allocator {
    pub fn new(net: Ipv4Network, gateway: Option<Ipv4Addr>) -> Self {
        let gateway = gateway.unwrap_or_else(|| first_usable(net));
        Self { net, gateway }
    }

    pub fn gateway(&self) -> Ipv4Addr {
        self.gateway
    }

    pub fn prefix(&self) -> u8 {
        self.net.prefix()
    }

    fn usable_hosts(&self) -> Vec<Ipv4Addr> {
        let network = self.net.network();
        let broadcast = self.net.broadcast();
        self.net
            .iter()
            .filter(|ip| *ip != network && *ip != broadcast && *ip != self.gateway)
            .collect()
    }

    pub fn next_ip(&self, leased: &HashSet<Ipv4Addr>, last: Option<Ipv4Addr>) -> Option<Ipv4Addr> {
        let hosts = self.usable_hosts();
        if hosts.is_empty() {
            return None;
        }
        let start = match last {
            Some(l) => hosts
                .iter()
                .position(|h| *h == l)
                .map(|i| i + 1)
                .unwrap_or(0),
            None => 0,
        };
        for k in 0..hosts.len() {
            let ip = hosts[(start + k) % hosts.len()];
            if !leased.contains(&ip) {
                return Some(ip);
            }
        }
        None
    }
}

fn first_usable(net: Ipv4Network) -> Ipv4Addr {
    // wrapping guards the (unreachable for real pod CIDRs) 255.255.255.255 case.
    Ipv4Addr::from(u32::from(net.network()).wrapping_add(1))
}

/// Pure IPv6 allocator over a single subnet. Unlike the v4 `Allocator` it never
/// materializes the host set (a /64 has 2^64 hosts): it scans sequentially over
/// u128 offsets, skipping the network address, the gateway, and leased IPs.
/// IPv6 has no broadcast address. Termination: it scans at most `leased.len()+2`
/// distinct in-range candidates (enough to guarantee a free one whenever the
/// range is not exhausted), or the whole range when it is smaller than that.
pub struct Allocator6 {
    net: Ipv6Network,
    gateway: Ipv6Addr,
}

impl Allocator6 {
    pub fn new(net: Ipv6Network, gateway: Option<Ipv6Addr>) -> Self {
        let gateway = gateway.unwrap_or_else(|| first_usable6(net));
        Self { net, gateway }
    }

    pub fn gateway(&self) -> Ipv6Addr {
        self.gateway
    }

    pub fn prefix(&self) -> u8 {
        self.net.prefix()
    }

    pub fn next_ip(&self, leased: &HashSet<Ipv6Addr>, last: Option<Ipv6Addr>) -> Option<Ipv6Addr> {
        let base = u128::from(self.net.network());
        let host_bits = 128u32 - self.net.prefix() as u32;
        // Total addresses in the subnet; usable offsets are 1..size (offset 0 is
        // the network address, which we never hand out). saturating for /0.
        let size = 1u128.checked_shl(host_bits).unwrap_or(0); // 0 means 2^128 (whole space)
        let usable = size.wrapping_sub(1); // offsets 1..=size-1; for size==0 -> u128::MAX
        if usable == 0 {
            return None;
        }
        // Starting offset (1-based within the subnet).
        let start = match last {
            Some(l) => {
                let lo = u128::from(l).wrapping_sub(base);
                if lo == 0 || lo >= usable {
                    1
                } else {
                    lo + 1
                }
            }
            None => 1,
        };
        // Scan a bounded window of distinct candidates. leased.len()+2 guarantees
        // a hit while the range isn't exhausted; cap at `usable` for tiny ranges.
        let window = std::cmp::min(usable, leased.len() as u128 + 2);
        let mut off = start;
        for _ in 0..window {
            let cand = Ipv6Addr::from(base + off);
            if cand != self.gateway && !leased.contains(&cand) {
                return Some(cand);
            }
            off = if off >= usable { 1 } else { off + 1 };
        }
        None
    }
}

fn first_usable6(net: Ipv6Network) -> Ipv6Addr {
    Ipv6Addr::from(u128::from(net.network()).wrapping_add(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn net(s: &str) -> Ipv4Network {
        s.parse().unwrap()
    }
    fn ip(s: &str) -> Ipv4Addr {
        s.parse().unwrap()
    }

    #[test]
    fn default_gateway_is_first_usable() {
        let a = Allocator::new(net("10.244.1.0/24"), None);
        assert_eq!(a.gateway(), ip("10.244.1.1"));
    }

    #[test]
    fn first_allocation_skips_network_and_gateway() {
        let a = Allocator::new(net("10.244.1.0/24"), None);
        assert_eq!(a.next_ip(&HashSet::new(), None), Some(ip("10.244.1.2")));
    }

    #[test]
    fn sequential_after_last_reserved() {
        let a = Allocator::new(net("10.244.1.0/24"), None);
        let leased: HashSet<_> = [ip("10.244.1.2")].into_iter().collect();
        assert_eq!(
            a.next_ip(&leased, Some(ip("10.244.1.2"))),
            Some(ip("10.244.1.3"))
        );
    }

    #[test]
    fn wraps_around_to_find_free() {
        let a = Allocator::new(net("10.244.1.0/24"), None);
        let mut leased: HashSet<Ipv4Addr> = HashSet::new();
        for o in 3..=254 {
            leased.insert(ip(&format!("10.244.1.{o}")));
        }
        assert_eq!(
            a.next_ip(&leased, Some(ip("10.244.1.254"))),
            Some(ip("10.244.1.2"))
        );
    }

    #[test]
    fn exhausted_range_returns_none() {
        let a = Allocator::new(net("10.244.1.0/24"), None);
        let mut leased: HashSet<Ipv4Addr> = HashSet::new();
        for o in 2..=254 {
            leased.insert(ip(&format!("10.244.1.{o}")));
        }
        assert_eq!(a.next_ip(&leased, None), None);
    }

    #[test]
    fn explicit_gateway_is_excluded() {
        let a = Allocator::new(net("10.244.1.0/24"), Some(ip("10.244.1.5")));
        let chosen = a.next_ip(&HashSet::new(), None).unwrap();
        assert_ne!(chosen, ip("10.244.1.5"));
        // With an explicit gateway of .5, only network/broadcast/.5 are excluded,
        // so the first usable host is .1 (not .2 — that skip only happens with the
        // default gateway, which is itself .1).
        assert_eq!(chosen, ip("10.244.1.1"));
    }

    // flannel-rs policy (divergence from containernetworking host-local, which
    // allocates both /31 addresses per RFC 3021): flannel pod CIDRs are always a
    // /24, so this allocator excludes network+broadcast and treats degenerate
    // /31 and /32 prefixes as having no usable host (returns None, never the
    // network/broadcast address).
    #[test]
    fn slash31_has_no_usable_host() {
        let a = Allocator::new(net("10.0.0.0/31"), None);
        assert_eq!(a.next_ip(&HashSet::new(), None), None);
    }

    #[test]
    fn slash32_has_no_usable_host() {
        let a = Allocator::new(net("10.0.0.0/32"), None);
        assert_eq!(a.next_ip(&HashSet::new(), None), None);
    }

    // Last usable host in a /24 (.254) is allocatable — guards against the
    // broadcast address (.255) being mistakenly treated as a usable host.
    #[test]
    fn last_usable_host_is_allocatable() {
        let a = Allocator::new(net("10.244.1.0/24"), None);
        let mut leased: HashSet<Ipv4Addr> = HashSet::new();
        for o in 2..=253 {
            leased.insert(ip(&format!("10.244.1.{o}")));
        }
        assert_eq!(a.next_ip(&leased, None), Some(ip("10.244.1.254")));
    }

    fn net6(s: &str) -> Ipv6Network {
        s.parse().unwrap()
    }
    fn ip6(s: &str) -> Ipv6Addr {
        s.parse().unwrap()
    }

    #[test]
    fn v6_default_gateway_is_first_usable() {
        let a = Allocator6::new(net6("fd00:10:244:1::/64"), None);
        assert_eq!(a.gateway(), ip6("fd00:10:244:1::1"));
    }

    #[test]
    fn v6_first_allocation_skips_network_and_gateway() {
        let a = Allocator6::new(net6("fd00:10:244:1::/64"), None);
        assert_eq!(
            a.next_ip(&HashSet::new(), None),
            Some(ip6("fd00:10:244:1::2"))
        );
    }

    #[test]
    fn v6_sequential_after_last_reserved() {
        let a = Allocator6::new(net6("fd00:10:244:1::/64"), None);
        let leased: HashSet<Ipv6Addr> = [ip6("fd00:10:244:1::2")].into_iter().collect();
        assert_eq!(
            a.next_ip(&leased, Some(ip6("fd00:10:244:1::2"))),
            Some(ip6("fd00:10:244:1::3"))
        );
    }

    #[test]
    fn v6_skips_leased() {
        let a = Allocator6::new(net6("fd00:10:244:1::/64"), None);
        let leased: HashSet<Ipv6Addr> = [ip6("fd00:10:244:1::2"), ip6("fd00:10:244:1::3")]
            .into_iter()
            .collect();
        assert_eq!(a.next_ip(&leased, None), Some(ip6("fd00:10:244:1::4")));
    }

    #[test]
    fn v6_explicit_gateway_excluded() {
        let a = Allocator6::new(net6("fd00:10:244:1::/64"), Some(ip6("fd00:10:244:1::5")));
        let chosen = a.next_ip(&HashSet::new(), None).unwrap();
        assert_ne!(chosen, ip6("fd00:10:244:1::5"));
    }

    #[test]
    fn v6_large_prefix_allocates_without_materializing() {
        // A /64 has 2^64 hosts; this must return immediately, not hang.
        let a = Allocator6::new(net6("fd00:10:244:1::/64"), None);
        assert!(a.next_ip(&HashSet::new(), None).is_some());
    }
}
