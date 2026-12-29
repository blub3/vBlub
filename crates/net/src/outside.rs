//! Decides which addresses the guest may reach. Nothing else in this crate leads
//! to a socket.

use crate::packet::Ip;
use if_addrs::{IfAddr, Interface};
use std::{
    collections::BTreeMap,
    io::{self, Write as _},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddrV4},
};

/// Networks of version 4 that are not public: the address and how many of its
/// bits count (RFC 6890 and the registry of IANA that it began)
const BLOCKED: [(Ip, u32); 15] = [
    ([0, 0, 0, 0], 8),       // this network
    ([10, 0, 0, 0], 8),      // private
    ([100, 64, 0, 0], 10),   // between a provider and its customers
    ([127, 0, 0, 0], 8),     // this computer
    ([169, 254, 0, 0], 16),  // link-local
    ([172, 16, 0, 0], 12),   // private
    ([192, 0, 0, 0], 24),    // for protocols
    ([192, 0, 2, 0], 24),    // for examples
    ([192, 88, 99, 0], 24),  // relays to version 6
    ([192, 168, 0, 0], 16),  // private
    ([198, 18, 0, 0], 15),   // for measurements
    ([198, 51, 100, 0], 24), // for examples
    ([203, 0, 113, 0], 24),  // for examples
    ([224, 0, 0, 0], 4),     // groups
    ([240, 0, 0, 0], 4),     // reserved, and everybody
];

/// The only network of version 6 with public addresses. Those that contain one
/// of version 4 are outside of it, except for 6to4.
const PUBLIC_6: (Ipv6Addr, u32) = (Ipv6Addr::new(0x2000, 0, 0, 0, 0, 0, 0, 0), 3);
const BLOCKED_6: [(Ipv6Addr, u32); 4] = [
    (Ipv6Addr::new(0x2001, 0, 0, 0, 0, 0, 0, 0), 23), // for protocols
    (Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0), 32), // for examples
    (Ipv6Addr::new(0x2002, 0, 0, 0, 0, 0, 0, 0), 16), // 6to4
    (Ipv6Addr::new(0x3fff, 0, 0, 0, 0, 0, 0, 0), 20), // for examples
];

/// Whether an address belongs to the public internet, as far as it says so
/// itself
pub fn is_public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(ip) => !BLOCKED
            .iter()
            .any(|&(network, bits)| is_in(ip, network.into(), bits)),
        IpAddr::V6(ip) => {
            let is_in = |(network, bits): (Ipv6Addr, u32)| {
                let shift = 128 - bits;
                ip.to_bits() >> shift == network.to_bits() >> shift
            };
            is_in(PUBLIC_6) && !BLOCKED_6.into_iter().any(is_in)
        }
    }
}

pub fn is_in(ip: Ipv4Addr, network: Ipv4Addr, bits: u32) -> bool {
    let shift = 32 - bits;
    let start = |ip: Ipv4Addr| u64::from(ip.to_bits()) >> shift;
    start(ip) == start(network)
}

/// Knows what is near at the moment.
///
/// Two things it cannot recognise. If this computer uses a VPN, the guest does
/// too, and reaches the public addresses that the VPN leads to. And the public
/// address of the router at home looks like any other: a router that answers
/// there from the inside, too, can be reached by it.
pub struct Outside {
    /// This computer's connections and their networks
    interfaces: fn() -> io::Result<Vec<Interface>>,
    /// It was said that they cannot be read.
    is_reported: bool,
    /// If there is one, it is all that can be reached.
    host: Option<Host>,
    /// Everybody's ports are those of this computer. Only the tests have this.
    #[cfg(test)]
    pub is_here: bool,
}

/// The ports of this computer that a person has listed for the guest
struct Host {
    /// Where the guest finds this computer
    address: Ipv4Addr,
    /// The port that the guest uses, and ours
    ports: BTreeMap<u16, u16>,
}

impl Default for Outside {
    fn default() -> Self {
        Self {
            interfaces: if_addrs::get_if_addrs,
            is_reported: false,
            host: None,
            #[cfg(test)]
            is_here: false,
        }
    }
}

impl Outside {
    /// Leads to these ports of 127.0.0.1 and to nothing else. The guest sees them
    /// at `address`.
    pub fn only_host(address: Ipv4Addr, ports: &[(u16, u16)]) -> Self {
        Self {
            host: Some(Host {
                address,
                ports: ports.iter().copied().collect(),
            }),
            ..Self::default()
        }
    }

    /// Whether the guest may ask this computer's resolver, whose questions leave it
    pub fn has_names(&self) -> bool {
        self.host.is_none()
    }

    /// The same as [`Outside::find`] for UDP, where nobody can list a port
    pub fn find_for_datagram(&mut self, to: SocketAddrV4) -> Option<SocketAddrV4> {
        self.host.is_none().then(|| self.find(to))?
    }

