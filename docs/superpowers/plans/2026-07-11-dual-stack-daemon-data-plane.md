# Daemon Data Plane (dual-stack + IPv6-only) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make `flanneld` parse dual-stack/IPv6 config, read `spec.podCIDRs`, carry per-family leases, publish `public-ipv6`, and write `FLANNEL_IPV6_*` to `subnet.env` — with a family-optional addressing model (v4-only, v6-only, dual all fall out of one design).

**Architecture:** Extend the existing pure-function seams in the `flanneld` crate (`config.rs`, `subnet.rs`, `kube_mgr.rs`, `peer.rs`) so every address/CIDR is per-family optional, then guard the runtime call sites (`main.rs`, `netlink.rs`) so the IPv4 path is byte-for-byte unchanged. Device creation, v6 routes, `backend-v6-data`, CNI, and ip-masq v6 are out of scope (later slices).

**Tech Stack:** Rust (edition 2021), `serde`/`serde_json`, `ipnetwork`, `k8s-openapi`/`kube`, inline `#[cfg(test)]` unit tests.

## Global Constraints

- **Backward compatibility is non-negotiable.** The legacy net-conf `{"Network":"10.244.0.0/16","Backend":{"Type":"vxlan"}}` must parse to `enable_ipv4=true, enable_ipv6=false` and produce today's **exact** `subnet.env` string and a v4-only lease/annotations. A dedicated test asserts this.
- **Family-optional model:** a family (v4/v6) is active iff its `Enable*` flag is set AND the node has a PodCIDR in that family.
- **Annotation prefix:** `flannel.alpha.coreos.com` (unchanged); new key `public-ipv6` (plain string). `backend-v6-data`/v6 VtepMAC are **deferred to slice 4** — do NOT add them here.
- **No device/route/CNI/ip-masq-v6 work.** v6 netlink, `flannel-v6.1`, and ip6tables are later slices. The v6 subnet.env/annotations are *advertised* but not yet acted on.
- **IPv6-only runtime is not operational this slice.** The types/config/subnet.env support v6-only, but a `enable_ipv4=false` config returns a `Fatal` at bootstrap ("IPv6-only runtime pending backend slice"). Dual-stack (v4+v6) and v4-only run fully.
- **Inline tests go last in the file** (`items-after-test-module` clippy lint). Test module uses `use super::*;`.
- **The local gate must pass:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo build --workspace --locked`, `cargo test --workspace --locked`.
- **Every task leaves the tree compiling and green.** Conventional Commits.
- Work from `/home/jones/PhpstormProjects/flannel-rs`, branch `003-dual-stack-daemon-data-plane`.

---

### Task 1: `subnet.rs` — family-optional SubnetEnv

Make `SubnetEnv` carry optional v4 and v6 network/subnet and render each family only when present. v4-only output must be byte-identical to today.

**Files:**
- Modify: `crates/flanneld/src/subnet.rs` (the `SubnetEnv` struct + `render`, and its tests)
- Modify: `crates/flanneld/src/main.rs:120-125` (construction site — keep it compiling)

**Interfaces:**
- Produces: `SubnetEnv { network: Option<String>, subnet: Option<String>, ipv6_network: Option<String>, ipv6_subnet: Option<String>, mtu: u32, ipmasq: bool }` with `fn render(&self) -> String`.

- [ ] **Step 1: Update the `renders_subnet_env` test and add family-combo tests**

Replace the `renders_subnet_env` test in `crates/flanneld/src/subnet.rs` and add two more, inside the existing `mod tests`:

```rust
    #[test]
    fn renders_v4_only_subnet_env_identically_to_today() {
        let e = SubnetEnv {
            network: Some("10.244.0.0/16".into()),
            subnet: Some("10.244.1.0/24".into()),
            ipv6_network: None,
            ipv6_subnet: None,
            mtu: 1450,
            ipmasq: true,
        };
        assert_eq!(
            e.render(),
            "FLANNEL_NETWORK=10.244.0.0/16\nFLANNEL_SUBNET=10.244.1.0/24\nFLANNEL_MTU=1450\nFLANNEL_IPMASQ=true\n"
        );
    }

    #[test]
    fn renders_dual_stack_subnet_env() {
        let e = SubnetEnv {
            network: Some("10.244.0.0/16".into()),
            subnet: Some("10.244.1.0/24".into()),
            ipv6_network: Some("fd00:10:244::/56".into()),
            ipv6_subnet: Some("fd00:10:244:1::/64".into()),
            mtu: 1450,
            ipmasq: true,
        };
        assert_eq!(
            e.render(),
            "FLANNEL_NETWORK=10.244.0.0/16\nFLANNEL_SUBNET=10.244.1.0/24\n\
             FLANNEL_IPV6_NETWORK=fd00:10:244::/56\nFLANNEL_IPV6_SUBNET=fd00:10:244:1::/64\n\
             FLANNEL_MTU=1450\nFLANNEL_IPMASQ=true\n"
        );
    }

    #[test]
    fn renders_v6_only_subnet_env() {
        let e = SubnetEnv {
            network: None,
            subnet: None,
            ipv6_network: Some("fd00:10:244::/56".into()),
            ipv6_subnet: Some("fd00:10:244:1::/64".into()),
            mtu: 1450,
            ipmasq: true,
        };
        assert_eq!(
            e.render(),
            "FLANNEL_IPV6_NETWORK=fd00:10:244::/56\nFLANNEL_IPV6_SUBNET=fd00:10:244:1::/64\nFLANNEL_MTU=1450\nFLANNEL_IPMASQ=true\n"
        );
    }
