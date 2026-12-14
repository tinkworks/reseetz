//! Tunnel allowlist rules: one rule per line, then every check against a target taken from the
//! input. No input panics.
#![no_main]

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use libfuzzer_sys::fuzz_target;
use reseetz_tunnel::Allowlist;

fuzz_target!(|input: &str| {
    let lines: Vec<&str> = input.lines().collect();
    let Ok(list) = Allowlist::parse(&lines) else { return };
    // A target from the input's length, so the same rules see names, v4 and v6 addresses.
    let n = u32::try_from(input.len()).unwrap_or(u32::MAX);
    let port = u16::try_from(n % 65_536).unwrap_or(0);
    let host = lines.last().copied().unwrap_or_default();
    let _ = list.allows_name(host, port);
    let v4 = SocketAddr::new(IpAddr::V4(Ipv4Addr::from(n)), port);
    let v6 = SocketAddr::new(IpAddr::V6(Ipv6Addr::from(u128::from(n))), port);
    let mapped = SocketAddr::new(IpAddr::V6(Ipv4Addr::from(n).to_ipv6_mapped()), port);
    for addr in [v4, v6, mapped] {
        let _ = list.allows_addr(addr);
    }
    let _ = list.filter(host, port, vec![v4, v6, mapped]);
});
