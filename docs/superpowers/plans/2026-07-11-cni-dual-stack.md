# CNI Chain Dual-Stack Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make the per-pod CNI chain (`flannel → bridge → host-local`) allocate and wire an IPv6 pod address alongside the IPv4 one, driven by a second range-group derived from `FLANNEL_IPV6_*` in `subnet.env`.

**Architecture:** Each IP family is its own range-group (CNI convention). `cni-flannel` emits a second range-group + v6 route; `host-local` gains a non-materializing sequential `Allocator6` and an `IpAddr`/per-range-index store, and returns one `IpResult` per family; `cni-bridge` assigns both addresses, programs per-family routes, and enables v6 forwarding. The shared `cni` crate types already support this (`ips: Vec`, `ranges: Vec<Vec>`), so no schema changes.

**Tech Stack:** Rust (edition 2021), `serde_json`, `ipnetwork` (`Ipv4Network`/`Ipv6Network`/`IpNetwork`), `rtnetlink`, inline `#[cfg(test)] mod tests`.

## Global Constraints

- **Backward compatibility (non-negotiable):** a v4-only `subnet.env` (no `FLANNEL_IPV6_*`) must yield today's exact behavior in every crate — `cni-flannel` a single range + route; `host-local` a single `version:"4"` IP + `last_reserved_ip.0`; `cni-bridge` one v4 address + only `net.ipv4.ip_forward`. Dedicated tests pin this. The green IPv4 smoke/conformance CI must not regress.
- **Each family is its own range-group.** Dual-stack IPAM has `ranges: [[{v4}],[{v6}]]` (index 0 = v4, index 1 = v6) and both routes.
- **The v4 `Allocator` is unchanged.** IPv6 uses a separate `Allocator6` that allocates sequentially over `u128` and NEVER materializes the host set (a `/64` has 2⁶⁴ hosts). No broadcast concept; no `/16` cap for v6.
- **`cni-flannel` keeps `network`/`subnet` required** (v6-only `subnet.env` is not produced yet — slice 2 defers v6-only runtime). Only `ipv6_network`/`ipv6_subnet` are optional/additive.
- **Out of scope:** `cni-portmap` v6, the `flannel-v6.1` device (slice 4), any `cni` shared-crate schema change.
- Inline `#[cfg(test)] mod tests` stays LAST in each file (`items-after-test-module`).
- Local gate must pass: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo build --workspace --locked`, `cargo test --workspace --locked`.
- Every task leaves the tree compiling and green. Conventional Commits. Work from `/home/jones/PhpstormProjects/flannel-rs`, branch `004-cni-dual-stack`.

---

### Task 1: `cni-flannel` — v6 subnet.env parse + dual delegate

**Files:**
- Modify: `crates/cni-flannel/src/subnetenv.rs` (struct + parse + tests)
- Modify: `crates/cni-flannel/src/delegate.rs` (`build_delegate` + tests)
- Modify: `crates/cni-flannel/src/main.rs` (the placeholder `SubnetEnv` construction, to keep compiling)

**Interfaces:**
- Produces: `SubnetEnv { network: String, subnet: String, ipv6_network: Option<String>, ipv6_subnet: Option<String>, mtu: u32, ipmasq: bool }`; `build_delegate(&FlannelConf, &SubnetEnv) -> Value` emits `ipam.ranges`/`ipam.routes` per family.

- [ ] **Step 1: Failing tests for v6 parse + dual delegate**

In `crates/cni-flannel/src/subnetenv.rs` `mod tests`, add:

```rust
    #[test]
    fn parses_dual_stack_subnet_env() {
        let raw = "FLANNEL_NETWORK=10.244.0.0/16\nFLANNEL_SUBNET=10.244.1.0/24\nFLANNEL_IPV6_NETWORK=fd00:10:244::/56\nFLANNEL_IPV6_SUBNET=fd00:10:244:1::/64\nFLANNEL_MTU=1450\nFLANNEL_IPMASQ=true\n";
        let e = SubnetEnv::parse(raw).unwrap();
        assert_eq!(e.ipv6_network.as_deref(), Some("fd00:10:244::/56"));
        assert_eq!(e.ipv6_subnet.as_deref(), Some("fd00:10:244:1::/64"));
    }

    #[test]
    fn v4_only_subnet_env_has_no_v6_fields() {
        let raw = "FLANNEL_NETWORK=10.244.0.0/16\nFLANNEL_SUBNET=10.244.1.0/24\nFLANNEL_MTU=1450\nFLANNEL_IPMASQ=true\n";
        let e = SubnetEnv::parse(raw).unwrap();
        assert_eq!(e.ipv6_network, None);
        assert_eq!(e.ipv6_subnet, None);
    }
