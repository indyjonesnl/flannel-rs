# CNI chain dual-stack — design

**Date:** 2026-07-11
**Status:** approved (brainstorming)
**Sub-project:** 3 of 6 in the IPv6/dual-stack effort (tracks issue #5)

## Context

Slice 2 made `flanneld` write `FLANNEL_IPV6_*` to `subnet.env` and advertise a v6
lease. Slice 3 makes the per-pod CNI chain (`flannel → bridge → host-local`) act on it:
allocate a v6 pod address alongside the v4 one and wire both onto the veth. Device
creation and v6 routes on the node overlay are slice 4; this slice is unit-tested and
does not turn the slice-1 kind harness green on its own.

**Key enabler:** the shared `cni` crate types are already dual-stack-capable —
`CniResult.ips` is `Vec<IpResult>` with a per-entry `version` string, and
`IpamConfig.ranges` is `Vec<Vec<RangeConfig>>` (the CNI range-group convention). No
shared-type changes are needed; all IPv4 assumptions live in the producers/consumers.

## Model

Each IP family is its own **range-group** (upstream flannel/host-local convention). A
dual-stack `subnet.env` → `cni-flannel` emits two range-groups → `host-local` allocates
one IP per group (one v4, one v6) → `cni-bridge` assigns both to the pod veth. A
v4-only `subnet.env` yields exactly one range-group and today's behavior, byte-for-byte.

## Backward-compatibility guard (non-negotiable)

With a v4-only `subnet.env` (no `FLANNEL_IPV6_*`), every crate must behave exactly as
today: `cni-flannel` emits a single range + route; `host-local` returns a single
`version:"4"` IP and writes `last_reserved_ip.0`; `cni-bridge` assigns one v4 address
and writes only `net.ipv4.ip_forward`. Dedicated tests pin this per crate. The green
IPv4 smoke/conformance CI must not regress.

## Components

### 1. `crates/cni-flannel`

- **`subnetenv.rs`**: add optional `ipv6_network: Option<String>` and
  `ipv6_subnet: Option<String>` to `SubnetEnv`; parse `FLANNEL_IPV6_NETWORK` /
  `FLANNEL_IPV6_SUBNET` when present (unknown keys still ignored; the four v4 keys keep
  their current required/optional semantics). v4-only files parse to `None` v6 fields.
- **`delegate.rs`**: `build_delegate` emits the IPAM `ranges`/`routes` per family:
  - v4 present: range-group `[{"subnet": subnet}]`, route `{"dst": network}` (as today).
  - v6 present: append range-group `[{"subnet": ipv6_subnet}]` and route
    `{"dst": ipv6_network}`.
  So a dual-stack delegate has `ranges: [[{v4}],[{v6}]]` and both routes; a v4-only
  delegate is unchanged.

### 2. `crates/cni-host-local` — store (`store.rs`)

- Generalize lease-file handling from `Ipv4Addr` to `IpAddr`: `leased()` returns
  `HashSet<IpAddr>`; `release`/`has` parse filenames as `IpAddr` (IPv6 addresses are
  valid host-local filenames, matching Go host-local). Filenames remain the plain IP
  string.
- Parameterize the last-reserved pointer by range index: `last_reserved(range_idx)` and
  `reserve(ip, range_idx, ...)` read/write `last_reserved_ip.<range_idx>` (`.0` for the
  first/v4 group, `.1` for the second/v6 group) instead of a hardcoded `.0`.

### 3. `crates/cni-host-local` — allocation (`alloc.rs`, `command.rs`)

- Keep the existing v4 `Allocator` (materializes host set, excludes network/broadcast/
  gateway, `/16` cap) **unchanged**.
- Add `Allocator6` for IPv6: fields `net: Ipv6Network`, `gateway: Ipv6Addr`. It allocates
  **sequentially over `u128`** — never materializing the host set (a `/64` has 2⁶⁴
  hosts). `next_ip(&self, leased: &HashSet<Ipv6Addr>, last: Option<Ipv6Addr>) ->
  Option<Ipv6Addr>`: start at `last+1` (or first-usable = `network()+1` if none), step
  by 1, wrap at the range end, skip `leased` and the gateway, return `None` after a full
  loop. No broadcast concept; no `/16` cap (v6 subnets are `/64`).
- `command.rs`:
  - `cmd_add` iterates **all** range-groups (`nc.ipam.ranges`). For outer index `i`, take
    the group's first `RangeConfig`, parse `subnet` as `ipnetwork::IpNetwork`, dispatch to
    the v4 `Allocator` or `Allocator6` by family, allocate against the family-filtered
    leased set, `reserve(ip, i, ...)`, and push `IpResult { version: "4"|"6", address:
    "<ip>/<prefix>", gateway: <family gateway> }`. `routes` pass through from `nc.ipam.routes`
    (they already carry both families from `cni-flannel`).
  - `cmd_del`/`cmd_check` free/verify the pod's lease across all families (iterate the
    store, family-agnostic by `IpAddr`).
  - v4-only input (one range-group) yields exactly today's single-IP result.