```

- [ ] **Step 2: Run the tests to verify they fail to compile**

Run: `cargo test -p flanneld subnet:: 2>&1 | tail -20`
Expected: compile error — `SubnetEnv` has no field `ipv6_network` / fields are `String` not `Option`.

- [ ] **Step 3: Change the struct and `render`**

In `crates/flanneld/src/subnet.rs`, replace the `SubnetEnv` struct (lines 9-24) with:

```rust
/// Inputs needed to render /run/flannel/subnet.env. Each family is optional; a
/// family's lines are emitted only when both its network and subnet are present.
pub struct SubnetEnv {
    pub network: Option<String>,      // v4 cluster CIDR, e.g. 10.244.0.0/16
    pub subnet: Option<String>,       // v4 node lease, e.g. 10.244.1.0/24
    pub ipv6_network: Option<String>, // v6 cluster CIDR, e.g. fd00:10:244::/56
    pub ipv6_subnet: Option<String>,  // v6 node lease, e.g. fd00:10:244:1::/64
    pub mtu: u32,
    pub ipmasq: bool,
}

impl SubnetEnv {
    pub fn render(&self) -> String {
        let mut s = String::new();
        if let (Some(network), Some(subnet)) = (&self.network, &self.subnet) {
            s.push_str(&format!("FLANNEL_NETWORK={network}\nFLANNEL_SUBNET={subnet}\n"));
        }
        if let (Some(n6), Some(s6)) = (&self.ipv6_network, &self.ipv6_subnet) {
            s.push_str(&format!("FLANNEL_IPV6_NETWORK={n6}\nFLANNEL_IPV6_SUBNET={s6}\n"));
        }
        s.push_str(&format!(
            "FLANNEL_MTU={}\nFLANNEL_IPMASQ={}\n",
            self.mtu, self.ipmasq
        ));
        s
    }
}
```

- [ ] **Step 4: Keep `main.rs` compiling**

In `crates/flanneld/src/main.rs`, replace the `SubnetEnv` construction (lines 120-125) with:

```rust
    let env = SubnetEnv {
        network: Some(nc.network.clone()),
        subnet: Some(own.pod_cidr.clone()),
        ipv6_network: None,
        ipv6_subnet: None,
        mtu,
        ipmasq: true,
    };
