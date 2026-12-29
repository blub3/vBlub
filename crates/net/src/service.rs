//! Puts somebody into the guest's network who answers by TCP and is a part of
//! vBlub. The host has no socket for it, so nobody else can reach it, and it is
//! there without the internet, too.

use crate::{
    Addresses, MAX_FRAME_BYTES, Network,
    gateway::{self, GATEWAY_MAC, Outward, Reply, Side},
    isolated::{restore_frames, save_frames},
    nat::{SHORTEST, next_look},
    packet::{Ethernet, Ip, TCP, TYPE_ARP, TYPE_IP, array_at},
    tcp::{
        ACKNOWLEDGE, Cable, Ends, RESET, SYNCHRONIZE, Stream, exchange, instant, new_interface,
        new_socket, ports,
    },
};
use smoltcp::{
    iface::{Interface, SocketHandle, SocketSet},
    socket::tcp::{Socket, State as TcpState},
};
use std::{
    collections::{BTreeMap, VecDeque},
    net::SocketAddrV4,
    time::Duration,
};
use vblub_state::{Reader, State, StateError, Writer};

/// A guest needs one or two. When there are more, the one goes that was silent
/// for the longest time: a guest that starts again must not find the door
/// blocked by its own old connections.
const MAX_CONNECTIONS: usize = 4;

/// It shares the hardware address of the gateway. So a guest that was restored
/// without the service still speaks to somebody who can tell it. And one in
/// another network finds it through its router.
const ADDRESS: Ip = [10, 0, 2, 4];

/// What the guest finds at a port
pub trait Service: Send {
    /// The guest has connected. What this returns is dropped with the connection.
    fn accept(&mut self) -> Box<dyn Stream>;
}

/// Another network, with a service at 10.0.2.4, whatever the guest's address is.
pub struct WithService<N> {
    side: Side,
    network: N,
    service: Box<dyn Service>,
    address: SocketAddrV4,
    /// By the port of the guest
    connections: BTreeMap<u16, Connection>,
    interface: Interface,
    sockets: SocketSet<'static>,
    cable: Cable,
    /// When to look at everything again
    next: Option<Duration>,
    /// When something came or went last
    moved: Duration,
}

struct Connection {
    inner: SocketHandle,
    /// None until the guest has answered our answer
    stream: Option<Box<dyn Stream>>,
    /// The service sends nothing more.
    is_read: bool,
    /// The guest sends nothing more, and the service was told.
    is_written: bool,
    /// When the guest sent something last
    heard: Duration,
}

impl<N: Network> WithService<N> {
    /// Where the guest finds it
    pub const ADDRESS: Ip = ADDRESS;

    pub fn new(network: N, port: u16, service: Box<dyn Service>) -> Self {
        Self::with(network, port, service, &Addresses::default())
    }

    /// The addresses have to be those of the network.
    pub fn with(network: N, port: u16, service: Box<dyn Service>, addresses: &Addresses) -> Self {
        let side = Side {
            gateway: ADDRESS,
            guest: addresses.side().guest,
            is_router: false,
            name_servers: vec![],
        };
        let mut cable = Cable::new(side.guest);
        Self {
            side,
            network,
            service,
            address: SocketAddrV4::new(Self::ADDRESS.into(), port),
            connections: BTreeMap::new(),
            interface: new_interface(Self::ADDRESS.into(), &mut cable),
            sockets: SocketSet::new(vec![]),
            cable,
            next: None,
            moved: Duration::ZERO,
        }
    }

    fn take(&mut self, packet: &Outward, now: Duration) {
        self.next = Some(now);
        self.moved = now;
        let segment = packet.packet.data;
        let (Some([from, to]), Some(&flags)) = (ports(segment), segment.get(13)) else {
            return;
        };
        if packet.packet.protocol != TCP || !packet.packet.is_intact_tcp() {
            return;
        }
        let is_first = flags & (SYNCHRONIZE | ACKNOWLEDGE | RESET) == SYNCHRONIZE;
        if is_first && self.is_over(from) {
            self.forget(from);
        }
        if let Some(connection) = self.connections.get_mut(&from) {
            connection.heard = now;
        } else if is_first && to == self.address.port() {
            self.make_room(now);
            self.listen(from, now);
        }
        // What belongs to no connection is answered with a reset.
        self.cable.incoming = Some(packet.bytes.to_vec());
        self.poll(now);
        let is_unused = |connection: &Connection| {
            let inner = self.sockets.get::<Socket>(connection.inner);
            inner.is_listening()
        };
        if self.connections.get(&from).is_some_and(is_unused) {
            self.forget(from);
        }
    }

    /// Waits for the packet that comes next, and only for that one.
    fn listen(&mut self, port: u16, now: Duration) {
        let mut inner = new_socket();
        inner
            .listen(self.address.port())
            .expect("the port is not zero");
        let connection = Connection {
            inner: self.sockets.add(inner),
            stream: None,
            is_read: false,
            is_written: false,
            heard: now,
        };
        self.connections.insert(port, connection);
        self.cable.sent.insert(self.ends(port), None);
    }

    fn ends(&self, port: u16) -> Ends {
        (port, self.address)
    }

