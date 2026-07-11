use ipnetwork::Ipv4Network;

/// True if `subnet` lies entirely within `network` (both IPv4 CIDRs): both its
/// network and broadcast addresses are inside `network`.
pub fn subnet_in_network(subnet: Ipv4Network, network: Ipv4Network) -> bool {
    network.contains(subnet.network()) && network.contains(subnet.broadcast())
}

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
            s.push_str(&format!(
                "FLANNEL_NETWORK={network}\nFLANNEL_SUBNET={subnet}\n"
            ));
        }
        if let (Some(n6), Some(s6)) = (&self.ipv6_network, &self.ipv6_subnet) {
            s.push_str(&format!(
                "FLANNEL_IPV6_NETWORK={n6}\nFLANNEL_IPV6_SUBNET={s6}\n"
            ));
        }
        s.push_str(&format!(
            "FLANNEL_MTU={}\nFLANNEL_IPMASQ={}\n",
            self.mtu, self.ipmasq
        ));
        s
    }
}

/// VXLAN overhead is 50 bytes.
pub fn vxlan_mtu(link_mtu: u32) -> u32 {
    link_mtu.saturating_sub(50)
}

/// host-gw routes directly with no encapsulation, so pods get the full link MTU.
pub fn host_gw_mtu(link_mtu: u32) -> u32 {
    link_mtu
}

#[cfg(test)]
mod tests {
    use super::*;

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

    // parity: upstream host-gw advertises the full extIface MTU (no overhead).
    #[test]
    fn host_gw_mtu_is_full_link_mtu() {
        assert_eq!(host_gw_mtu(1500), 1500);
        assert_eq!(host_gw_mtu(9000), 9000);
        assert_eq!(host_gw_mtu(1450), vxlan_mtu(1500));
    }

    #[test]
    fn vxlan_mtu_subtracts_overhead() {
        assert_eq!(vxlan_mtu(1500), 1450);
    }

    #[test]
    fn vxlan_mtu_saturates_without_underflow() {
        assert_eq!(vxlan_mtu(40), 0);
    }

    // parity: flannel pkg/ip ipnet_test.go (IP4Net.Contains intent) — the node
    // lease (FLANNEL_SUBNET) must sit inside the cluster CIDR (FLANNEL_NETWORK).
    #[test]
    fn subnet_within_network_is_contained() {
        let net: ipnetwork::Ipv4Network = "10.244.0.0/16".parse().unwrap();
        let sub: ipnetwork::Ipv4Network = "10.244.1.0/24".parse().unwrap();
        assert!(subnet_in_network(sub, net));
    }

    #[test]
    fn subnet_outside_network_is_not_contained() {
        let net: ipnetwork::Ipv4Network = "10.244.0.0/16".parse().unwrap();
        let sub: ipnetwork::Ipv4Network = "10.245.1.0/24".parse().unwrap();
        assert!(!subnet_in_network(sub, net));
    }

    #[test]
    fn supernet_is_not_contained_in_subnet() {
        // A /16 cannot fit inside a /24 — its broadcast falls outside.
        let small: ipnetwork::Ipv4Network = "10.244.1.0/24".parse().unwrap();
        let big: ipnetwork::Ipv4Network = "10.244.0.0/16".parse().unwrap();
        assert!(!subnet_in_network(big, small));
    }

    #[test]
    fn equal_network_is_contained() {
        // "entirely within" is inclusive: a CIDR contains itself.
        let n: ipnetwork::Ipv4Network = "10.244.0.0/16".parse().unwrap();
        assert!(subnet_in_network(n, n));
    }
}
