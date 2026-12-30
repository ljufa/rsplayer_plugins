//! Which networks the renderer is on.

use std::net::{IpAddr, Ipv4Addr};

/// Addresses of a home network (and of overlay networks such as Tailscale,
/// 100.64.0.0/10). The renderer serves nobody else.
pub fn is_local(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    ip.is_private() || ip.is_loopback() || ip.is_link_local() || (a == 100 && (64..128).contains(&b))
}

/// The addresses to announce: all networks, or only `wanted`.
pub fn addresses(wanted: Option<Ipv4Addr>) -> Vec<Ipv4Addr> {
    let mut all: Vec<Ipv4Addr> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| !i.is_loopback())
        .filter_map(|i| match i.ip() {
            IpAddr::V4(ip) => Some(ip),
            IpAddr::V6(_) => None,
        })
        .filter(|ip| is_local(*ip) && wanted.is_none_or(|w| w == *ip))
        .collect();
    all.sort_unstable();
    all.dedup();
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_addresses() {
        for ip in ["192.168.1.1", "10.1.1.1", "172.16.0.1", "127.0.0.1", "169.254.1.1", "100.100.1.1"] {
            assert!(is_local(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["8.8.8.8", "172.32.0.1", "100.1.1.1"] {
            assert!(!is_local(ip.parse().unwrap()), "{ip}");
        }
    }
}
