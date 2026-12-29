//! Ports of this computer that lead to the guest. Besides the networks
//! between machines, this is the only place where a socket listens.

use crate::home::{HomeNetwork, Near, home_networks};
use std::{
    io::{Error, ErrorKind, Result},
    net::{IpAddr, Ipv4Addr, SocketAddrV4, TcpListener, TcpStream},
    time::Duration,
};

/// Listens on this computer only, unless it was opened to the network at home.
pub struct Forward {
    port: u16,
    own: TcpListener,
    /// On our address at home
    home: Option<TcpListener>,
    /// Where the guest should listen
    pub to: u16,
}

fn listen(address: Ipv4Addr, port: u16) -> Result<TcpListener> {
    /// Nothing on the way can take time.
    const TIME: Duration = Duration::from_millis(200);
    let here = SocketAddrV4::new(address, port);
    // Some systems let us listen beside a program that listens on all
    // addresses, and we would take its visitors away.
    if port != 0 && TcpStream::connect_timeout(&here.into(), TIME).is_ok() {
        return Err(Error::from(ErrorKind::AddrInUse));
    }
    let listener = TcpListener::bind(here)?;
    listener.set_nonblocking(true)?;
    Ok(listener)
}

impl Forward {
    pub fn new(port: u16, to: u16) -> Result<Self> {
        Ok(Self {
            port,
            own: listen(Ipv4Addr::LOCALHOST, port)?,
            home: None,
            to,
        })
    }

    /// The next one on this computer who wants to speak with the guest
    pub fn accept(&self) -> Option<TcpStream> {
        let (stream, _) = self.own.accept().ok()?;
        stream.set_nonblocking(true).ok()?;
        Some(stream)
    }

    /// The same for somebody at home. Others are sent away without a word.
    pub fn accept_neighbour(&self, network: HomeNetwork) -> Option<TcpStream> {
        let home = self.home.as_ref()?;
        loop {
            let (stream, from) = home.accept().ok()?;
            if matches!(from.ip(), IpAddr::V4(from) if network.contains(from))
                && stream.set_nonblocking(true).is_ok()
            {
                return Some(stream);
            }
        }
    }

    /// Whoever waits there and was not let in yet is sent away.
    pub fn close_to_home(&mut self) {
        self.home = None;
    }

    #[cfg(test)]
    pub fn port(&self) -> u16 {
        self.own.local_addr().unwrap().port()
    }

    #[cfg(test)]
    pub fn home_port(&self) -> Option<u16> {
        Some(self.home.as_ref()?.local_addr().unwrap().port())
    }
}

/// The network that all forwards are open to, while this computer is in it.
/// In any other, for example with a notebook on the way, they are closed.
pub struct Home {
    pub network: HomeNetwork,
    find: fn() -> Result<Vec<Near>>,
    /// Our address there, if the forwards listen on it
    address: Option<Ipv4Addr>,
    /// When to look for it again
    next: Duration,
}

impl Home {
    pub fn new(network: HomeNetwork) -> Self {
        Self::with(network, home_networks)
    }

    pub fn with(network: HomeNetwork, find: fn() -> Result<Vec<Near>>) -> Self {
        Self {
            network,
            find,
            address: None,
            next: Duration::ZERO,
        }
    }

    /// Follows the connections of this computer, which come and go. Returns what
    /// a person should know, if something has changed.
    pub fn follow(&mut self, forwards: &mut [Forward], now: Duration) -> Option<String> {
        /// Between two looks
        const TIME: Duration = Duration::from_secs(5);
        if now < self.next {
            return None;
        }
        self.next = now + TIME;
        // Without an answer, it is safer to close them.
        let networks = (self.find)().unwrap_or_default();
        let near = networks.iter().find(|near| near.network == self.network);
        let address = near.map(|near| near.own);
        if address == self.address {
            return None;
        }
        self.address = address;
        let mut taken = Vec::new();
        for forward in forwards {
            // The old one goes first.
            forward.home = None;
            if let Some(address) = address {
                match listen(address, forward.port) {
                    Ok(listener) => forward.home = Some(listener),
                    Err(error) => taken.push(format!("port {}: {error}", forward.port)),
                }
            }
        }
        if address.is_none() {
            Some(self.closed())
        } else if taken.is_empty() {
            None
        } else {
            Some(format!(
                "not all ports are open to the network at home: {}",
                taken.join("; ")
            ))
        }
    }

    pub fn is_near(&self) -> bool {
        self.address.is_some()
    }

    pub fn closed(&self) -> String {
        format!(
            "the forwarded ports are closed to the network at home, because this computer is not \
             in {}",
            self.network
        )
    }

    /// The time of a restored machine is another one.
    pub fn look_now(&mut self) {
        self.next = Duration::ZERO;
    }
}
