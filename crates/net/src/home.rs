//! The network at home, if somebody opened forwarded ports to it.

use crate::outside::is_in;
use if_addrs::IfAddr;
use std::{
    fmt, io,
    net::{IpAddr, Ipv4Addr, UdpSocket},
    str::FromStr,
};

/// Those that never are a part of the internet (RFC 1918)
const PRIVATE: [(Ipv4Addr, u32); 3] = [
    (Ipv4Addr::new(10, 0, 0, 0), 8),
    (Ipv4Addr::new(172, 16, 0, 0), 12),
    (Ipv4Addr::new(192, 168, 0, 0), 16),
];

/// A range of private addresses, written like 192.168.1.0/24
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HomeNetwork {
    start: Ipv4Addr,
    bits: u32,
}

impl HomeNetwork {
    /// The one with this address, of which so many bits belong to the network.
    /// None if a part of it is not private, or if there is no room for others.
    pub fn with(address: Ipv4Addr, bits: u32) -> Option<Self> {
        let is_inside = |&(start, least): &(_, u32)| bits >= least && is_in(address, start, least);
        if bits > 30 || !PRIVATE.iter().any(is_inside) {
            return None;
        }
        let shift = 32 - bits;
        let start = Ipv4Addr::from_bits(address.to_bits() >> shift << shift);
        Some(Self { start, bits })
    }

    pub fn contains(self, address: Ipv4Addr) -> bool {
        is_in(address, self.start, self.bits)
    }

    /// Whether some address belongs to both
    pub fn overlaps(self, other: Self) -> bool {
        self.contains(other.start) || other.contains(self.start)
    }

    #[cfg(test)]
    pub fn made_up(start: Ipv4Addr, bits: u32) -> Self {
        Self { start, bits }
    }
}

impl fmt::Display for HomeNetwork {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}/{}", self.start, self.bits)
    }
}

impl FromStr for HomeNetwork {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let parse = || {
            let (start, bits) = text.split_once('/')?;
            let start = start.parse().ok()?;
            let network = Self::with(start, bits.parse().ok()?)?;
            (network.start == start).then_some(network)
        };
        parse().ok_or_else(|| {
            format!("{text:?} is not a range of private addresses like 192.168.1.0/24")
        })
    }
}

/// A connection of this computer to such a network
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Near {
    /// Of the connection, as the system calls it
    pub name: String,
    /// The address of this computer there
    pub own: Ipv4Addr,
    pub network: HomeNetwork,
}

/// The networks that this computer is in now. The one that leads to the internet
/// comes first. A VPN between two ends is no such network.
pub fn home_networks() -> io::Result<Vec<Near>> {
    let interfaces = if_addrs::get_if_addrs()?;
    let networks = interfaces.into_iter().filter_map(|interface| {
        let IfAddr::V4(own) = &interface.addr else {
            return None;
        };
        if interface.is_p2p() {
            return None;
        }
        let network = HomeNetwork::with(own.ip, own.prefixlen.into())?;
        Some(Near {
            own: own.ip,
            name: interface.name,
            network,
        })
    });
    let mut networks: Vec<_> = networks.collect();
    let way_out = way_out().ok();
    networks.sort_by_key(|near| Some(IpAddr::V4(near.own)) != way_out);
    Ok(networks)
}

/// Our address on the way to the internet
fn way_out() -> io::Result<IpAddr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    // This only chooses the way. Nothing is sent, and the address is one of those
    // for examples, where nobody is.
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9))?;
    Ok(socket.local_addr()?.ip())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_private_ranges_are_networks_at_home() {
        for text in [
            "10.0.0.0/8",
            "10.1.2.0/24",
            "172.16.0.0/12",
            "172.31.255.0/24",
            "192.168.0.0/16",
            "192.168.1.4/30",
        ] {
            assert_eq!(text.parse::<HomeNetwork>().unwrap().to_string(), text);
        }
        for text in [
            "",
            "192.168.1.0",
            "192.168.1.0/",
            "192.168.1.0/33",
            "192.168.1.0/99999999999",
            // Too small, or not its first address
            "192.168.1.0/31",
            "192.168.1.0/32",
            "192.168.1.1/24",
            // More than the private part
            "0.0.0.0/0",
            "10.0.0.0/7",
            "172.16.0.0/11",
            "192.168.0.0/15",
            // Others
            "8.8.8.0/24",
            "11.0.0.0/24",
            "172.32.0.0/16",
            "192.169.0.0/16",
            "100.64.0.0/24",
            "127.0.0.0/8",
            "169.254.0.0/16",
            "fd00::/64",
        ] {
            assert!(text.parse::<HomeNetwork>().is_err(), "{text}");
        }
    }

    #[test]
    fn ranges_have_borders() {
        let network = HomeNetwork::with(Ipv4Addr::new(192, 168, 1, 77), 24).unwrap();
        assert_eq!(network.to_string(), "192.168.1.0/24");
        for (address, is_inside) in [
            ([192, 168, 1, 0], true),
            ([192, 168, 1, 255], true),
            ([192, 168, 0, 255], false),
            ([192, 168, 2, 0], false),
            ([8, 8, 8, 8], false),
            ([127, 0, 0, 1], false),
        ] {
            assert_eq!(network.contains(address.into()), is_inside, "{address:?}");
        }
    }

    /// Whatever this computer is connected to
    #[test]
    fn own_networks_are_found() {
        for near in home_networks().unwrap() {
            assert!(near.network.contains(near.own), "{near:?}");
            assert_eq!(near.network.to_string().parse(), Ok(near.network));
        }
    }
}
