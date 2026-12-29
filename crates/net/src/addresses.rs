//! Addresses that a person chooses for the guest's network.

use crate::{
    HomeNetwork, Near, WithService,
    gateway::{GATEWAY, GUEST, Side},
    home_networks,
    isolated::Isolated,
};
use std::net::Ipv4Addr;

/// More are of no use to a guest.
const MAX_NAME_SERVERS: usize = 3;
/// Of an address that belong to its network
const BITS: u32 = 24;

/// What the guest is told about itself and its network. The router and the name
/// servers are all played by vBlub.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Addresses {
    guest: Ipv4Addr,
    router: Ipv4Addr,
    name_servers: Vec<Ipv4Addr>,
}

impl Default for Addresses {
    fn default() -> Self {
        let router = GATEWAY.into();
        Self {
            guest: GUEST.into(),
            router,
            name_servers: vec![router],
        }
    }
}

impl Addresses {
    /// Without a router, it is the first address of the network. Without name
    /// servers, it is the router. The error is for a person.
    pub fn new(
        guest: Ipv4Addr,
        router: Option<Ipv4Addr>,
        name_servers: &[Ipv4Addr],
    ) -> Result<Self, String> {
        let network = HomeNetwork::with(guest, BITS).ok_or_else(|| {
            format!(
                "{guest} is not a private address: they begin with 10, 172.16 to 172.31, or \
                 192.168"
            )
        })?;
        let [a, b, c, _] = guest.octets();
        let router = router.unwrap_or(Ipv4Addr::new(a, b, c, 1));
        if name_servers.len() > MAX_NAME_SERVERS {
            return Err(format!("there can be {MAX_NAME_SERVERS} name servers"));
        }
        let name_servers = match name_servers {
            [] => vec![router],
            some => some.to_vec(),
        };
        let folder = Ipv4Addr::from(WithService::<Isolated>::ADDRESS);
        for &address in [guest, router].iter().chain(&name_servers) {
            if !network.contains(address) {
                return Err(format!(
                    "{address} is not in the machine's network, {network}"
                ));
            }
            if [0, 255].contains(&address.octets()[3]) {
                return Err(format!(
                    "{address} is not the address of one computer, but of its network"
                ));
            }
            if address == folder {
                return Err(format!("{address} belongs to the shared folder"));
            }
        }
        if router == guest || name_servers.contains(&guest) {
            return Err(format!(
                "{guest} cannot be the machine and its router or name server"
            ));
        }
        Ok(Self {
            guest,
            router,
            name_servers,
        })
    }

    /// The network of this computer that has some of the same addresses now
    pub fn find_neighbour(&self) -> Option<Near> {
        // Without an answer, there is no reason to refuse them.
        let networks = home_networks().unwrap_or_default();
        self.find_overlap(networks)
    }

    fn find_overlap(&self, networks: Vec<Near>) -> Option<Near> {
        let mut networks = networks.into_iter();
        networks.find(|near| self.overlaps(near.network))
    }

    /// Whether the guest's network and this one have some of the same addresses
    pub fn overlaps(&self, other: HomeNetwork) -> bool {
        HomeNetwork::with(self.guest, BITS).is_some_and(|own| own.overlaps(other))
    }

    pub(crate) fn side(&self) -> Side {
        Side {
            gateway: self.router.octets(),
            guest: self.guest.octets(),
            is_router: true,
            name_servers: self.name_servers.iter().map(Ipv4Addr::octets).collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addresses(guest: &str, router: &str, name_servers: &str) -> Result<Addresses, String> {
        let router = (!router.is_empty()).then(|| router.parse().unwrap());
        let name_servers = name_servers.split_whitespace();
        let name_servers: Vec<_> = name_servers.map(|one| one.parse().unwrap()).collect();
        Addresses::new(guest.parse().unwrap(), router, &name_servers)
    }

    #[test]
    fn what_is_missing_is_filled_in() {
        let own = addresses("192.168.50.20", "", "").unwrap();
        let expected = addresses("192.168.50.20", "192.168.50.1", "192.168.50.1");
        assert_eq!(Ok(own), expected);
        let own = addresses("172.31.0.1", "172.31.0.254", "").unwrap();
        assert_eq!(own.name_servers, [Ipv4Addr::new(172, 31, 0, 254)]);
        let own = addresses("10.0.2.15", "10.0.2.2", "10.0.2.2");
        assert_eq!(own, Ok(Addresses::default()));
    }

    #[test]
    fn useless_addresses_are_refused() {
        for (guest, router, name_servers) in [
            // Not private
            ("8.8.8.8", "", ""),
            ("172.32.0.5", "", ""),
            ("127.0.0.1", "", ""),
            ("169.254.1.1", "", ""),
            // In another network
            ("192.168.50.20", "192.168.51.1", ""),
            ("192.168.50.20", "", "9.9.9.9"),
            // Not of one computer
            ("192.168.50.0", "", ""),
            ("192.168.50.255", "", ""),
            ("192.168.50.20", "192.168.50.255", ""),
            // Twice, also with the router that was filled in
            ("192.168.50.20", "192.168.50.20", ""),
            ("192.168.50.1", "", ""),
            ("192.168.50.20", "", "192.168.50.20"),
            // That of the shared folder
            ("10.0.2.4", "", ""),
            ("10.0.2.15", "10.0.2.4", ""),
            ("10.0.2.15", "", "10.0.2.1 10.0.2.4"),
            // Too many
            ("10.1.1.9", "", "10.1.1.1 10.1.1.2 10.1.1.3 10.1.1.5"),
        ] {
            let result = addresses(guest, router, name_servers);
            assert!(result.is_err(), "{guest} {router} {name_servers}");
        }
    }

    #[test]
    fn networks_of_this_computer_are_noticed() {
        let near = |network: &str| Near {
            name: "en0".into(),
            own: Ipv4Addr::new(10, 0, 0, 1),
            network: network.parse().unwrap(),
        };
        let own = addresses("10.7.2.15", "", "").unwrap();
        for (network, is_found) in [
            ("10.7.2.0/24", true),
            ("10.0.0.0/8", true),
            ("10.7.2.128/25", true),
            ("10.7.3.0/24", false),
            ("192.168.1.0/24", false),
        ] {
            let found = own.find_overlap(vec![near("172.16.0.0/16"), near(network)]);
            assert_eq!(found.is_some(), is_found, "{network}");
        }
    }
}
