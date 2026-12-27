/* address.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

//! Which IP addresses a process that connects on behalf of a plugin may
//! reach: only globally routable ones ([`is_public_address`]).
//!
//! The plugin host resolves a plugin's declared host name once, checks
//! every address it got with this, and connects to exactly a checked one;
//! the sign-in window's proxy does the same. So neither can be made to
//! reach this machine, the local network or the cloud metadata service
//! (server-side request forgery), whatever a DNS answer says.
//!
//! Pure: no system calls, nothing configurable.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// Whether `address` is globally routable, so a plugin may reach it.
///
/// Refused (IPv4): `0.0.0.0/8`, `10.0.0.0/8`, `100.64.0.0/10`,
/// `127.0.0.0/8`, `169.254.0.0/16`, `172.16.0.0/12`, `192.0.0.0/24`,
/// `192.0.2.0/24`, `192.168.0.0/16`, `198.18.0.0/15`, `198.51.100.0/24`,
/// `203.0.113.0/24`, `224.0.0.0/4`, `240.0.0.0/4` (which holds
/// `255.255.255.255`).
///
/// IPv6: an address that embeds an IPv4 address is judged by it:
/// IPv4-mapped (`::ffff:0:0/96`), IPv4-compatible (`::/96`, which holds
/// `::` and `::1`), NAT64 (`64:ff9b::/96`) and 6to4 (`2002::/16`). Every
/// other address must be global unicast (`2000::/3`) outside
/// `2001::/23` (IETF protocol assignments: Teredo, benchmarking, ORCHID),
/// `2001:db8::/32` and `3fff::/20` (documentation). That refuses, besides
/// everything not yet assigned, `fc00::/7` (unique local), `fe80::/10`
/// (link-local), `fec0::/10` (site-local), `ff00::/8` (multicast),
/// `64:ff9b:1::/48` (local NAT64) and `100::/64` (discard).
pub fn is_public_address(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => is_public_v4(address),
        IpAddr::V6(address) => is_public_v6(address),
    }
}

/// `(network, prefix length)` of the refused IPv4 ranges.
const REFUSED_V4: &[([u8; 4], u32)] = &[
    ([0, 0, 0, 0], 8),
    ([10, 0, 0, 0], 8),
    ([100, 64, 0, 0], 10),
    ([127, 0, 0, 0], 8),
    ([169, 254, 0, 0], 16),
    ([172, 16, 0, 0], 12),
    ([192, 0, 0, 0], 24),
    ([192, 0, 2, 0], 24),
    ([192, 168, 0, 0], 16),
    ([198, 18, 0, 0], 15),
    ([198, 51, 100, 0], 24),
    ([203, 0, 113, 0], 24),
    ([224, 0, 0, 0], 4),
    ([240, 0, 0, 0], 4),
];

/// `(network, prefix length)` of the refused ranges inside `2000::/3`.
const REFUSED_V6_GLOBAL: &[(u128, u32)] = &[(0x2001_0000 << 96, 23), (0x2001_0db8 << 96, 32), (0x3fff << 112, 20)];

fn in_prefix_v4(address: u32, network: u32, len: u32) -> bool {
    // `len` is 1..=32 here: shifting by 32 would overflow.
    let mask = u32::MAX << (32 - len);
    address & mask == network & mask
}

fn in_prefix_v6(address: u128, network: u128, len: u32) -> bool {
    let mask = u128::MAX << (128 - len);
    address & mask == network & mask
}

fn is_public_v4(address: Ipv4Addr) -> bool {
    let address = u32::from(address);
    !REFUSED_V4.iter().any(|&(network, len)| in_prefix_v4(address, u32::from_be_bytes(network), len))
}

fn is_public_v6(address: Ipv6Addr) -> bool {
    let bits = u128::from(address);
    // The low 32 bits as an IPv4 address.
    let low_v4 = Ipv4Addr::from((bits & 0xffff_ffff) as u32);
    if in_prefix_v6(bits, 0xffff << 32, 96) || in_prefix_v6(bits, 0, 96) || in_prefix_v6(bits, 0x0064_ff9b << 96, 96) {
        return is_public_v4(low_v4);
    }
    if in_prefix_v6(bits, 0x2002 << 112, 16) {
        // 6to4: the IPv4 address follows the prefix (bits 16 to 47).
        return is_public_v4(Ipv4Addr::from(((bits >> 80) & 0xffff_ffff) as u32));
    }
    in_prefix_v6(bits, 0x2000 << 112, 3)
        && !REFUSED_V6_GLOBAL.iter().any(|&(network, len)| in_prefix_v6(bits, network, len))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn public(text: &str) -> bool {
        is_public_address(text.parse().unwrap_or_else(|_| panic!("{text} is an address")))
    }

    /// Every refused IPv4 range: its first and last address, each refused;
    /// the addresses just outside it (where they aren't in another refused
    /// range) allowed.
    #[test]
    fn every_refused_ipv4_range_is_refused_to_its_edges() {
        let ranges = [
            ("0.0.0.0", "0.255.255.255", None, Some("1.0.0.0")),
            ("10.0.0.0", "10.255.255.255", Some("9.255.255.255"), Some("11.0.0.0")),
            ("100.64.0.0", "100.127.255.255", Some("100.63.255.255"), Some("100.128.0.0")),
            ("127.0.0.0", "127.255.255.255", Some("126.255.255.255"), Some("128.0.0.0")),
            ("169.254.0.0", "169.254.255.255", Some("169.253.255.255"), Some("169.255.0.0")),
            ("172.16.0.0", "172.31.255.255", Some("172.15.255.255"), Some("172.32.0.0")),
            ("192.0.0.0", "192.0.0.255", Some("191.255.255.255"), Some("192.0.1.0")),
            ("192.0.2.0", "192.0.2.255", Some("192.0.1.255"), Some("192.0.3.0")),
            ("192.168.0.0", "192.168.255.255", Some("192.167.255.255"), Some("192.169.0.0")),
            ("198.18.0.0", "198.19.255.255", Some("198.17.255.255"), Some("198.20.0.0")),
            ("198.51.100.0", "198.51.100.255", Some("198.51.99.255"), Some("198.51.101.0")),
            ("203.0.113.0", "203.0.113.255", Some("203.0.112.255"), Some("203.0.114.0")),
            ("224.0.0.0", "239.255.255.255", Some("223.255.255.255"), None),
            ("240.0.0.0", "255.255.255.255", None, None),
        ];
        for (first, last, below, above) in ranges {
            assert!(!public(first), "{first}");
            assert!(!public(last), "{last}");
            for outside in [below, above].into_iter().flatten() {
                assert!(public(outside), "{outside} is outside {first}..{last}");
            }
        }
    }

    #[test]
    fn ordinary_ipv4_addresses_are_public() {
        for address in ["1.1.1.1", "8.8.8.8", "93.184.215.14", "151.101.1.69", "223.255.255.255"] {
            assert!(public(address), "{address}");
        }
    }

    #[test]
    fn ipv6_special_ranges_are_refused() {
        for address in [
            "::",
            "::1",
            "fc00::1",
            "fdff:ffff::1",
            "fe80::1",
            "febf:ffff::1",
            "fec0::1",
            "feff::1",
            "ff02::1",
            "ff0e::1",
            "2001:db8::1",
            "2001:db8:ffff::1",
            "2001::1",
            "2001:0:4136:e378:8000:63bf:3fff:fdd2",
            "2001:1ff:ffff::1",
            "3fff::1",
            "3fff:fff:ffff::1",
            "64:ff9b:1::1",
            "100::1",
            "4000::1",
            "1fff:ffff::1",
            "e000::1",
        ] {
            assert!(!public(address), "{address}");
        }
    }

    #[test]
    fn ordinary_ipv6_addresses_are_public() {
        for address in ["2a00:1450:4001:82a::200e", "2606:4700::1111", "2001:200::1", "3ffe::1", "2c0f::1"] {
            assert!(public(address), "{address}");
        }
    }

    /// The forms that embed an IPv4 address are judged by it, so a refused
    /// IPv4 address can't come in through one.
    #[test]
    fn embedded_ipv4_addresses_are_checked() {
        let refused = ["127.0.0.1", "10.1.2.3", "169.254.169.254", "192.168.1.1", "0.0.0.0", "100.64.0.1"];
        let allowed = ["1.1.1.1", "93.184.215.14"];
        for (v4, expected) in refused.iter().map(|a| (a, false)).chain(allowed.iter().map(|a| (a, true))) {
            let v4: Ipv4Addr = v4.parse().unwrap();
            let [a, b, c, d] = v4.octets();
            let low = format!("{:x}:{:x}", u16::from_be_bytes([a, b]), u16::from_be_bytes([c, d]));
            for v6 in [format!("::ffff:{v4}"), format!("::{v4}"), format!("64:ff9b::{v4}"), format!("2002:{low}::1")] {
                assert_eq!(public(&v6), expected, "{v6} embeds {v4}");
            }
        }
    }
}
