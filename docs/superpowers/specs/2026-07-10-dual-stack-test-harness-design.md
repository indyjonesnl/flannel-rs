# Dual-stack test harness (RED) — design

**Date:** 2026-07-10
**Status:** approved (brainstorming)
**Sub-project:** 1 of 6 in the IPv6/dual-stack effort (tracks issue #5)

## Context

flannel-rs is IPv4-only. A repo-wide grep finds zero `Ipv6`/`ip6tables`/`AF_INET6`/
`podCIDRs` in `crates/`. The goal of the wider effort is full dual-stack parity with
upstream Go flannel (vxlan + host-gw), built in six sequenced, independently-testable
slices:

1. **Dual-stack test harness (RED)** — this spec.
2. Daemon data plane: `config.rs` (`EnableIPv4/EnableIPv6/IPv6Network`), subnet manager
   reads `spec.podCIDRs`, dual lease + `public-ipv6`/`backend-v6-data` annotations,
   `subnet.env` emits `FLANNEL_IPV6_*`.
3. CNI chain dual-stack: `cni-flannel` two ranges+routes; `host-local` v6 allocator;
   `bridge` v6 address + `ipv6.conf.all.forwarding`.
4. Backends v6: netlink v6, vxlan `flannel-v6.1`, host-gw v6 route list, reconcile both
   families.
5. ip-masq v6: `ip6tables` handle, v6 `FLANNEL-POSTRTG`/`FLANNEL-FWD` chains.
6. Full green: k0s dual-stack, remove conformance IPv6 skip, flip CI job to required,
   close #5.

This spec covers **slice 1 only**.

## Goal

A kind-based dual-stack smoke run that stands up a v4+v6 cluster, runs dual-stack
assertions, and **RED-fails on today's IPv4-only flannel-rs with a legible message**
(e.g. "pod has no IPv6 address", "flannel-v6.1 missing") — not a harness bug or crash.
This failing run is the end-to-end acceptance gate that slices 2–5 turn green.

## Scope

**In scope:** kind + vxlan, one new smoke variant, dual-stack assertions, a CI job that
runs allow-fail (visibly RED).

**Out of scope (later slices):** k0s dual-stack, host-gw dual-stack, conformance IPv6
un-skip, any `crates/` changes. This slice touches only `deploy/` fixtures, `tests/`,
and `.github/workflows/`.

## Parity reference (upstream Go flannel)

The assertions encode the upstream dual-stack contract so later slices have a fixed
target:

- **net-conf.json:** `EnableIPv4` (default true), `EnableIPv6`, `IPv6Network` (mandatory
  when v6 on).
- **subnet.env (v6 on):** adds `FLANNEL_IPV6_NETWORK`, `FLANNEL_IPV6_SUBNET`; `FLANNEL_MTU`
  stays single-valued.
- **node PodCIDRs:** dual-stack kube hands out `spec.podCIDRs` (plural) — one v4, one v6.
- **vxlan:** two devices, same VNI — `flannel.1` (v4) and `flannel-v6.1` (v6).
- **pod addressing:** each pod gets one v4 + one v6 address (`status.podIPs` plural).

## Components

### 1. `deploy/kind-cluster-dual.yaml` (new)

```yaml
kind: Cluster
apiVersion: kind.x-k8s.io/v1alpha4
networking:
  ipFamily: dual
  podSubnet: "10.244.0.0/16,fd00:10:244::/56"
  serviceSubnet: "10.96.0.0/16,fd00:10:96::/112"
  disableDefaultCNI: true
nodes:
  - role: control-plane
  - role: worker
  - role: worker
```

kind auto-configures a dual-stack kube-controller-manager, so every node gets both
PodCIDRs. Node image pinned to the same `kindest/node` version as `kind-cluster.yaml`.
The v4 podSubnet matches the existing single-stack harness (`10.244.0.0/16`); the v6
ULA prefix `fd00:10:244::/56` must equal the `IPv6Network` in the dual net-conf.

### 2. Dual `net-conf.json` (generated, no new manifest)

`cluster.sh`'s variant→manifest mapping gains a `flannel-rs-dual` case that transforms
`deploy/flannel-rs.yaml` with a targeted `sed`, injecting the two v6 keys into
`net-conf.json` (same generate-by-sed pattern the host-gw variant already uses):

```sh
# after the "Network" line inside net-conf.json
sed 's|\("Network": "10.244.0.0/16",\)|\1\n    "EnableIPv6": true,\n    "IPv6Network": "fd00:10:244::/56",|'
```

Rationale: a third full manifest would worsen the documented RBAC two-manifest sync
gotcha. net-conf is pure config; generating it keeps a single source of truth.

### 3. `tests/smoke/assert.sh` dual-stack mode

Add an `IPFAMILY` env var (`ipv4` default | `dual`). The single-stack path is unchanged
and MUST stay green on all existing runs. When `IPFAMILY=dual`, additionally:

- **PodCIDRs:** read `spec.podCIDRs` (plural) per node; expect one v4 + one v6 entry.
- **Pod addresses:** read `status.podIPs` (plural); assert each pod (server + client) has
  exactly one v4 and one v6 address, each within the node's matching-family PodCIDR
  (reuse the existing Python `ipaddress` check, once per family).
- **vxlan devices:** assert both `flannel.1` and `flannel-v6.1` present on each node
  (plain `ip link show`, per the BusyBox-compat rule already in the file).
- **Routes:** existing `ip route` check for the peer v4 CIDR, plus `ip -6 route` for the
  peer v6 CIDR on the client node.
- **Connectivity:** existing v4 ping/curl, plus v6 — `ping -6 -c3 <v6>` and
  `curl -g --max-time 5 "http://[<v6>]:80/hostname"` (agnhost serves dual-stack). Reuse
  the existing `retry` helper and `node_http`.

Every failure path prints a specific `FAIL:` message naming the missing v6 artifact so
the RED result is self-explanatory.

### 4. `tests/smoke/run.sh` variant `flannel-rs-dual`

- Parameterize `cluster_up` so the kind config file is chosen per variant
  (`kind-cluster-dual.yaml` for the dual variant, `kind-cluster.yaml` otherwise). Today
  it is hardcoded — this is the one small refactor to shared harness code.
- For `flannel-rs-dual`: export `BACKEND=vxlan` and `IPFAMILY=dual`, then run `assert.sh`.

### 5. CI job

Add `kind dual-stack smoke (flannel-rs-dual)` to `.github/workflows/ci.yml`,
`needs: test`, **`continue-on-error: true`** (allow-fail). Steps mirror the existing kind
smoke job plus IPv6 enablement (see risk). Slice 6 flips this to required and drops
`continue-on-error`.

## Key risk: GitHub Actions IPv6

kind dual-stack needs the docker daemon configured with IPv6 + `ip6tables`, which GH
ubuntu runners do not enable by default. The CI job must:

- write `/etc/docker/daemon.json` with `{"ipv6": true, "ip6tables": true,
  "fixed-cidr-v6": "fd00:dead:beef::/48"}` and restart docker;
- `modprobe ip6_tables` / `br_netfilter`;
- `sysctl net.bridge.bridge-nf-call-ip6tables=1` (`cluster.sh` already sets this).

If dual-stack proves unworkable on GH runners, the fallback is to keep the job local-only
(documented in the workflow) until slice 6 revisits it. Surfacing this risk early is the
main reason the harness is slice 1. Local verification is on the developer's machine,
where docker IPv6 can be enabled directly.

## Success criteria

1. `bash tests/smoke/run.sh flannel-rs-dual` brings up a dual-stack kind cluster, runs
   the dual-stack assertions, and **RED-fails** with a message naming the missing IPv6
   artifact (pod v6 address or `flannel-v6.1`) — it does not crash or hang.
2. `bash tests/smoke/run.sh flannel-rs`, `bash tests/smoke/run.sh flannel-rs-hostgw`, and
   both `run-k0s.sh` variants remain **green and byte-for-byte behaviourally unchanged**
   (single-stack path not disturbed).
3. The CI dual-stack job exists, runs allow-fail, and is visibly RED.
4. No `crates/` changes; local cargo gate (fmt/clippy/build/test) unaffected.

## Testing approach

- The harness is shell + YAML; there is no Rust unit-test seam. Verification is running
  the smoke variants locally.
- Prove RED: run `flannel-rs-dual` locally, confirm it fails at the IPv6 assertion with
  the intended message.
- Prove no regression: run `flannel-rs` and `flannel-rs-hostgw` (kind) and both k0s
  variants locally; all must stay green.
- CLAUDE.md golden rule: daemon behaviour is unchanged (no `crates/` edits), so the risk
  is confined to the harness itself; still run the full smoke matrix locally before push.