```

(At this point `nc.network` and `own.pod_cidr` are still `String`; Task 2/3 change those and this site again.)

- [ ] **Step 5: Run the full crate tests**

Run: `cargo test -p flanneld 2>&1 | tail -15`
Expected: PASS (all existing + 3 new subnet tests).

- [ ] **Step 6: Commit**

```bash
git add crates/flanneld/src/subnet.rs crates/flanneld/src/main.rs
git commit -m "feat(flanneld): family-optional SubnetEnv (v6 subnet.env fields)"
```

---

### Task 2: `config.rs` — NetConf dual-stack fields + validation

Add `EnableIPv4`/`EnableIPv6`/`IPv6Network`, make `Network` optional, and validate per-family. Legacy config still parses to v4-only.

**Files:**
- Modify: `crates/flanneld/src/config.rs` (the `NetConf` struct + `parse`, and its tests)
- Modify: `crates/flanneld/src/main.rs:80-85, 120-138, 354-367` (uses of `nc.network`, now `Option`)

**Interfaces:**
- Consumes: `SubnetEnv` from Task 1.
- Produces: `NetConf { network: Option<String>, enable_ipv4: bool, enable_ipv6: bool, ipv6_network: Option<String>, backend: Backend }`; `NetConf::parse(&str) -> anyhow::Result<NetConf>`.

- [ ] **Step 1: Write failing tests for the new fields + validation**

In `crates/flanneld/src/config.rs`, update `parses_vxlan_net_conf` and add validation tests inside `mod tests`:

```rust
    #[test]
    fn parses_vxlan_net_conf() {
        let nc =
            NetConf::parse(r#"{"Network":"10.244.0.0/16","Backend":{"Type":"vxlan"}}"#).unwrap();
        assert_eq!(nc.network.as_deref(), Some("10.244.0.0/16"));
        assert_eq!(nc.backend.kind, "vxlan");
        assert!(nc.enable_ipv4, "EnableIPv4 defaults true");
        assert!(!nc.enable_ipv6, "EnableIPv6 defaults false");
        assert_eq!(nc.ipv6_network, None);
    }

    #[test]
    fn parses_dual_stack_net_conf() {
        let nc = NetConf::parse(
            r#"{"Network":"10.244.0.0/16","EnableIPv6":true,"IPv6Network":"fd00:10:244::/56","Backend":{"Type":"vxlan"}}"#,
        )
        .unwrap();
        assert!(nc.enable_ipv4 && nc.enable_ipv6);
        assert_eq!(nc.ipv6_network.as_deref(), Some("fd00:10:244::/56"));
    }

    #[test]
    fn parses_v6_only_net_conf() {
        let nc = NetConf::parse(
            r#"{"EnableIPv4":false,"EnableIPv6":true,"IPv6Network":"fd00:10:244::/56","Backend":{"Type":"vxlan"}}"#,
        )
        .unwrap();
        assert!(!nc.enable_ipv4 && nc.enable_ipv6);
        assert_eq!(nc.network, None);
    }

    #[test]
    fn rejects_neither_family_enabled() {
        let err = NetConf::parse(
            r#"{"EnableIPv4":false,"EnableIPv6":false,"Backend":{"Type":"vxlan"}}"#,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("at least one"), "got {err}");
    }

    #[test]
    fn rejects_ipv6_without_ipv6network() {
        let err =
            NetConf::parse(r#"{"EnableIPv6":true,"Network":"10.244.0.0/16","Backend":{"Type":"vxlan"}}"#)
                .unwrap_err()
                .to_string();
        assert!(err.contains("IPv6Network"), "got {err}");
    }

    #[test]
    fn rejects_invalid_ipv6network() {
        assert!(NetConf::parse(
            r#"{"EnableIPv6":true,"IPv6Network":"not-a-cidr","Network":"10.244.0.0/16","Backend":{"Type":"vxlan"}}"#
        )
        .is_err());
    }

    #[test]
    fn rejects_ipv4_without_network() {
        let err = NetConf::parse(r#"{"Backend":{"Type":"vxlan"}}"#)
            .unwrap_err()
            .to_string();
        assert!(err.contains("Network"), "got {err}");
    }
```

Also update the two existing tests that read `nc.network`: in `ignores_subnet_allocator_fields`, change `assert_eq!(nc.network, "10.244.0.0/16");` to `assert_eq!(nc.network.as_deref(), Some("10.244.0.0/16"));`.

- [ ] **Step 2: Run to verify failure**

Run: `cargo test -p flanneld config:: 2>&1 | tail -20`
Expected: compile error — `NetConf` has no field `enable_ipv4`; `nc.network` is `String` not `Option`.

- [ ] **Step 3: Implement the struct + validation**

In `crates/flanneld/src/config.rs`, replace the `NetConf` struct (lines 3-9) and the `impl NetConf` block (lines 35-45) with:

```rust
#[derive(Debug, Deserialize, PartialEq)]
pub struct NetConf {
    #[serde(rename = "Network", default)]
    pub network: Option<String>,
    #[serde(rename = "EnableIPv4", default = "default_true")]
    pub enable_ipv4: bool,
    #[serde(rename = "EnableIPv6", default)]
    pub enable_ipv6: bool,
    #[serde(rename = "IPv6Network", default)]
    pub ipv6_network: Option<String>,
    #[serde(rename = "Backend")]
    pub backend: Backend,
}

fn default_true() -> bool {
    true
}
```

Replace the `impl NetConf { pub fn parse ... }` with:

```rust
impl NetConf {
    pub fn parse(s: &str) -> anyhow::Result<Self> {
        let nc: Self = serde_json::from_str(s)?;
        if !nc.enable_ipv4 && !nc.enable_ipv6 {
            anyhow::bail!("at least one of EnableIPv4/EnableIPv6 must be enabled");
        }
        // Each enabled family needs a well-formed cluster CIDR. The per-node
        // subnet still comes from the kube PodCIDR, not from these fields.
        if nc.enable_ipv4 {
            let net = nc
                .network
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("EnableIPv4 requires a Network CIDR"))?;
            net.parse::<ipnetwork::Ipv4Network>()
                .map_err(|e| anyhow::anyhow!("invalid Network CIDR '{net}': {e}"))?;
        }
        if nc.enable_ipv6 {
            let net = nc
                .ipv6_network
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("EnableIPv6 requires an IPv6Network CIDR"))?;
            net.parse::<ipnetwork::Ipv6Network>()
                .map_err(|e| anyhow::anyhow!("invalid IPv6Network CIDR '{net}': {e}"))?;
        }
        Ok(nc)
    }
}
```

- [ ] **Step 4: Fix `main.rs` uses of `nc.network`**

In `crates/flanneld/src/main.rs`:

Replace the network sanity-check (lines 80-85) with a guarded version:

```rust
    if let Some(net_str) = nc.network.as_deref() {
        if let Ok(net) = net_str.parse::<Ipv4Network>() {
            if !crate::subnet::subnet_in_network(cidr, net) {
                warn!(subnet = %own.pod_cidr, network = %net_str,
                      "node PodCIDR is not within the flannel Network");
            }
        }
    }
```

Replace the `SubnetEnv` construction's `network` field (from Task 1 Step 4) so it consumes the `Option` directly — the block becomes:

```rust
    let env = SubnetEnv {
        network: nc.network.clone(),
        subnet: Some(own.pod_cidr.clone()),
        ipv6_network: None,
        ipv6_subnet: None,
        mtu,
        ipmasq: true,
    };
```

Replace the `BootstrapState` construction (lines 132-137) with a form that unwraps the v4 network for the (still v4-only) runtime path:

```rust
    Ok(BootstrapState {
        dev_idx,
        backend,
        network: nc
            .network
            .clone()
            .unwrap_or_else(|| own.pod_cidr.clone()),
        subnet: own.pod_cidr.clone(),
    })
```

In the `mod tests` of `main.rs`, update `classify_accepts_vxlan` and `classify_accepts_host_gw` assertions from `assert_eq!(nc.network, "10.244.0.0/16");` to `assert_eq!(nc.network.as_deref(), Some("10.244.0.0/16"));`.

- [ ] **Step 5: Run the full crate tests + clippy**

Run: `cargo test -p flanneld 2>&1 | tail -15 && cargo clippy -p flanneld --all-targets -- -D warnings 2>&1 | tail -5`
Expected: tests PASS; clippy clean.

- [ ] **Step 6: Commit**

```bash
git add crates/flanneld/src/config.rs crates/flanneld/src/main.rs
git commit -m "feat(flanneld): parse EnableIPv4/EnableIPv6/IPv6Network with per-family validation"
```

---

### Task 3: `kube_mgr.rs` — dual-stack lease read/publish (v6 additive)

Read `spec.podCIDRs` (plural) classified by family, select v4+v6 InternalIPs, publish `public-ipv6`, and decode peer v6 data. This task is **additive**: `Peer.pod_cidr`/`public_ip` stay `String` (v4 required); v6 fields are new `Option`s. So the runtime v4 path (netlink/reconcile) is untouched.

**Files:**
- Modify: `crates/flanneld/src/peer.rs` (add v6 fields to `Peer`)
- Modify: `crates/flanneld/src/kube_mgr.rs` (`OwnNode`, `extract_own_node`, `classify_pod_cidrs`, `build_publish_patch`, `publish`, `node_to_peer`, tests)
- Modify: `crates/flanneld/src/main.rs:76-77, 108-118, 120-125` (populate v6 into publish + SubnetEnv)

**Interfaces:**
- Consumes: `NetConf` (Task 2), `SubnetEnv` (Task 1).
- Produces:
  - `Peer { node: String, pod_cidr: String, public_ip: String, pod_cidr_v6: Option<String>, public_ip_v6: Option<String>, vtep_mac: Option<String> }`
  - `OwnNode { pod_cidr: String, public_ip: String, pod_cidr_v6: Option<String>, public_ip_v6: Option<String> }`
  - `classify_pod_cidrs(&[String]) -> (Option<String>, Option<String>)` (v4, v6)
  - `build_publish_patch(backend: BackendType, public_ip: &str, public_ip_v6: Option<&str>, vtep_mac: Option<&str>) -> Value`
  - `KubeMgr::publish(&self, backend, public_ip: &str, public_ip_v6: Option<&str>, vtep_mac: Option<&str>)`

- [ ] **Step 1: Add v6 fields to `Peer` (with defaults in existing tests)**

In `crates/flanneld/src/peer.rs`, replace the `Peer` struct (lines 3-10) with:

```rust
/// One remote node's endpoint. v4 fields are required in this slice; v6 fields
/// are populated when the peer advertises an IPv6 lease.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub node: String,
    pub pod_cidr: String,             // 10.244.2.0/24
    pub public_ip: String,            // underlay node IP (v4)
    pub pod_cidr_v6: Option<String>,  // fd00:10:244:2::/64 (dual-stack peers)
    pub public_ip_v6: Option<String>, // underlay node IP (v6)
    pub vtep_mac: Option<String>,     // flannel.1 MAC (vxlan only; None for host-gw)
}
```

In `peer.rs`'s `mod tests`, update the `peer()` helper to set the new fields:

```rust
    fn peer(node: &str, mac: &str) -> Peer {
        Peer {
            node: node.into(),
            pod_cidr: "10.244.2.0/24".into(),
            public_ip: "172.18.0.3".into(),
            pod_cidr_v6: None,
            public_ip_v6: None,
            vtep_mac: Some(mac.into()),
        }
    }
```

- [ ] **Step 2: Run to verify the rest of the crate fails to compile**

Run: `cargo build -p flanneld 2>&1 | tail -20`
Expected: errors in `kube_mgr.rs` (`node_to_peer` constructs `Peer` without the new fields).

- [ ] **Step 3: Write failing tests for classification + dual-stack decode/publish**

In `crates/flanneld/src/kube_mgr.rs`'s `mod tests`, add a dual-stack node builder and tests:

```rust
    // Build a Node with plural podCIDRs and InternalIP addresses.
    fn node_dual(
        name: &str,
        pod_cidrs: Vec<&str>,
        addresses: Vec<(&str, &str)>,
        annotations: Vec<(String, String)>,
    ) -> Node {
        let ann: BTreeMap<String, String> = annotations.into_iter().collect();
        Node {
            metadata: ObjectMeta {
                name: Some(name.to_string()),
                annotations: if ann.is_empty() { None } else { Some(ann) },
                ..Default::default()
            },
            spec: Some(NodeSpec {
                pod_cidrs: Some(pod_cidrs.into_iter().map(String::from).collect()),
                ..Default::default()
            }),
            status: Some(NodeStatus {
                addresses: Some(
                    addresses
                        .into_iter()
                        .map(|(t, a)| NodeAddress { type_: t.into(), address: a.into() })
                        .collect(),
                ),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn classify_pod_cidrs_splits_families() {
        let (v4, v6) = classify_pod_cidrs(&[
            "10.244.1.0/24".to_string(),
            "fd00:10:244:1::/64".to_string(),
        ]);
        assert_eq!(v4.as_deref(), Some("10.244.1.0/24"));
        assert_eq!(v6.as_deref(), Some("fd00:10:244:1::/64"));
    }

    #[test]
    fn classify_pod_cidrs_v4_only() {
        let (v4, v6) = classify_pod_cidrs(&["10.244.1.0/24".to_string()]);
        assert_eq!(v4.as_deref(), Some("10.244.1.0/24"));
        assert_eq!(v6, None);
    }

    #[test]
    fn extract_own_node_reads_dual_podcidrs_and_ips() {
        let n = node_dual(
            "self",
            vec!["10.244.1.0/24", "fd00:10:244:1::/64"],
            vec![("InternalIP", "172.18.0.2"), ("InternalIP", "fd00:cafe::2")],
            vec![],
        );
        let own = extract_own_node(&n).unwrap();
        assert_eq!(own.pod_cidr, "10.244.1.0/24");
        assert_eq!(own.public_ip, "172.18.0.2");
        assert_eq!(own.pod_cidr_v6.as_deref(), Some("fd00:10:244:1::/64"));
        assert_eq!(own.public_ip_v6.as_deref(), Some("fd00:cafe::2"));
    }

    #[test]
    fn publish_patch_dual_stack_adds_public_ipv6() {
        let p = build_publish_patch(
            BackendType::Vxlan,
            "172.18.0.2",
            Some("fd00:cafe::2"),
            Some("ae:11:22:33:44:55"),
        );
        let ann = &p["metadata"]["annotations"];
        assert_eq!(
            ann.get(annotation::key("public-ipv6").as_str()).and_then(|v| v.as_str()),
            Some("fd00:cafe::2")
        );
        assert_eq!(ann.as_object().map(|m| m.len()), Some(5));
    }

    #[test]
    fn node_to_peer_decodes_dual_stack_peer() {
        let ann = vec![
            (annotation::key("backend-data"), r#"{"VtepMAC":"ae:11:22:33:44:55"}"#.to_string()),
            (annotation::key("public-ip"), "172.18.0.3".to_string()),
            (annotation::key("public-ipv6"), "fd00:cafe::3".to_string()),
        ];
        let n = node_dual("n2", vec!["10.244.2.0/24", "fd00:10:244:2::/64"], vec![], ann);
        let p = node_to_peer(&n, BackendType::Vxlan).expect("peer");
        assert_eq!(p.pod_cidr, "10.244.2.0/24");
        assert_eq!(p.pod_cidr_v6.as_deref(), Some("fd00:10:244:2::/64"));
        assert_eq!(p.public_ip_v6.as_deref(), Some("fd00:cafe::3"));
    }
```

Update the existing `publish_patch_*` tests to pass the new `public_ip_v6` arg as `None`: change `build_publish_patch(BackendType::Vxlan, "172.18.0.2", Some("ae:11:22:33:44:55"))` to `build_publish_patch(BackendType::Vxlan, "172.18.0.2", None, Some("ae:11:22:33:44:55"))`, and the host-gw one to `build_publish_patch(BackendType::HostGw, "172.18.0.2", None, None)`. Their count assertions (`Some(4)`, `Some(3)`) stay correct (no `public-ipv6` when `None`).

- [ ] **Step 4: Run to verify failure**

Run: `cargo test -p flanneld kube_mgr:: 2>&1 | tail -20`
Expected: compile errors (`classify_pod_cidrs` undefined; `OwnNode`/`build_publish_patch` signatures).

- [ ] **Step 5: Implement `OwnNode`, `classify_pod_cidrs`, `extract_own_node`**

In `crates/flanneld/src/kube_mgr.rs`, replace the `OwnNode` struct (lines 18-22) with:

```rust
#[derive(Debug)]
pub struct OwnNode {
    pub pod_cidr: String,
    pub public_ip: String,
    pub pod_cidr_v6: Option<String>,
    pub public_ip_v6: Option<String>,
}
```

Add this helper (place it above `extract_own_node`):

```rust
/// Split a node's PodCIDRs into (ipv4, ipv6) by parsing each entry. Unparseable
/// entries are ignored; the first of each family wins.
fn classify_pod_cidrs(cidrs: &[String]) -> (Option<String>, Option<String>) {
    let mut v4 = None;
    let mut v6 = None;
    for c in cidrs {
        match c.parse::<ipnetwork::IpNetwork>() {
            Ok(ipnetwork::IpNetwork::V4(_)) if v4.is_none() => v4 = Some(c.clone()),
            Ok(ipnetwork::IpNetwork::V6(_)) if v6.is_none() => v6 = Some(c.clone()),
            _ => {}
        }
    }
    (v4, v6)
}
```

Replace `extract_own_node` (lines 66-83) with:

```rust
/// Extract this node's lease inputs: PodCIDR(s) from spec (plural podCIDRs
/// preferred, singular podCIDR as legacy fallback) and the InternalIP(s) from
/// status, split by family. A v4 PodCIDR + v4 InternalIP are required in this
/// slice; v6 values are optional.
fn extract_own_node(n: &Node) -> Result<OwnNode> {
    let spec = n.spec.as_ref();
    let (v4_cidr, pod_cidr_v6) = match spec.and_then(|s| s.pod_cidrs.as_ref()) {
        Some(list) if !list.is_empty() => classify_pod_cidrs(list),
        _ => (spec.and_then(|s| s.pod_cidr.clone()), None),
    };
    let pod_cidr = v4_cidr.context("node has no IPv4 PodCIDR")?;

    let internal: Vec<String> = n
        .status
        .as_ref()
        .and_then(|s| s.addresses.as_ref())
        .map(|a| {
            a.iter()
                .filter(|x| x.type_ == "InternalIP")
                .map(|x| x.address.clone())
                .collect()
        })
        .unwrap_or_default();
    let public_ip = internal
        .iter()
        .find(|a| a.parse::<std::net::Ipv4Addr>().is_ok())
        .cloned()
        .context("node has no IPv4 InternalIP")?;
    let public_ip_v6 = internal
        .iter()
        .find(|a| a.parse::<std::net::Ipv6Addr>().is_ok())
        .cloned();

    Ok(OwnNode {
        pod_cidr,
        public_ip,
        pod_cidr_v6,
        public_ip_v6,
    })
}
```

- [ ] **Step 6: Implement `build_publish_patch` + `publish` signature**

Replace `build_publish_patch` (lines 88-114) with:

```rust
fn build_publish_patch(
    backend: BackendType,
    public_ip: &str,
    public_ip_v6: Option<&str>,
    vtep_mac: Option<&str>,
) -> Value {
    let backend_type = match backend {
        BackendType::Vxlan => "vxlan",
        BackendType::HostGw => "host-gw",
    };

    let mut annotations = Map::new();
    annotations.insert(annotation::key("backend-type"), Value::from(backend_type));
    if let Some(mac) = vtep_mac {
        let backend_data = BackendData {
            vtep_mac: mac.into(),
        }
        .to_json();
        annotations.insert(annotation::key("backend-data"), Value::from(backend_data));
    }
    annotations.insert(annotation::key("public-ip"), Value::from(public_ip));
    if let Some(ip6) = public_ip_v6 {
        annotations.insert(annotation::key("public-ipv6"), Value::from(ip6));
    }
    annotations.insert(
        annotation::key("kube-subnet-manager-managed"),
        Value::from("true"),
    );

    json!({
        "apiVersion": "v1",
        "kind": "Node",
        "metadata": { "annotations": Value::Object(annotations) }
    })
}
```

Update the `publish` method (lines 39-56): change its signature to
`pub async fn publish(&self, backend: BackendType, public_ip: &str, public_ip_v6: Option<&str>, vtep_mac: Option<&str>) -> Result<()>` and pass `public_ip_v6` through to `build_publish_patch(backend, public_ip, public_ip_v6, vtep_mac)`.

- [ ] **Step 7: Implement `node_to_peer` dual decode**

Replace `node_to_peer` (lines 139-156) with:

```rust
fn node_to_peer(n: &Node, backend: BackendType) -> Option<Peer> {
    let ann = n.metadata.annotations.as_ref()?;
    let public_ip = ann.get(&annotation::key("public-ip"))?.clone();
    let spec = n.spec.as_ref()?;
    let (v4_cidr, pod_cidr_v6) = match spec.pod_cidrs.as_ref() {
        Some(list) if !list.is_empty() => classify_pod_cidrs(list),
        _ => (spec.pod_cidr.clone(), None),
    };
    let pod_cidr = v4_cidr?;
    let public_ip_v6 = ann.get(&annotation::key("public-ipv6")).cloned();
    let vtep_mac = match backend {
        BackendType::Vxlan => {
            let bd = ann.get(&annotation::key("backend-data"))?;
            Some(BackendData::from_json(bd).ok()?.vtep_mac)
        }
        BackendType::HostGw => None,
    };
    Some(Peer {
        node: n.metadata.name.clone()?,
        pod_cidr,
        public_ip,
        pod_cidr_v6,
        public_ip_v6,
        vtep_mac,
    })
}
```

- [ ] **Step 8: Populate v6 into `main.rs` publish + SubnetEnv**

In `crates/flanneld/src/main.rs`, update the vxlan/host-gw publish calls (lines 109, 115) to pass the node's v6 public IP:

```rust
            mgr.publish(backend, &own.public_ip, own.public_ip_v6.as_deref(), Some(&mac)).await?;
```
```rust
            mgr.publish(backend, &own.public_ip, own.public_ip_v6.as_deref(), None).await?;
```

Update the `SubnetEnv` construction to advertise the v6 lease when present:

```rust
    let env = SubnetEnv {
        network: nc.network.clone(),
        subnet: Some(own.pod_cidr.clone()),
        ipv6_network: nc.ipv6_network.clone(),
        ipv6_subnet: own.pod_cidr_v6.clone(),
        mtu,
        ipmasq: true,
    };
```

- [ ] **Step 9: Run the crate tests + clippy**

Run: `cargo test -p flanneld 2>&1 | tail -15 && cargo clippy -p flanneld --all-targets -- -D warnings 2>&1 | tail -5`
Expected: tests PASS (existing v4 tests unchanged in behavior + new dual tests); clippy clean.

- [ ] **Step 10: Commit**

```bash
git add crates/flanneld/src/peer.rs crates/flanneld/src/kube_mgr.rs crates/flanneld/src/main.rs
git commit -m "feat(flanneld): read spec.podCIDRs + publish/decode public-ipv6 (dual-stack lease)"
```

---

### Task 4: v6-only enablement — flip v4 fields to `Option`

Make the v4 lease fields optional so a v6-only cluster is representable, guard the runtime v4 path, and reject v6-only at bootstrap with a clear `Fatal` (runtime v6 lands in slice 4).

**Files:**
- Modify: `crates/flanneld/src/peer.rs` (`Peer.pod_cidr`/`public_ip` → `Option`)
- Modify: `crates/flanneld/src/kube_mgr.rs` (`OwnNode`, `extract_own_node`, `node_to_peer` allow v6-only)
- Modify: `crates/flanneld/src/netlink.rs` (Option-unwrap the v4 fields in the 5 peer functions)
- Modify: `crates/flanneld/src/main.rs` (reconcile guard, bootstrap v4-guard + v6-only `Fatal`)

**Interfaces:**
- Consumes: everything from Tasks 1-3.
- Produces:
  - `Peer { node, pod_cidr: Option<String>, public_ip: Option<String>, pod_cidr_v6: Option<String>, public_ip_v6: Option<String>, vtep_mac: Option<String> }`
  - `OwnNode { pod_cidr: Option<String>, public_ip: Option<String>, pod_cidr_v6: Option<String>, public_ip_v6: Option<String> }`
  - `Fatal::IPv6OnlyUnsupported` variant.

- [ ] **Step 1: Write the failing v6-only tests**

In `crates/flanneld/src/kube_mgr.rs`'s `mod tests`, add:

```rust
    #[test]
    fn extract_own_node_v6_only() {
        let n = node_dual(
            "self",
            vec!["fd00:10:244:1::/64"],
            vec![("InternalIP", "fd00:cafe::2")],
            vec![],
        );
        let own = extract_own_node(&n).unwrap();
        assert_eq!(own.pod_cidr, None);
        assert_eq!(own.public_ip, None);
        assert_eq!(own.pod_cidr_v6.as_deref(), Some("fd00:10:244:1::/64"));
        assert_eq!(own.public_ip_v6.as_deref(), Some("fd00:cafe::2"));
    }

    #[test]
    fn extract_own_node_errors_with_no_podcidr_any_family() {
        let n = node_dual("self", vec![], vec![("InternalIP", "172.18.0.2")], vec![]);
        let err = extract_own_node(&n).unwrap_err().to_string();
        assert!(err.contains("PodCIDR"), "got {err}");
    }

    #[test]
    fn node_to_peer_v6_only_decodes() {
        let ann = vec![(annotation::key("public-ipv6"), "fd00:cafe::3".to_string())];
        let n = node_dual("n2", vec!["fd00:10:244:2::/64"], vec![], ann);
        let p = node_to_peer(&n, BackendType::HostGw).expect("peer");
        assert_eq!(p.pod_cidr, None);
        assert_eq!(p.public_ip, None);
        assert_eq!(p.pod_cidr_v6.as_deref(), Some("fd00:10:244:2::/64"));
        assert_eq!(p.public_ip_v6.as_deref(), Some("fd00:cafe::3"));
    }
```

Update the existing v4 `extract_own_node_*`/`node_to_peer_*` tests that read `own.pod_cidr`/`p.pod_cidr`/`p.public_ip` as `String` to expect `Option` (e.g. `assert_eq!(own.pod_cidr.as_deref(), Some("10.244.1.0/24"));`, `assert_eq!(p.public_ip.as_deref(), Some("172.18.0.3"));`). The `extract_own_node_errors_without_podcidr` test now expects the "PodCIDR" message from the any-family check; `extract_own_node_errors_without_internal_ip` expects an "InternalIP" message (see Step 3). In `peer.rs`, update the `peer()` helper's `pod_cidr`/`public_ip` to `Some(...)`, and `replaces_on_public_ip_change` to set `old.public_ip = Some("172.18.0.3".into());` / `new.public_ip = Some("172.18.0.9".into());`.

- [ ] **Step 2: Run to verify failure**

Run: `cargo build -p flanneld 2>&1 | tail -20`
Expected: type errors — `Peer`/`OwnNode` fields still `String`.

- [ ] **Step 3: Flip the types and decode logic**

In `crates/flanneld/src/peer.rs`, change `Peer.pod_cidr` and `public_ip` to `Option<String>`:

```rust
    pub pod_cidr: Option<String>,     // v4 lease (None on v6-only clusters)
    pub public_ip: Option<String>,    // underlay v4 IP (None on v6-only clusters)
```

In `crates/flanneld/src/kube_mgr.rs`, change `OwnNode.pod_cidr`/`public_ip` to `Option<String>`. Rewrite the tail of `extract_own_node` so neither v4 field is required, but at least one family must have a PodCIDR and at least one an InternalIP:

```rust
    let (pod_cidr, pod_cidr_v6) = match spec.and_then(|s| s.pod_cidrs.as_ref()) {
        Some(list) if !list.is_empty() => classify_pod_cidrs(list),
        _ => (spec.and_then(|s| s.pod_cidr.clone()), None),
    };
    if pod_cidr.is_none() && pod_cidr_v6.is_none() {
        anyhow::bail!("node has no PodCIDR");
    }
    // ... internal IPs as before ...
    let public_ip = internal.iter().find(|a| a.parse::<std::net::Ipv4Addr>().is_ok()).cloned();
    let public_ip_v6 = internal.iter().find(|a| a.parse::<std::net::Ipv6Addr>().is_ok()).cloned();
    if public_ip.is_none() && public_ip_v6.is_none() {
        anyhow::bail!("node has no InternalIP");
    }
    Ok(OwnNode { pod_cidr, public_ip, pod_cidr_v6, public_ip_v6 })
```

In `node_to_peer`, make the v4 side optional and require at least one family. Replace the `public_ip`/`pod_cidr` binding logic with:

```rust
    let ann = n.metadata.annotations.as_ref()?;
    let spec = n.spec.as_ref()?;
    let (pod_cidr, pod_cidr_v6) = match spec.pod_cidrs.as_ref() {
        Some(list) if !list.is_empty() => classify_pod_cidrs(list),
        _ => (spec.pod_cidr.clone(), None),
    };
    let public_ip = ann.get(&annotation::key("public-ip")).cloned();
    let public_ip_v6 = ann.get(&annotation::key("public-ipv6")).cloned();
    // A usable peer has complete data for at least one family.
    let v4_ok = pod_cidr.is_some() && public_ip.is_some();
    let v6_ok = pod_cidr_v6.is_some() && public_ip_v6.is_some();
    if !v4_ok && !v6_ok {
        return None;
    }
```

Keep the vxlan `vtep_mac` decode as-is, then construct `Peer { node, pod_cidr, public_ip, pod_cidr_v6, public_ip_v6, vtep_mac }`.

Note: the existing vxlan tests still pass a v4 peer with `backend-data`; they remain valid. The `node_to_peer_v6_only_decodes` test uses host-gw (no VtepMAC required).

- [ ] **Step 4: Option-unwrap the v4 fields in `netlink.rs`**

In `crates/flanneld/src/netlink.rs`, each of the 5 peer functions reads `peer.pod_cidr`/`peer.public_ip` via `.parse()`. Replace those reads with an Option-unwrap that errors if the v4 family is absent (safe: `main.rs` only calls these for peers with a v4 lease). Specifically:

- `add_route` (line 171): `let net: Ipv4Network = peer.pod_cidr.as_deref().context("peer has no IPv4 CIDR")?.parse().context("parse peer cidr")?;`
- `add_host_gw_route` (lines 200-201):
  ```rust
  let net: Ipv4Network = peer.pod_cidr.as_deref().context("peer has no IPv4 CIDR")?.parse().context("parse peer cidr")?;
  let gw: Ipv4Addr = peer.public_ip.as_deref().context("peer has no IPv4 IP")?.parse().context("parse peer node IP")?;
  ```
- `del_host_gw_route` (line 224): same `pod_cidr` unwrap as `add_route`.
- `add_peer_l2` (lines 254, 256): `let cidr: Ipv4Network = peer.pod_cidr.as_deref().context("peer has no IPv4 CIDR")?.parse()?;` and `let public: Ipv4Addr = peer.public_ip.as_deref().context("peer has no IPv4 IP")?.parse()?;`. In the warn on line 279, replace `peer.public_ip` with `peer.public_ip.as_deref().unwrap_or("?")`.
- `del_peer` (line 289): same `pod_cidr` unwrap as `add_route`.

`peer.vtep_mac` usages are unchanged (already `Option`).

- [ ] **Step 5: Guard the runtime in `main.rs`**

Add a `Fatal` variant (in the `enum Fatal` block, lines 33-39):

```rust
    #[error("IPv6-only runtime is not yet supported (pending the backend slice)")]
    IPv6OnlyUnsupported,
```

In `try_bootstrap`, right after `let (nc, backend) = classify_net_conf(&raw)?;`, add:

```rust
    // v6-only clusters parse and render subnet.env, but the device/route path is
    // still IPv4-only until the backend slice. Fail fast rather than half-configure.
    if !nc.enable_ipv4 {
        return Err(Fatal::IPv6OnlyUnsupported.into());
    }
```

Because `own.pod_cidr`/`own.public_ip` are now `Option`, replace the two bindings (lines 76-77) with unwraps guarded by the `enable_ipv4` check above (v4 is guaranteed present here):

```rust
    let own_public_ip = own.public_ip.clone().context("node has no IPv4 InternalIP")?;
    let own_pod_cidr = own.pod_cidr.clone().context("node has no IPv4 PodCIDR")?;
    let local: Ipv4Addr = own_public_ip.parse().context("parse node IP")?;
    let cidr: Ipv4Network = own_pod_cidr.parse().context("parse own PodCIDR")?;
```

Then replace the later uses of `own.public_ip`/`own.pod_cidr` in `try_bootstrap` with the locals `own_public_ip`/`own_pod_cidr` (the warn on line 82, the publish calls, the `SubnetEnv.subnet`, and the `BootstrapState` construction). The `SubnetEnv` becomes:

```rust
    let env = SubnetEnv {
        network: nc.network.clone(),
        subnet: Some(own_pod_cidr.clone()),
        ipv6_network: nc.ipv6_network.clone(),
        ipv6_subnet: own.pod_cidr_v6.clone(),
        mtu,
        ipmasq: true,
    };
```

and `BootstrapState { ... network: nc.network.clone().unwrap_or_else(|| own_pod_cidr.clone()), subnet: own_pod_cidr.clone() }`.

In `reconcile_from_store`, the `info!` on line 204 logs `cidr = %p.pod_cidr` — change to `cidr = ?p.pod_cidr` (Option is not `Display`).

Add a `Fatal` test in `main.rs`'s `mod tests`:

```rust
    #[test]
    fn classify_still_accepts_dual_stack() {
        let raw = r#"{"Network":"10.244.0.0/16","EnableIPv6":true,"IPv6Network":"fd00:10:244::/56","Backend":{"Type":"vxlan"}}"#;
        let (nc, backend) = classify_net_conf(raw).unwrap();
        assert!(nc.enable_ipv6);
        assert_eq!(backend, BackendType::Vxlan);
    }
```

- [ ] **Step 6: Run the full local gate**

Run:
```bash
cargo fmt --all -- --check && \
cargo clippy --workspace --all-targets -- -D warnings 2>&1 | tail -5 && \
cargo test --workspace --locked 2>&1 | tail -15
```
Expected: fmt clean, clippy clean, all tests PASS.

- [ ] **Step 7: Commit**

```bash
git add crates/flanneld/src/peer.rs crates/flanneld/src/kube_mgr.rs crates/flanneld/src/netlink.rs crates/flanneld/src/main.rs
git commit -m "feat(flanneld): family-optional lease (v6-only representable; runtime deferred)"
```

---

## Final verification (after all tasks)

- [ ] `cargo fmt --all -- --check` — clean.
- [ ] `cargo clippy --workspace --all-targets -- -D warnings` — clean.
- [ ] `cargo test --workspace --locked` — all pass, including: config defaults + validation branches; `classify_pod_cidrs`; `extract_own_node` v4/dual/v6-only + error paths; `subnet.env` v4-only/dual/v6-only; publish/decode `public-ipv6`; `node_to_peer` family completeness.
- [ ] **Backward-compat spot check:** the v4-only `subnet.env` render test (`renders_v4_only_subnet_env_identically_to_today`) matches today's exact string, and `parses_vxlan_net_conf` shows legacy config → `enable_ipv4=true, enable_ipv6=false`.
- [ ] **No v4 regression at runtime:** build the image and run the kind smoke matrix locally — `docker build -t flannel-rs:dev . && bash tests/smoke/run.sh flannel-rs && bash tests/smoke/run.sh flannel-rs-hostgw` — both `SMOKE PASSED`. (These exercise the guarded v4 bootstrap/reconcile path.)
- [ ] `git diff --stat main` touches only `crates/flanneld/src/{config,subnet,peer,kube_mgr,netlink,main}.rs` and `docs/` — no `deploy/`, `tests/`, or CNI-crate changes.