### 4. `crates/cni-bridge`

- **`plan.rs`**: replace the single-family `IpPlan` with a per-family carrier:
  `IpPlan { v4: Option<FamilyPlan>, v6: Option<FamilyPlan> }`, where
  `FamilyPlan { addr, prefix, gateway: Option<..>, routes }`. `ip_plan` iterates
  `result.ips`, routing each entry to `v4`/`v6` by its `version`; `result.routes` are
  split by parsing each `dst` as v4 or v6. At least one family must be present.
- **`contns.rs`**: assign each present family's address to the container iface; program
  its routes with the family-correct netlink builder (`.v4()` / `.v6()`); add the
  family-correct default route (`0.0.0.0/0` via v4 gw / `::/0` via v6 gw) when requested.
- **`hostns.rs`**: `set_bridge_gateway` is called once per present family (v4 and/or v6
  bridge address), tolerating EEXIST as today.
- **`main.rs`**: derive the bridge gateway per family from the IPAM result; when acting
  as gateway, write **both** `/proc/sys/net/ipv4/ip_forward` and
  `/proc/sys/net/ipv6/conf/all/forwarding` (v6 only when a v6 family is present).

## Non-goals (later / out of scope)

- `cni-portmap` v6 (hostPort over IPv6) — follow-up, not in this slice.
- The `flannel-v6.1` device, v6 overlay routes, `backend-v6-data` — slice 4.
- Turning the slice-1 kind harness green (needs slice 4's in-cluster v6 subnet.env +
  device).
- Any `cni` shared-crate schema change (types already suffice).

## Success criteria

1. `cargo test --workspace --locked` passes, including new unit tests:
   - `cni-flannel`: subnet.env v6 parse (present + absent); delegate emits dual
     range-groups + both routes for dual, single for v4-only.
   - `cni-host-local`: `Allocator6` first-usable, sequential next, skip-leased,
     gateway-skip, wrap-around, and allocation within a large prefix (e.g. `/64`) without
     materializing; store v6 lease round-trip and per-range-index `last_reserved`;
     `command` dual-family result (two `ips` entries, versions "4"+"6"); v4-only result
     unchanged.
   - `cni-bridge`: `ip_plan` builds per-family plans and splits routes by family;
     v4-only plan unchanged.
2. **Backward-compat tests:** v4-only paths in all four crates produce today's exact
   output (single range/route, single `version:"4"` IP + `last_reserved_ip.0`, one bridge
   address, only `ipv4.ip_forward`).
3. `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets -- -D
   warnings` clean.
4. The existing IPv4 smoke/conformance behaviour is unchanged: running the kind smoke
   `flannel-rs` + `flannel-rs-hostgw` locally stays green.

## Testing approach

- Pure/near-pure seams are the unit-test surface: `SubnetEnv::parse`, `build_delegate`,
  `Allocator6` (fully pure), `Store` (temp-dir filesystem), `command` result building,
  `ip_plan`. The netns/netlink assignment in `contns.rs`/`hostns.rs` stays
  integration-tested by the kind harness (v4 today; v6 once slice 4 lands).
- TDD: failing test first for each pure function, then implement.
- Per CLAUDE.md golden rules: this changes the CNI data path, so run the kind smoke
  matrix locally (`flannel-rs`, `flannel-rs-hostgw`) before push to confirm no v4
  regression — `cargo test` is the primary gate.