    fn make_room(&mut self, now: Duration) {
        if self.connections.len() < MAX_CONNECTIONS {
            return;
        }
        let all = self.connections.iter();
        let quietest = all.min_by_key(|(port, one)| (!self.is_over(**port), one.heard));
        if let Some((&port, one)) = quietest {
            self.sockets.get_mut::<Socket>(one.inner).abort();
            // Tells the guest.
            self.poll(now);
            self.forget(port);
        }
    }

    /// Both sides have finished, and it only waits for late packets.
    fn is_over(&self, port: u16) -> bool {
        self.connections.get(&port).is_some_and(|connection| {
            let state = self.sockets.get::<Socket>(connection.inner).state();
            matches!(state, TcpState::TimeWait | TcpState::Closed)
        })
    }

    fn forget(&mut self, port: u16) {
        if let Some(connection) = self.connections.remove(&port) {
            self.sockets.remove(connection.inner);
        }
        self.cable.sent.remove(&self.ends(port));
    }

    fn poll(&mut self, now: Duration) {
        self.interface
            .poll(instant(now), &mut self.cable, &mut self.sockets);
    }

    fn work(&mut self, now: Duration) {
        let mut has_moved = false;
        for connection in self.connections.values_mut() {
            let inner = self.sockets.get_mut::<Socket>(connection.inner);
            if inner.state() == TcpState::SynReceived {
                continue;
            }
            let service = &mut self.service;
            let stream = connection.stream.get_or_insert_with(|| service.accept());
            let (is_read, is_written) = (&mut connection.is_read, &mut connection.is_written);
            has_moved |= exchange(&mut **stream, inner, is_read, is_written);
        }
        self.poll(now);
        // A closed one still has its ends until it has told the guest.
        let is_done = |connection: &Connection| {
            let inner = self.sockets.get::<Socket>(connection.inner);
            inner.remote_endpoint().is_none()
        };
        let all = self.connections.iter();
        let done = all.filter(|(_, connection)| is_done(connection));
        let done: Vec<u16> = done.map(|(port, _)| *port).collect();
        done.into_iter().for_each(|port| self.forget(port));
        if has_moved || !self.cable.waiting.is_empty() {
            self.moved = now;
        }
        self.next = (!self.connections.is_empty()).then(|| {
            let look = next_look(now, self.moved);
            let event = self.interface.poll_at(instant(now), &self.sockets);
            let event = event.map_or(look, |at| {
                Duration::from_micros(at.total_micros().max(0) as u64)
            });
            event.clamp(now + SHORTEST, look)
        });
    }
}

/// Whether a frame is for the service and not for the rest of the network
fn is_for_service(frame: &[u8]) -> bool {
    let Some(frame) = Ethernet::parse(frame) else {
        return false;
    };
    // Where the receiver's IP address is
    let at = match frame.kind {
        TYPE_ARP => 24,
        TYPE_IP if frame.to == GATEWAY_MAC => 16,
        _ => return false,
    };
    array_at(frame.data, at) == Some(ADDRESS)
}

impl<N: Network> Network for WithService<N> {
    fn send(&mut self, frame: &[u8], now: Duration) {
        if frame.len() > MAX_FRAME_BYTES {
            return;
        }
        if let Some(card) = gateway::guest_card(frame, self.side.guest) {
            self.cable.guest = card;
        }
        if !is_for_service(frame) {
            return self.network.send(frame, now);
        }
        match gateway::answer(frame, &self.side) {
            Some(Reply::Frame(answer)) if !self.cable.is_full() => {
                self.cable.waiting.push_back(answer);
            }
            Some(Reply::Outward(packet)) => self.take(&packet, now),
            _ => {}
        }
    }

    fn receive(&mut self, now: Duration) -> Option<Vec<u8>> {
        if self.cable.waiting.is_empty() && self.next.is_some_and(|next| next <= now) {
            self.work(now);
        }
        // The service sends no more than the guest confirms, so it does not
        // keep the others waiting for ever.
        let own = self.cable.waiting.pop_front();
        own.or_else(|| self.network.receive(now))
    }

    fn next_event(&self) -> Option<Duration> {
        if !self.cable.waiting.is_empty() {
            return Some(Duration::ZERO);
        }
        let both = [self.next, self.network.next_event()];
        both.into_iter().flatten().min()
    }
}

/// Saves what the network alone would, so that a state does not depend on the
/// service. The guest learns after a restore that its connections are gone.
impl<N: Network> State for WithService<N> {
    fn save(&self, to: &mut Writer) {
        let others = Frames::of(&self.network);
        let resets = self.cable.resets();
        let own = self.cable.waiting.iter().chain(&resets);
        let frames: Vec<_> = others.0.iter().chain(own).collect();
        save_frames(frames.into_iter(), to);
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        self.network.restore(from)?;
        self.connections.clear();
        self.sockets = SocketSet::new(vec![]);
        self.cable = Cable::new(self.side.guest);
        self.interface = new_interface(*self.address.ip(), &mut self.cable);
        self.next = None;
        self.moved = Duration::ZERO;
        Ok(())
    }
}

/// What every network saves
#[derive(Default)]
pub struct Frames(pub VecDeque<Vec<u8>>);

impl Frames {
    pub fn of(network: &impl Network) -> Self {
        let mut frames = Self::default();
        vblub_state::restore(&mut frames, &vblub_state::save(network))
            .expect("every network saves its frames and nothing else");
        frames
    }
}

impl State for Frames {
    fn save(&self, to: &mut Writer) {
        save_frames(self.0.iter(), to);
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        self.0 = restore_frames(from)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
