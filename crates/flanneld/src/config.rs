use serde::Deserialize;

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

#[derive(Debug, Deserialize, PartialEq)]
pub struct Backend {
    #[serde(rename = "Type")]
    pub kind: String,
}

/// The flannel backend selected by `Backend.Type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendType {
    Vxlan,
    HostGw,
}

impl BackendType {
    /// Parse the `Backend.Type` string; unknown types are rejected (None).
    pub fn parse(kind: &str) -> Option<Self> {
        match kind {
            "vxlan" => Some(BackendType::Vxlan),
            "host-gw" => Some(BackendType::HostGw),
            _ => None,
        }
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;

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
        let err =
            NetConf::parse(r#"{"EnableIPv4":false,"EnableIPv6":false,"Backend":{"Type":"vxlan"}}"#)
                .unwrap_err()
                .to_string();
        assert!(err.contains("at least one"), "got {err}");
    }

    #[test]
    fn rejects_ipv6_without_ipv6network() {
        let err = NetConf::parse(
            r#"{"EnableIPv6":true,"Network":"10.244.0.0/16","Backend":{"Type":"vxlan"}}"#,
        )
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

    // parity: flannel pkg/subnet/config_test.go — flannel-rs only honours
    // Network + Backend.Type (per-node subnet comes from kube PodCIDR).
    #[test]
    fn rejects_invalid_network_cidr() {
        assert!(NetConf::parse(r#"{"Network":"not-a-cidr","Backend":{"Type":"vxlan"}}"#).is_err());
        assert!(
            NetConf::parse(r#"{"Network":"10.244.0.0/33","Backend":{"Type":"vxlan"}}"#).is_err()
        );
    }

    #[test]
    fn rejects_missing_backend_or_type() {
        assert!(NetConf::parse(r#"{"Network":"10.244.0.0/16"}"#).is_err());
        assert!(NetConf::parse(r#"{"Network":"10.244.0.0/16","Backend":{}}"#).is_err());
    }

    #[test]
    fn backend_type_parses_known_rejects_unknown() {
        assert_eq!(BackendType::parse("vxlan"), Some(BackendType::Vxlan));
        assert_eq!(BackendType::parse("host-gw"), Some(BackendType::HostGw));
        assert_eq!(BackendType::parse("udp"), None);
        assert_eq!(BackendType::parse(""), None);
    }

    // Divergence test: flannel's SubnetLen/SubnetMin/SubnetMax drive its etcd-mode
    // allocator. flannel-rs ignores them (subnet = kube PodCIDR); they must parse
    // without error and not affect the result.
    #[test]
    fn ignores_subnet_allocator_fields() {
        let nc = NetConf::parse(
            r#"{"Network":"10.244.0.0/16","Backend":{"Type":"vxlan"},"SubnetLen":28,"SubnetMin":"10.244.5.0","SubnetMax":"10.244.8.0"}"#,
        )
        .unwrap();
        assert_eq!(nc.network.as_deref(), Some("10.244.0.0/16"));
        assert_eq!(nc.backend.kind, "vxlan");
    }
}
