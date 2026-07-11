use cni::result::CniResult;
use ipnetwork::IpNetwork;
use std::net::IpAddr;

/// Linux IFNAMSIZ allows at most 15 usable characters in an interface name.
const IFNAME_MAX: usize = 15;

/// Sanitized alphanumeric run of the container id (no length cap applied).
fn sanitized_id(container_id: &str) -> String {
    container_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

/// Deterministic host-side veth name from the container id, within the 15-char
/// IFNAMSIZ limit. Format: "veth" + first 11 alphanumeric chars of the id.
pub fn host_veth_name(container_id: &str) -> String {
    let id: String = sanitized_id(container_id).chars().take(11).collect();
    format!("veth{id}")
}

/// Deterministic temporary name for the container end of the veth pair while it
/// still lives in the host ns (before it is moved + renamed to eth0). MUST stay
/// within IFNAMSIZ: the "vethc" prefix is 5 chars, leaving room for 10 id chars
/// (15 total). A 16-char name makes the kernel reject veth creation with ERANGE.
pub fn temp_cont_name(container_id: &str) -> String {
    let id: String = sanitized_id(container_id)
        .chars()
        .take(IFNAME_MAX - 5)
        .collect();
    format!("vethc{id}")
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_veth_name_is_bounded_and_deterministic() {
        let n = host_veth_name("ec5a938858dce08f4179b48658de7bbd");
        assert!(n.len() <= 15, "len {}", n.len());
        assert_eq!(n, host_veth_name("ec5a938858dce08f4179b48658de7bbd"));
        assert!(n.starts_with("veth"));
    }

    #[test]
    fn temp_cont_name_is_within_ifnamsize() {
        // 64-hex container id (realistic) must not exceed IFNAMSIZ (15 chars);
        // a 16-char name makes the kernel reject veth creation with ERANGE.
        let n = temp_cont_name("ec5a938858dce08f4179b48658de7bbd9d9d9d9d9d9d9d9d");
        assert!(n.len() <= 15, "len {} name {}", n.len(), n);
        assert!(n.starts_with("vethc"));
        assert_eq!(
            n,
            temp_cont_name("ec5a938858dce08f4179b48658de7bbd9d9d9d9d9d9d9d9d")
        );
    }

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
}
