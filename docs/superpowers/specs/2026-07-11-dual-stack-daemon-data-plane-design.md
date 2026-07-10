# Daemon data plane (dual-stack + IPv6-only) — design

**Date:** 2026-07-11
**Status:** approved (brainstorming)
**Sub-project:** 2 of 6 in the IPv6/dual-stack effort (tracks issue #5)

## Context

Slice 1 delivered a RED dual-stack smoke harness. Slice 2 makes the `flanneld`
daemon **aware of and able to advertise** IPv6 addressing: config parsing, reading
`spec.podCIDRs`, carrying per-family leases, publishing `public-ipv6`, and writing
`FLANNEL_IPV6_*` to `subnet.env`. It does **not** create the `flannel-v6.1` device or
program v6 routes (slice 4), nor wire the CNI chain (slice 3). Its verification is
cargo unit tests over pure functions; the slice-1 harness stays RED until slices 3–4.

The addressing model is **family-optional**: each family (IPv4, IPv6) is independently
present-or-absent, so v4-only, v6-only, and dual-stack all fall out of one design. This
was chosen over a v4-mandatory model so IPv6-only clusters are supported without a later
refactor.

## Backward-compatibility guard (non-negotiable)

The existing single-stack `net-conf.json` (`Network` + `Backend`, no `Enable*` flags)
MUST resolve to IPv4-only and behave **byte-for-byte as today**:
- `subnet.env` identical (only `FLANNEL_NETWORK`/`FLANNEL_SUBNET`/`FLANNEL_MTU`/`FLANNEL_IPMASQ`);
- annotations identical (`public-ip`, no `public-ipv6`);
- peer decode identical.
A dedicated unit test asserts the legacy config yields today's exact `subnet.env` and
lease. The green IPv4 smoke/conformance/reconcile CI must not regress.

## Parity reference (upstream Go flannel)

- net-conf: `EnableIPv4` (default true), `EnableIPv6` (default false), `IPv6Network`
  (mandatory when `EnableIPv6`).
- subnet.env adds `FLANNEL_IPV6_NETWORK`, `FLANNEL_IPV6_SUBNET`; `FLANNEL_MTU` single.
- node lease: `spec.podCIDRs` plural, classified by family; annotations `public-ipv6`
  (plain string) and `backend-v6-data` (VtepMACv6 — deferred to slice 4).

## Components

### 1. Config + validation — `crates/flanneld/src/config.rs`

`NetConf` gains fields:
- `enable_ipv4: bool` — serde default `true` (`#[serde(default = "default_true")]`).
- `enable_ipv6: bool` — serde default `false`.
- `network: Option<String>` (was `String`) — `Network`.
- `ipv6_network: Option<String>` — `IPv6Network`.

`NetConf::parse` validation (fail with a clear `anyhow` message on each):
- At least one of `enable_ipv4`/`enable_ipv6` is true; else error
  `"at least one of EnableIPv4/EnableIPv6 must be enabled"`.
- If `enable_ipv4`: `network` present and parses as `ipnetwork::Ipv4Network`; else error.
- If `enable_ipv6`: `ipv6_network` present and parses as `ipnetwork::Ipv6Network`; else
  error `"EnableIPv6 requires a valid IPv6Network"`.
- `SubnetLen`/`SubnetMin`/`SubnetMax` and IPv6 equivalents remain ignored.

`Backend`/`BackendType` unchanged.

### 2. Lease / Peer — `crates/flanneld/src/peer.rs`, `kube_mgr.rs::OwnNode`

```rust
pub struct Peer {
    pub node: String,
    pub pod_cidr: Option<String>,      // v4 lease, e.g. 10.244.2.0/24
    pub public_ip: Option<String>,     // v4 underlay IP
    pub pod_cidr_v6: Option<String>,   // v6 lease, e.g. fd00:10:244:2::/64
    pub public_ip_v6: Option<String>,  // v6 underlay IP
    pub vtep_mac: Option<String>,      // v4 flannel.1 MAC (vxlan). v6 VtepMAC (backend-v6-data) = slice 4.
}
```
```rust
pub struct OwnNode {
    pub pod_cidr: Option<String>,
    pub public_ip: Option<String>,
    pub pod_cidr_v6: Option<String>,
    pub public_ip_v6: Option<String>,
}
```
`reconcile()` is unchanged in logic (field-equality diff); it now also detects v6 changes
because the new fields participate in `PartialEq`.

### 3. subnet.env — `crates/flanneld/src/subnet.rs`

`SubnetEnv` fields become:
```rust
pub struct SubnetEnv {
    pub network: Option<String>,
    pub subnet: Option<String>,
    pub ipv6_network: Option<String>,
    pub ipv6_subnet: Option<String>,
    pub mtu: u32,
    pub ipmasq: bool,
}
```
`render()`:
- if `network` & `subnet` present: emit `FLANNEL_NETWORK=…\nFLANNEL_SUBNET=…\n`;
- if `ipv6_network` & `ipv6_subnet` present: emit `FLANNEL_IPV6_NETWORK=…\nFLANNEL_IPV6_SUBNET=…\n`;
- always emit `FLANNEL_MTU=…\nFLANNEL_IPMASQ=…\n` last.

Order for the v4-only case must exactly match today's output. `subnet_in_network`,
`vxlan_mtu`, `host_gw_mtu` are unchanged (a v6 containment check, if needed, lands with
the v6 backend in slice 4).

### 4. Kube subnet manager — `crates/flanneld/src/kube_mgr.rs`

- **`extract_own_node`**: read `spec.podCIDRs` (plural) when present; classify each entry
  by parsing as `IpNetwork` (v4 → `pod_cidr`, v6 → `pod_cidr_v6`). If `podCIDRs` is
  absent, fall back to the singular `spec.pod_cidr` as the v4 value (legacy single-stack).
  Select the first `InternalIP` address that parses as IPv4 → `public_ip`, and the first
  that parses as IPv6 → `public_ip_v6`. Error only if neither family is populated.
- **`build_publish_patch`**: signature gains the node's v6 public IP. Writes
  `public-ip` iff a v4 public IP is present, `public-ipv6` iff a v6 public IP is present,
  plus `backend-type` and `kube-subnet-manager-managed` as today. `backend-data`
  (v4 VtepMAC) as today; `backend-v6-data` deferred to slice 4.
- **`node_to_peer`**: decode v4 (`public-ip` + v4 `pod_cidr`) and/or v6 (`public-ipv6` +
  v6 `pod_cidr_v6`) from the node's `podCIDRs` + annotations. Include the peer if it has
  complete data for **at least one active family**. vxlan still requires `backend-data`
  VtepMAC for the v4 path (unchanged); the v6 VtepMAC requirement lands in slice 4.

Family classification of a peer's `podCIDRs` uses the same parse-by-family helper as
`extract_own_node` (extract it as a shared pure function, e.g. `classify_pod_cidrs`).

### 5. Runtime call-site ripple — `crates/flanneld/src/main.rs`

Making `Peer.pod_cidr`/`public_ip` and `OwnNode` fields optional forces the bootstrap +
reconcile/netlink dispatch to guard the v4 path with `if let Some(...)`:
- bootstrap: build `SubnetEnv` from whichever families `own_node` has; publish using the
  per-family public IPs;
- reconcile dispatch: run the existing v4 netlink actions only when the peer has a v4
  `pod_cidr`/`public_ip` (today they always do). No v6 netlink here — that is slice 4.

Behavior when v4 is present is identical to today. This is the only runtime (non-pure)
code slice 2 changes; it is mechanical guarding, no new netlink logic.

## Non-goals (later slices)

- `flannel-v6.1` device, v6 routes/neighbors/fdb, v6 MTU (slice 4).
- `backend-v6-data` / v6 VtepMAC publish+decode (slice 4).
- CNI dual-stack ranges/routes (slice 3).
- ip-masq v6 / ip6tables (slice 5).
- Turning the slice-1 harness green (slices 3–4).

## Success criteria

1. `cargo test --workspace --locked` passes, including new unit tests for: config
   defaults + every validation branch; `podCIDRs` classification (v4-only, v6-only,
   dual, malformed, legacy singular fallback); `subnet.env` render for all three family
   combinations; annotation publish/decode round-trips incl. `public-ipv6`;
   `node_to_peer` family completeness.
2. **Backward-compat test:** the legacy net-conf (`{"Network":"10.244.0.0/16",
   "Backend":{"Type":"vxlan"}}`) parses to `enable_ipv4=true, enable_ipv6=false` and
   produces today's exact `subnet.env` string and a v4-only lease.
3. `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets -- -D
   warnings` clean.
4. The existing IPv4 smoke/conformance/reconcile behaviour is unchanged (guarded by the
   backward-compat test + unchanged v4 netlink path). Running the kind smoke `flannel-rs`
   + `flannel-rs-hostgw` locally stays green.

## Testing approach

- Pure functions are the unit-test seam (config parse, `classify_pod_cidrs`, InternalIP
  selection, `SubnetEnv::render`, annotation encode/decode, `node_to_peer`). TDD:
  failing test first, then implement.
- Netlink/kube I/O and the watch loop stay integration-tested by the kind harness
  (unchanged for v4; v6 exercised once slices 3–4 land).
- Per CLAUDE.md golden rules: this changes daemon bootstrap/annotation/subnet.env
  behaviour, so run the kind smoke matrix (`flannel-rs`, `flannel-rs-hostgw`) locally
  before push to confirm no v4 regression — even though `cargo test` is the primary gate.