    /// Where to connect to if the guest wants to reach `to`. None if it may not
    pub fn find(&mut self, to: SocketAddrV4) -> Option<SocketAddrV4> {
        if let Some(host) = &self.host {
            // The guest chooses among the listed ports, never the address. A zero
            // would be no port.
            let port = *host.ports.get(&to.port())?;
            return (*to.ip() == host.address && port != 0)
                .then_some(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port));
        }
        if to.port() == 0 || !is_public((*to.ip()).into()) {
            return None;
        }
        #[cfg(test)]
        if self.is_here {
            return Some(SocketAddrV4::new(Ipv4Addr::LOCALHOST, to.port()));
        }
        // This computer and its neighbours can have public addresses, and they
        // can change at any time.
        let interfaces = match (self.interfaces)() {
            Ok(interfaces) => interfaces,
            Err(error) => {
                if !self.is_reported {
                    self.is_reported = true;
                    // Nobody may be there any more who reads it.
                    _ = writeln!(
                        io::stderr(),
                        "[the guest cannot connect to anybody, because the addresses of this \
                         computer cannot be read: {error}]"
                    );
                }
                return None;
            }
        };
        let is_near = interfaces.iter().any(|interface| match &interface.addr {
            // At the other end of a line between two is no network.
            IfAddr::V4(own) if interface.is_p2p() => own.ip == *to.ip(),
            IfAddr::V4(own) => is_in(*to.ip(), own.ip, own.prefixlen.min(32).into()),
            IfAddr::V6(_) => false,
        });
        (!is_near).then_some(to)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_public_addresses_are_allowed() {
        let check = |text: &str, expected| {
            assert_eq!(is_public(text.parse().unwrap()), expected, "{text}");
        };
        // The first and last of every blocked range
        let blocked = "0.0.0.0 0.255.255.255 10.0.0.0 10.255.255.255 100.64.0.0 100.127.255.255 \
             127.0.0.1 127.255.255.255 169.254.0.0 169.254.169.254 169.254.255.255 172.16.0.0 \
             172.31.255.255 192.0.0.0 192.0.0.255 192.0.2.0 192.0.2.255 192.88.99.0 \
             192.88.99.255 192.168.0.0 192.168.255.255 198.18.0.0 198.19.255.255 198.51.100.0 \
             198.51.100.255 203.0.113.0 203.0.113.255 224.0.0.0 239.255.255.255 240.0.0.0 \
             255.255.255.255 \
             :: ::1 ::10.0.0.1 ::ffff:127.0.0.1 ::ffff:10.0.0.1 ::ffff:8.8.8.8 64:ff9b::a00:1 \
             64:ff9b:1::1 100::1 1fff::1 2001::1 2001:1ff:ffff::1 2001:db8::1 2002:a00:1::1 \
             3fff::1 3fff:fff::1 4000::1 5f00::1 fc00::1 fdff::1 fe80::1 febf::1 fec0::1 ff02::1";
        blocked.split_whitespace().for_each(|ip| check(ip, false));
        // Their neighbours
        let allowed = "1.0.0.0 9.255.255.255 11.0.0.0 100.63.255.255 100.128.0.0 126.255.255.255 \
             128.0.0.0 169.253.255.255 169.255.0.0 172.15.255.255 172.32.0.0 191.255.255.255 \
             192.0.1.0 192.0.3.0 192.88.98.255 192.88.100.0 192.167.255.255 192.169.0.0 \
             198.17.255.255 198.20.0.0 198.51.99.255 198.51.101.0 203.0.112.255 203.0.114.0 \
             223.255.255.255 \
             2000::1 2001:200::1 2001:db7::1 2001:db9::1 2003::1 2606:2800:220:1::1 3ffe::1";
        allowed.split_whitespace().for_each(|ip| check(ip, true));
    }

    #[test]
    fn own_networks_are_blocked() {
        let mut outside = Outside::default();
        let mut find = |ip: Ipv4Addr, port| outside.find(SocketAddrV4::new(ip, port));
        for interface in if_addrs::get_if_addrs().unwrap() {
            if let IfAddr::V4(own) = interface.addr {
                assert_eq!(find(own.ip, 80), None);
            }
        }
        assert_eq!(find(Ipv4Addr::LOCALHOST, 80), None);
        assert_eq!(find([10, 0, 2, 2].into(), 80), None);
        assert_eq!(find([8, 8, 8, 8].into(), 0), None);

        // A public one next to this computer
        outside.interfaces = || {
            let mut interfaces = if_addrs::get_if_addrs()?;
            interfaces.truncate(1);
            interfaces[0].addr = IfAddr::V4(if_addrs::Ifv4Addr {
                ip: [93, 184, 215, 14].into(),
                netmask: [255, 255, 255, 0].into(),
                prefixlen: 24,
                broadcast: None,
            });
            Ok(interfaces)
        };
        let mut is_open = |ip: [u8; 4]| outside.find(SocketAddrV4::new(ip.into(), 80)).is_some();
        assert!(!is_open([93, 184, 215, 14]) && !is_open([93, 184, 215, 255]));
        assert!(is_open([93, 184, 216, 14]));
    }

    #[test]
    fn nothing_is_open_if_the_own_addresses_are_unknown() {
        let mut outside = Outside {
            interfaces: || Err(io::ErrorKind::PermissionDenied.into()),
            ..Outside::default()
        };
        let to = SocketAddrV4::new([8, 8, 8, 8].into(), 80);
        assert_eq!(outside.find(to), None);
        assert!(outside.is_reported);
        assert_eq!(outside.find(to), None);
    }
}
