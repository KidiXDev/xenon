use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

pub fn is_local_peer(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_local_v4(ip),
        IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
            Some(v4) => is_local_v4(v4),
            None => is_local_v6(ip),
        },
    }
}

fn is_local_v4(ip: Ipv4Addr) -> bool {
    // CGNAT (100.64/10) is shared with other ISP customers, so it is not local.
    ip.is_private() || ip.is_link_local() || ip.is_loopback()
}

fn is_local_v6(ip: Ipv6Addr) -> bool {
    let first = ip.segments()[0];
    ip.is_loopback()
        || (first & 0xfe00) == 0xfc00 // unique local fc00::/7
        || (first & 0xffc0) == 0xfe80 // link local fe80::/10
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(text: &str) -> bool {
        is_local_peer(text.parse().unwrap())
    }

    #[test]
    fn allows_lan_and_loopback() {
        for address in [
            "192.168.1.20",
            "10.0.0.5",
            "172.16.4.1",
            "172.31.255.255",
            "169.254.10.1",
            "127.0.0.1",
            "::1",
            "fe80::1",
            "fd12:3456::1",
            "::ffff:192.168.0.2",
        ] {
            assert!(local(address), "{address}");
        }
    }

    #[test]
    fn refuses_internet() {
        for address in [
            "8.8.8.8",
            "172.32.0.1",
            "100.64.0.1",
            "203.0.113.9",
            "2001:4860::8888",
            "::ffff:8.8.8.8",
            "0.0.0.0",
        ] {
            assert!(!local(address), "{address}");
        }
    }
}