```

Update the existing `parses_well_formed_subnet_env` `SubnetEnv { ... }` literal to include `ipv6_network: None, ipv6_subnet: None`.

In `crates/cni-flannel/src/delegate.rs` `mod tests`, update `env()` to add `ipv6_network: None, ipv6_subnet: None`, and add:

```rust
    fn dual_env() -> SubnetEnv {
        SubnetEnv {
            network: "10.244.0.0/16".into(),
            subnet: "10.244.1.0/24".into(),
            ipv6_network: Some("fd00:10:244::/56".into()),
            ipv6_subnet: Some("fd00:10:244:1::/64".into()),
            mtu: 1450,
            ipmasq: true,
        }
    }

    #[test]
    fn dual_stack_delegate_has_two_ranges_and_routes() {
        let conf = FlannelConf::parse(r#"{"name":"cbr0","cniVersion":"0.3.1","delegate":{}}"#).unwrap();
        let d = build_delegate(&conf, &dual_env());
        assert_eq!(d["ipam"]["ranges"][0][0]["subnet"], "10.244.1.0/24");
        assert_eq!(d["ipam"]["ranges"][1][0]["subnet"], "fd00:10:244:1::/64");
        assert_eq!(d["ipam"]["routes"][0]["dst"], "10.244.0.0/16");
        assert_eq!(d["ipam"]["routes"][1]["dst"], "fd00:10:244::/56");
    }

    #[test]
    fn v4_only_delegate_has_single_range_and_route() {
        let conf = FlannelConf::parse(r#"{"name":"cbr0","cniVersion":"0.3.1","delegate":{}}"#).unwrap();
        let d = build_delegate(&conf, &env());
        assert_eq!(d["ipam"]["ranges"].as_array().unwrap().len(), 1);
        assert_eq!(d["ipam"]["routes"].as_array().unwrap().len(), 1);
    }
```

- [ ] **Step 2: Run to verify failure**

Run: `cargo test -p cni-flannel 2>&1 | tail -20`
Expected: compile errors — `SubnetEnv` has no `ipv6_network` field.

- [ ] **Step 3: Add the v6 fields + parse**

In `crates/cni-flannel/src/subnetenv.rs`, replace the struct (lines 2-8) and the parse body:

```rust
#[derive(Debug, PartialEq)]
pub struct SubnetEnv {
    pub network: String,
    pub subnet: String,
    pub ipv6_network: Option<String>,
    pub ipv6_subnet: Option<String>,
    pub mtu: u32,
    pub ipmasq: bool,
}

impl SubnetEnv {
    pub fn parse(s: &str) -> Result<Self, String> {
        let (mut network, mut subnet, mut ipv6_network, mut ipv6_subnet, mut mtu, mut ipmasq) =
            (None, None, None, None, None, None);
        for line in s.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let (k, v) = line
                .split_once('=')
                .ok_or_else(|| format!("malformed line: {line}"))?;
            match k.trim() {
                "FLANNEL_NETWORK" => network = Some(v.trim().to_string()),
                "FLANNEL_SUBNET" => subnet = Some(v.trim().to_string()),
                "FLANNEL_IPV6_NETWORK" => ipv6_network = Some(v.trim().to_string()),
                "FLANNEL_IPV6_SUBNET" => ipv6_subnet = Some(v.trim().to_string()),
                "FLANNEL_MTU" => mtu = Some(v.trim().parse::<u32>().map_err(|e| e.to_string())?),
                "FLANNEL_IPMASQ" => ipmasq = Some(v.trim() == "true"),
                _ => {}
            }
        }
        Ok(Self {
            network: network.ok_or("missing FLANNEL_NETWORK")?,
            subnet: subnet.ok_or("missing FLANNEL_SUBNET")?,
            ipv6_network,
            ipv6_subnet,
            mtu: mtu.ok_or("missing FLANNEL_MTU")?,
            ipmasq: ipmasq.unwrap_or(false),
        })
    }
    // load() unchanged
```

(Keep the existing `load` method.)

- [ ] **Step 4: Emit per-family ranges/routes in `build_delegate`**

In `crates/cni-flannel/src/delegate.rs`, replace the `d.insert("ipam"...)` block (lines 55-62) with:

```rust
    let mut ranges = vec![json!([{ "subnet": env.subnet }])];
    let mut routes = vec![json!({ "dst": env.network })];
    if let (Some(n6), Some(s6)) = (&env.ipv6_network, &env.ipv6_subnet) {
        ranges.push(json!([{ "subnet": s6 }]));
        routes.push(json!({ "dst": n6 }));
    }
    d.insert(
        "ipam".into(),
        json!({
            "type": "host-local",
            "ranges": ranges,
            "routes": routes,
        }),
    );
```

- [ ] **Step 5: Keep `main.rs` compiling**

In `crates/cni-flannel/src/main.rs`, find the placeholder `SubnetEnv { network: "".., subnet: "".., mtu: 0, ipmasq: .. }` construction (in `resolve_delegate`, the DEL-tolerates-missing-env branch) and add `ipv6_network: None, ipv6_subnet: None,` to it.

- [ ] **Step 6: Run tests + clippy**

Run: `cargo test -p cni-flannel 2>&1 | tail -15 && cargo clippy -p cni-flannel --all-targets -- -D warnings 2>&1 | tail -5`
Expected: PASS + clean.

- [ ] **Step 7: Commit**

```bash
git add crates/cni-flannel/src/subnetenv.rs crates/cni-flannel/src/delegate.rs crates/cni-flannel/src/main.rs
git commit -m "feat(cni-flannel): parse FLANNEL_IPV6_* and emit a second range-group + v6 route"
```

---

### Task 2: `cni-host-local` store — `IpAddr` + per-range-index

Generalize the lease store from `Ipv4Addr` to `IpAddr` and parameterize the last-reserved pointer by range index. Keep `command.rs` compiling and v4-behavior-identical with a thin shim (the full dual rewrite is Task 3).

**Files:**
- Modify: `crates/cni-host-local/src/store.rs` (all methods + tests)
- Modify: `crates/cni-host-local/src/command.rs` (`cmd_add` shim to the new store API)

**Interfaces:**
- Produces:
  - `Store::leased(&self) -> io::Result<HashSet<IpAddr>>`
  - `Store::last_reserved(&self, range_idx: usize) -> Option<IpAddr>`
  - `Store::reserve(&self, ip: IpAddr, range_idx: usize, container_id: &str, ifname: &str) -> io::Result<()>`
  - `release`/`has` unchanged signatures (parse filenames as `IpAddr`).

- [ ] **Step 1: Update store tests for the new API**

In `crates/cni-host-local/src/store.rs` `mod tests`, replace the `ip` helper and the two tests:

```rust
    fn ip(s: &str) -> std::net::IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn reserve_then_leased_and_last() {
        let tmp = tempfile::tempdir().unwrap();
        let s = Store::new(tmp.path().to_str().unwrap(), "cbr0").unwrap();
        s.reserve(ip("10.244.1.2"), 0, "cid1", "eth0").unwrap();
        assert!(s.leased().unwrap().contains(&ip("10.244.1.2")));
        assert_eq!(s.last_reserved(0), Some(ip("10.244.1.2")));
        assert!(s.has("cid1", "eth0").unwrap());
    }

    #[test]
    fn release_is_idempotent_and_targeted() {
        let tmp = tempfile::tempdir().unwrap();
        let s = Store::new(tmp.path().to_str().unwrap(), "cbr0").unwrap();
        s.reserve(ip("10.244.1.2"), 0, "cid1", "eth0").unwrap();
        s.reserve(ip("10.244.1.3"), 0, "cid2", "eth0").unwrap();
        s.release("cid1", "eth0").unwrap();
        assert!(!s.leased().unwrap().contains(&ip("10.244.1.2")));
        assert!(s.leased().unwrap().contains(&ip("10.244.1.3")));
        s.release("cid1", "eth0").unwrap();
        assert!(!s.has("cid1", "eth0").unwrap());
    }

    #[test]
    fn v6_lease_round_trips_and_uses_range_index() {
        let tmp = tempfile::tempdir().unwrap();
        let s = Store::new(tmp.path().to_str().unwrap(), "cbr0").unwrap();
        s.reserve(ip("fd00:10:244:1::2"), 1, "cid1", "eth0").unwrap();
        assert!(s.leased().unwrap().contains(&ip("fd00:10:244:1::2")));
        assert_eq!(s.last_reserved(1), Some(ip("fd00:10:244:1::2")));
        assert_eq!(s.last_reserved(0), None);
    }
```

- [ ] **Step 2: Run to verify failure**

Run: `cargo test -p cni-host-local store:: 2>&1 | tail -20`
Expected: compile errors (`reserve` arity, `last_reserved` arity, `leased` type).

- [ ] **Step 3: Generalize the store**

In `crates/cni-host-local/src/store.rs`, change the import on line 5 from `use std::net::Ipv4Addr;` to `use std::net::IpAddr;` and replace the four IP methods:

```rust
    pub fn leased(&self) -> io::Result<HashSet<IpAddr>> {
        let mut set = HashSet::new();
        for entry in fs::read_dir(&self.dir)? {
            let name = entry?.file_name().to_string_lossy().to_string();
            if let Ok(ip) = name.parse::<IpAddr>() {
                set.insert(ip);
            }
        }
        Ok(set)
    }

    pub fn last_reserved(&self, range_idx: usize) -> Option<IpAddr> {
        fs::read_to_string(self.dir.join(format!("last_reserved_ip.{range_idx}")))
            .ok()
            .and_then(|s| s.trim().parse().ok())
    }

    pub fn reserve(
        &self,
        ip: IpAddr,
        range_idx: usize,
        container_id: &str,
        ifname: &str,
    ) -> io::Result<()> {
        fs::write(
            self.dir.join(ip.to_string()),
            format!("{container_id}\n{ifname}"),
        )?;
        fs::write(
            self.dir.join(format!("last_reserved_ip.{range_idx}")),
            ip.to_string(),
        )?;
        Ok(())
    }
```

In `release` and `has`, change both `name.parse::<Ipv4Addr>()` occurrences to `name.parse::<IpAddr>()`.

- [ ] **Step 4: Shim `command.rs` to the new API (v4 behavior unchanged)**

In `crates/cni-host-local/src/command.rs`, add `use std::collections::HashSet;` and `use std::net::IpAddr;` to the imports, then replace the leased/last/reserve section of `cmd_add` (the block that computes `ip` and calls `store.reserve`) with:

```rust
    let leased_all = store
        .leased()
        .map_err(|e| CniError::new(5, "read leases").with_details(e.to_string()))?;
    let leased_v4: HashSet<Ipv4Addr> = leased_all
        .iter()
        .filter_map(|a| match a {
            IpAddr::V4(v) => Some(*v),
            IpAddr::V6(_) => None,
        })
        .collect();
    let last_v4 = match store.last_reserved(0) {
        Some(IpAddr::V4(v)) => Some(v),
        _ => None,
    };
    let ip = alloc
        .next_ip(&leased_v4, last_v4)
        .ok_or_else(|| CniError::new(7, "no IP addresses available in range"))?;
    store
        .reserve(IpAddr::V4(ip), 0, &args.container_id, &args.ifname)
        .map_err(|e| CniError::new(5, "write lease").with_details(e.to_string()))?;
```

- [ ] **Step 5: Run the crate tests + clippy**

Run: `cargo test -p cni-host-local 2>&1 | tail -15 && cargo clippy -p cni-host-local --all-targets -- -D warnings 2>&1 | tail -5`
Expected: PASS (existing v4 tests unchanged in behavior + new v6 store test); clean.

- [ ] **Step 6: Commit**

```bash
git add crates/cni-host-local/src/store.rs crates/cni-host-local/src/command.rs
git commit -m "feat(cni-host-local): IpAddr lease store with per-range-index last_reserved"
```

---

### Task 3: `cni-host-local` — `Allocator6` + dual-family `command`

Add the sequential IPv6 allocator and make `cmd_add` iterate all range-groups, allocating one IP per family.

**Files:**
- Modify: `crates/cni-host-local/src/alloc.rs` (add `Allocator6` + tests)
- Modify: `crates/cni-host-local/src/command.rs` (`cmd_add` dual-family)

**Interfaces:**
- Consumes: `Store` (Task 2), `Allocator` (existing).
- Produces: `Allocator6 { }` with `new(Ipv6Network, Option<Ipv6Addr>)`, `gateway() -> Ipv6Addr`, `prefix() -> u8`, `next_ip(&HashSet<Ipv6Addr>, Option<Ipv6Addr>) -> Option<Ipv6Addr>`.

- [ ] **Step 1: Failing tests for `Allocator6`**

In `crates/cni-host-local/src/alloc.rs` `mod tests`, add:

```rust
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
        assert_eq!(
            a.next_ip(&leased, None),
            Some(ip6("fd00:10:244:1::4"))
        );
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
```

- [ ] **Step 2: Run to verify failure**

Run: `cargo test -p cni-host-local alloc:: 2>&1 | tail -20`
Expected: compile error — `Allocator6` not found.

- [ ] **Step 3: Implement `Allocator6`**

In `crates/cni-host-local/src/alloc.rs`, add these imports at the top (below the existing ones):

```rust
use ipnetwork::Ipv6Network;
use std::net::Ipv6Addr;
```

Add this type (place it after the `first_usable` fn, before `#[cfg(test)]`):

```rust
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

    pub fn next_ip(
        &self,
        leased: &HashSet<Ipv6Addr>,
        last: Option<Ipv6Addr>,
    ) -> Option<Ipv6Addr> {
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
```

- [ ] **Step 4: Run the new tests**

Run: `cargo test -p cni-host-local alloc:: 2>&1 | tail -15`
Expected: PASS (all v4 + new v6 tests).

- [ ] **Step 5: Rewrite `cmd_add` for dual-family allocation**

In `crates/cni-host-local/src/command.rs`, replace the imports for the allocator/types and the whole `allocator_for` fn + `cmd_add` body. First, adjust imports at the top:

```rust
use crate::alloc::{Allocator, Allocator6};
use crate::store::Store;
use cni::config::NetConf;
use cni::env::CniArgs;
use cni::error::CniError;
use cni::result::{CniResult, IpResult};
use ipnetwork::IpNetwork;
use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
```

Delete the `allocator_for` function entirely. Replace `cmd_add` with:

```rust
pub fn cmd_add(args: &CniArgs, stdin: &str) -> Result<String, CniError> {
    let nc = load(stdin)?;
    let store = store_for(&nc)?;
    let _lock = store
        .lock()
        .map_err(|e| CniError::new(11, "failed to lock data dir").with_details(e.to_string()))?;

    let leased = store
        .leased()
        .map_err(|e| CniError::new(5, "read leases").with_details(e.to_string()))?;
    let leased_v4: HashSet<Ipv4Addr> = leased
        .iter()
        .filter_map(|a| match a {
            IpAddr::V4(v) => Some(*v),
            IpAddr::V6(_) => None,
        })
        .collect();
    let leased_v6: HashSet<Ipv6Addr> = leased
        .iter()
        .filter_map(|a| match a {
            IpAddr::V6(v) => Some(*v),
            IpAddr::V4(_) => None,
        })
        .collect();

    // Allocate one IP per range-group first (pure/read-only), then reserve all —
    // so a failure in a later family leaves no partial lease on disk.
    let mut chosen: Vec<(IpAddr, usize)> = Vec::new();
    let mut ips: Vec<IpResult> = Vec::new();
    for (i, group) in nc.ipam.ranges.iter().enumerate() {
        let range = group
            .first()
            .ok_or_else(|| CniError::new(7, "ipam.ranges group is empty"))?;
        let net: IpNetwork = range
            .subnet
            .parse()
            .map_err(|_| CniError::new(7, format!("invalid subnet {}", range.subnet)))?;
        match net {
            IpNetwork::V4(n4) => {
                if n4.prefix() < 16 {
                    return Err(CniError::new(
                        7,
                        format!("subnet {} too large (min prefix /16)", range.subnet),
                    ));
                }
                let gw: Option<Ipv4Addr> = match &range.gateway {
                    Some(g) => Some(
                        g.parse()
                            .map_err(|_| CniError::new(7, format!("invalid gateway {g}")))?,
                    ),
                    None => None,
                };
                let alloc = Allocator::new(n4, gw);
                let last = match store.last_reserved(i) {
                    Some(IpAddr::V4(v)) => Some(v),
                    _ => None,
                };
                let ip = alloc
                    .next_ip(&leased_v4, last)
                    .ok_or_else(|| CniError::new(7, "no IPv4 addresses available in range"))?;
                chosen.push((IpAddr::V4(ip), i));
                ips.push(IpResult {
                    version: "4".into(),
                    address: format!("{}/{}", ip, alloc.prefix()),
                    gateway: Some(alloc.gateway().to_string()),
                });
            }
            IpNetwork::V6(n6) => {
                let gw: Option<Ipv6Addr> = match &range.gateway {
                    Some(g) => Some(
                        g.parse()
                            .map_err(|_| CniError::new(7, format!("invalid gateway {g}")))?,
                    ),
                    None => None,
                };
                let alloc = Allocator6::new(n6, gw);
                let last = match store.last_reserved(i) {
                    Some(IpAddr::V6(v)) => Some(v),
                    _ => None,
                };
                let ip = alloc
                    .next_ip(&leased_v6, last)
                    .ok_or_else(|| CniError::new(7, "no IPv6 addresses available in range"))?;
                chosen.push((IpAddr::V6(ip), i));
                ips.push(IpResult {
                    version: "6".into(),
                    address: format!("{}/{}", ip, alloc.prefix()),
                    gateway: Some(alloc.gateway().to_string()),
                });
            }
        }
    }
    if ips.is_empty() {
        return Err(CniError::new(7, "ipam.ranges is empty"));
    }
    for (ip, i) in &chosen {
        store
            .reserve(*ip, *i, &args.container_id, &args.ifname)
            .map_err(|e| CniError::new(5, "write lease").with_details(e.to_string()))?;
    }

    let result = CniResult {
        cni_version: if nc.cni_version.is_empty() {
            "0.3.1".into()
        } else {
            nc.cni_version.clone()
        },
        ips,
        routes: nc.ipam.routes.clone(),
    };
    Ok(result.to_json())
}
```

- [ ] **Step 6: Add a dual-family command test**

In `crates/cni-host-local/src/command.rs` `mod tests`, add a dual conf helper + test:

```rust
    fn dual_conf(data_dir: &str) -> String {
        format!(
            r#"{{"cniVersion":"0.3.1","name":"cbr0","ipam":{{"type":"host-local","ranges":[[{{"subnet":"10.244.1.0/24"}}],[{{"subnet":"fd00:10:244:1::/64"}}]],"routes":[{{"dst":"10.244.0.0/16"}},{{"dst":"fd00:10:244::/56"}}],"dataDir":"{data_dir}"}}}}"#
        )
    }

    #[test]
    fn add_allocates_one_ip_per_family() {
        let tmp = tempfile::tempdir().unwrap();
        let c = dual_conf(tmp.path().to_str().unwrap());
        let out = cmd_add(&args("ADD", "cid1"), &c).unwrap();
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["ips"].as_array().unwrap().len(), 2);
        assert_eq!(v["ips"][0]["version"], "4");
        assert_eq!(v["ips"][0]["address"], "10.244.1.2/24");
        assert_eq!(v["ips"][1]["version"], "6");
        assert_eq!(v["ips"][1]["address"], "fd00:10:244:1::2/64");
    }
```

- [ ] **Step 7: Run the crate tests + clippy**

Run: `cargo test -p cni-host-local 2>&1 | tail -15 && cargo clippy -p cni-host-local --all-targets -- -D warnings 2>&1 | tail -5`
Expected: PASS (v4-only tests unchanged: single IP result; new dual test) + clean.

- [ ] **Step 8: Commit**

```bash
git add crates/cni-host-local/src/alloc.rs crates/cni-host-local/src/command.rs
git commit -m "feat(cni-host-local): sequential Allocator6 + one IP per range-group in cmd_add"
```

---

### Task 4: `cni-bridge` — per-family `IpPlan` + container-ns config

Replace the single-family `IpPlan` with a per-family carrier and assign both families' addresses/routes inside the container netns.

**Files:**
- Modify: `crates/cni-bridge/src/plan.rs` (`IpPlan`, `ip_plan` + tests)
- Modify: `crates/cni-bridge/src/contns.rs` (`configure` assigns both families)

**Interfaces:**
- Consumes: `CniResult` with one or two `ips` entries.
- Produces: `IpPlan { v4: Option<FamilyPlan>, v6: Option<FamilyPlan> }`, `FamilyPlan { addr: IpAddr, prefix: u8, gateway: Option<IpAddr>, routes: Vec<IpNetwork> }`, `ip_plan(&CniResult) -> anyhow::Result<IpPlan>`.

- [ ] **Step 1: Failing tests for per-family `ip_plan`**

In `crates/cni-bridge/src/plan.rs` `mod tests`, replace `ip_plan_extracts_from_result` and add a dual test:

```rust
    #[test]
    fn ip_plan_v4_only() {
        let r = CniResult::parse(r#"{"cniVersion":"0.3.1","ips":[{"version":"4","address":"10.244.1.2/24","gateway":"10.244.1.1"}],"routes":[{"dst":"10.244.0.0/16"}]}"#).unwrap();
        let p = ip_plan(&r).unwrap();
        let v4 = p.v4.expect("v4 plan");
        assert_eq!(v4.addr, "10.244.1.2".parse::<std::net::IpAddr>().unwrap());
        assert_eq!(v4.prefix, 24);
        assert_eq!(v4.gateway, Some("10.244.1.1".parse().unwrap()));
        assert_eq!(v4.routes[0].to_string(), "10.244.0.0/16");
        assert!(p.v6.is_none());
    }

    #[test]
    fn ip_plan_dual_splits_families_and_routes() {
        let r = CniResult::parse(r#"{"cniVersion":"0.3.1","ips":[{"version":"4","address":"10.244.1.2/24","gateway":"10.244.1.1"},{"version":"6","address":"fd00:10:244:1::2/64","gateway":"fd00:10:244:1::1"}],"routes":[{"dst":"10.244.0.0/16"},{"dst":"fd00:10:244::/56"}]}"#).unwrap();
        let p = ip_plan(&r).unwrap();
        let v4 = p.v4.expect("v4");
        let v6 = p.v6.expect("v6");
        assert_eq!(v4.addr.to_string(), "10.244.1.2");
        assert_eq!(v4.routes.len(), 1);
        assert_eq!(v4.routes[0].to_string(), "10.244.0.0/16");
        assert_eq!(v6.addr.to_string(), "fd00:10:244:1::2");
        assert_eq!(v6.prefix, 64);
        assert_eq!(v6.gateway, Some("fd00:10:244:1::1".parse().unwrap()));
        assert_eq!(v6.routes.len(), 1);
        assert_eq!(v6.routes[0].to_string(), "fd00:10:244::/56");
    }
```

- [ ] **Step 2: Run to verify failure**

Run: `cargo test -p cni-bridge plan:: 2>&1 | tail -20`
Expected: compile errors — `IpPlan` has no `v4` field.

- [ ] **Step 3: Implement per-family `IpPlan`**

In `crates/cni-bridge/src/plan.rs`, replace the imports on lines 1-3 with:

```rust
use cni::result::CniResult;
use ipnetwork::IpNetwork;
use std::net::IpAddr;
```

Replace the `IpPlan` struct (lines 36-41) and `ip_plan` (lines 43-73) with:

```rust
/// One IP family's address+prefix, gateway, and route destinations.
pub struct FamilyPlan {
    pub addr: IpAddr,
    pub prefix: u8,
    pub gateway: Option<IpAddr>,
    pub routes: Vec<IpNetwork>,
}

/// The pod's per-family IP plan from the IPAM result. At least one family is present.
pub struct IpPlan {
    pub v4: Option<FamilyPlan>,
    pub v6: Option<FamilyPlan>,
}

pub fn ip_plan(result: &CniResult) -> anyhow::Result<IpPlan> {
    let mut v4: Option<FamilyPlan> = None;
    let mut v6: Option<FamilyPlan> = None;
    for ip in &result.ips {
        let net: IpNetwork = ip
            .address
            .parse()
            .map_err(|_| anyhow::anyhow!("bad IPAM address {}", ip.address))?;
        let gateway = match &ip.gateway {
            Some(g) => Some(
                g.parse::<IpAddr>()
                    .map_err(|_| anyhow::anyhow!("bad IPAM gateway {g}"))?,
            ),
            None => None,
        };
        let fp = FamilyPlan {
            addr: net.ip(),
            prefix: net.prefix(),
            gateway,
            routes: Vec::new(),
        };
        match net {
            IpNetwork::V4(_) => v4 = Some(fp),
            IpNetwork::V6(_) => v6 = Some(fp),
        }
    }
    for r in &result.routes {
        let net: IpNetwork = r
            .dst
            .parse()
            .map_err(|_| anyhow::anyhow!("bad route dst {}", r.dst))?;
        match net {
            IpNetwork::V4(_) => {
                if let Some(p) = &mut v4 {
                    p.routes.push(net);
                }
            }
            IpNetwork::V6(_) => {
                if let Some(p) = &mut v6 {
                    p.routes.push(net);
                }
            }
        }
    }
    if v4.is_none() && v6.is_none() {
        anyhow::bail!("IPAM result has no IPs");
    }
    Ok(IpPlan { v4, v6 })
}
```

- [ ] **Step 4: Assign both families in `contns.rs`**

In `crates/cni-bridge/src/contns.rs`, replace the import on line 5 (`use std::net::Ipv4Addr;`) with `use std::net::{Ipv4Addr, Ipv6Addr};` and add `use crate::plan::FamilyPlan;` (keep `use crate::plan::IpPlan;`). Replace the body of `configure` from the address-assignment onward (lines 64-96, i.e. after the `set iface up` block) with per-family application:

```rust
    if let Some(fp) = &plan.v4 {
        apply_family(&h, idx, fp, add_default_route).await?;
    }
    if let Some(fp) = &plan.v6 {
        apply_family(&h, idx, fp, add_default_route).await?;
    }
    Ok(())
}

/// Assign one family's address, its routes (via the family gateway), and an
/// optional default route, using the address-family-correct netlink builders.
async fn apply_family(
    h: &rtnetlink::Handle,
    idx: u32,
    fp: &FamilyPlan,
    add_default_route: bool,
) -> Result<()> {
    h.address()
        .add(idx, fp.addr, fp.prefix)
        .execute()
        .await
        .context("assign pod ip")?;

    for net in &fp.routes {
        match net {
            ipnetwork::IpNetwork::V4(n) => {
                let mut req = h
                    .route()
                    .add()
                    .v4()
                    .destination_prefix(n.network(), n.prefix())
                    .output_interface(idx);
                if let Some(IpAddr::V4(g)) = fp.gateway {
                    req = req.gateway(g);
                }
                let _ = req.execute().await;
            }
            ipnetwork::IpNetwork::V6(n) => {
                let mut req = h
                    .route()
                    .add()
                    .v6()
                    .destination_prefix(n.network(), n.prefix())
                    .output_interface(idx);
                if let Some(IpAddr::V6(g)) = fp.gateway {
                    req = req.gateway(g);
                }
                let _ = req.execute().await;
            }
        }
    }

    if add_default_route {
        match fp.gateway {
            Some(IpAddr::V4(g)) => {
                let _ = h
                    .route()
                    .add()
                    .v4()
                    .destination_prefix(Ipv4Addr::UNSPECIFIED, 0)
                    .gateway(g)
                    .output_interface(idx)
                    .execute()
                    .await;
            }
            Some(IpAddr::V6(g)) => {
                let _ = h
                    .route()
                    .add()
                    .v6()
                    .destination_prefix(Ipv6Addr::UNSPECIFIED, 0)
                    .gateway(g)
                    .output_interface(idx)
                    .execute()
                    .await;
            }
            None => {}
        }
    }
    Ok(())
}
```

Add `use std::net::IpAddr;` to the imports as well (used by the match arms).

- [ ] **Step 5: Build + test the crate + clippy**

Run: `cargo test -p cni-bridge 2>&1 | tail -15 && cargo clippy -p cni-bridge --all-targets -- -D warnings 2>&1 | tail -5`
Expected: PASS (plan tests, incl. dual) + clean. (`contns.rs` has no unit tests; it must compile.)

- [ ] **Step 6: Commit**

```bash
git add crates/cni-bridge/src/plan.rs crates/cni-bridge/src/contns.rs
git commit -m "feat(cni-bridge): per-family IpPlan and dual-family container-ns address/routes"
```

---

### Task 5: `cni-bridge` — dual bridge gateway + IPv6 forwarding

Set the bridge gateway for each present family and enable IPv6 forwarding when a v6 family is present.

**Files:**
- Modify: `crates/cni-bridge/src/hostns.rs` (`set_bridge_gateway` takes `IpAddr`)
- Modify: `crates/cni-bridge/src/main.rs` (`wire_pod` step 6: per-family gateway + both forwarding sysctls)

**Interfaces:**
- Consumes: `hostns::set_bridge_gateway(handle, bridge_idx, gw: IpAddr, prefix: u8)`.

- [ ] **Step 1: Generalize `set_bridge_gateway` to `IpAddr`**

In `crates/cni-bridge/src/hostns.rs`, change the import on line 4 from `use std::net::Ipv4Addr;` to `use std::net::IpAddr;`, and change the `set_bridge_gateway` signature (line 114-119) parameter from `gw: Ipv4Addr` to `gw: IpAddr`. In the body, change `handle.address().add(bridge_idx, gw.into(), prefix)` to `handle.address().add(bridge_idx, gw, prefix)` — `.add` takes `IpAddr`, so `gw` is passed directly (keeping `gw.into()` would trip clippy's `useless_conversion` under `-D warnings`).

- [ ] **Step 2: Per-family gateway + forwarding in `main.rs`**

In `crates/cni-bridge/src/main.rs`, add `use std::net::IpAddr;` to the imports. Replace the isGateway block in `wire_pod` (lines 99-116) with:

```rust
    // 6. isGateway: set the bridge IP per family + enable forwarding per family.
    if conf.is_gateway {
        for ip in &ipam.ips {
            let gw = ip.gateway.as_ref().and_then(|g| g.parse::<IpAddr>().ok());
            if let Some(gw) = gw {
                let default_prefix = match gw {
                    IpAddr::V4(_) => 24,
                    IpAddr::V6(_) => 64,
                };
                let prefix = ip
                    .address
                    .split('/')
                    .nth(1)
                    .and_then(|p| p.parse().ok())
                    .unwrap_or(default_prefix);
                let _ = hostns::set_bridge_gateway(h, bridge_idx, gw, prefix).await;
            }
        }
        if ipam.ips.iter().any(|i| i.version == "4") {
            let _ = std::fs::write("/proc/sys/net/ipv4/ip_forward", "1");
        }
        if ipam.ips.iter().any(|i| i.version == "6") {
            let _ = std::fs::write("/proc/sys/net/ipv6/conf/all/forwarding", "1");
        }
    }
```

- [ ] **Step 3: Full local gate**

Run:
```bash
cargo fmt --all -- --check && \
cargo clippy --workspace --all-targets -- -D warnings 2>&1 | tail -5 && \
cargo test --workspace --locked 2>&1 | tail -15
```
Expected: fmt clean, clippy clean, all tests PASS.

- [ ] **Step 4: Commit**

```bash
git add crates/cni-bridge/src/hostns.rs crates/cni-bridge/src/main.rs
git commit -m "feat(cni-bridge): dual bridge gateway + enable IPv6 forwarding"
```

---

## Final verification (after all tasks)

- [ ] `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace --locked` — all clean/green.
- [ ] **Backward-compat:** `cni-flannel` v4-only delegate has a single range + route (`v4_only_delegate_has_single_range_and_route`); `cni-host-local` v4-only `cmd_add` returns a single `version:"4"` IP (`add_allocates_first_host_and_persists`); `cni-bridge` `ip_plan` v4-only has `v6: None`.
- [ ] **No v4 runtime regression:** `docker build -t flannel-rs:dev . && bash tests/smoke/run.sh flannel-rs && bash tests/smoke/run.sh flannel-rs-hostgw` — both `SMOKE PASSED`. (These exercise the CNI chain end-to-end on a v4 cluster.)
- [ ] `git diff --stat main` touches only `crates/cni-flannel/src/{subnetenv,delegate,main}.rs`, `crates/cni-host-local/src/{store,alloc,command}.rs`, `crates/cni-bridge/src/{plan,contns,hostns,main}.rs`, and `docs/` — no `cni` shared-crate, `cni-portmap`, `flanneld`, `deploy/`, or `tests/` changes.
