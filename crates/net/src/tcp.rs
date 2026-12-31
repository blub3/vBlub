//! Connects the guest's TCP connections with those of the host.
//!
//! The guest speaks with a TCP of our own, which answers for everybody outside.
//! What it says goes through a socket of the host and back. So the guest never
//! sends a packet of its own making to anybody.

use crate::{
    MacAddress,
    gateway::{self, Outward, Side},
    outside::Outside,
    packet::{Ip, Ipv4, TCP, TYPE_IP, array_at, checksum, u16_at},
};
use smoltcp::{
    iface::{Config, Interface, SocketHandle, SocketSet},
    phy::{self, Device, DeviceCapabilities, Medium},
    socket::tcp::{Socket, SocketBuffer, State},
    time::Instant,
    wire::{HardwareAddress, IpCidr, IpListenEndpoint},
};
use socket2::{Domain, Protocol, Type};
use std::{
    collections::{BTreeMap, VecDeque},
    hash::{BuildHasher, RandomState},
    io::{Error, ErrorKind, Read, Write},
    mem::MaybeUninit,
    net::{Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpStream},
    time::Duration,
};

pub const MAX_CONNECTIONS: usize = 128;
const MAX_CONNECTING: usize = 32;
/// Others at home get only a part, so that they cannot take the internet away
/// from the guest, or the guest from this computer.
pub const MAX_NEIGHBOURS: usize = 32;
const MAX_NEIGHBOURS_CONNECTING: usize = 16;
const CONNECT_TIME: Duration = Duration::from_secs(30);
/// Bytes per connection and direction
const BUFFER: usize = 64 << 10;
/// If the guest does not fetch its frames, further ones have to wait or are lost.
pub const MAX_WAITING: usize = 256;
const MAX_PACKET_BYTES: usize = 1500;

/// A guest that was switched off does not say goodbye.
const KEEP_ALIVE: smoltcp::time::Duration = smoltcp::time::Duration::from_secs(60);
const GIVE_UP: smoltcp::time::Duration = smoltcp::time::Duration::from_secs(180);

/// For a guest that is called
const ANSWER_TIME: smoltcp::time::Duration = smoltcp::time::Duration::from_secs(30);

const HEADER: usize = 20;
const FINISH: u8 = 1;
pub const SYNCHRONIZE: u8 = 2;
pub const RESET: u8 = 4;
pub const ACKNOWLEDGE: u8 = 16;

/// The guest's port and whom it speaks to
pub type Ends = (u16, SocketAddrV4);

enum Connection {
    /// The guest's first packet waits until the other side has answered.
    Opening {
        socket: socket2::Socket,
        to: SocketAddrV4,
        first: Vec<u8>,
        until: Duration,
    },
    Open {
        stream: TcpStream,
        inner: SocketHandle,
        /// The other side sends nothing more.
        is_read: bool,
        /// The guest sends nothing more, and the other side was told.
        is_written: bool,
        /// Somebody at home began it.
        is_neighbour: bool,
    },
}

pub struct Tcp {
    gateway: Ipv4Addr,
    connections: BTreeMap<Ends, Connection>,
    /// The gateway's port for the last connection that it began
    last_port: u16,
    interface: Interface,
    sockets: SocketSet<'static>,
    pub cable: Cable,
}

impl Tcp {
    pub fn new(side: &Side) -> Self {
        let mut cable = Cable::new(side.guest);
        let last_port = RandomState::new().hash_one(1) as u16;
        let gateway = Ipv4Addr::from(side.gateway);
        let mut interface = new_interface(gateway, &mut cable);
        // With its route it answers for everybody.
        interface.set_any_ip(true);
        Self {
            gateway,
            connections: BTreeMap::new(),
            last_port,
            interface,
            sockets: SocketSet::new(vec![]),
            cable,
        }
    }

    #[cfg(test)]
    pub fn count(&self) -> usize {
        self.connections.len()
    }

    pub fn is_idle(&self) -> bool {
        self.connections.is_empty()
    }

    /// Takes a packet from the guest.
    pub fn send(&mut self, outward: &Outward, now: Duration, outside: &mut Outside) {
        let packet = &outward.packet;
        let (Some([from, to]), Some(&flags)) = (ports(packet.data), packet.data.get(13)) else {
            return;
        };
        if !packet.is_intact_tcp() {
            return;
        }
        let ends = (from, SocketAddrV4::new(packet.to.into(), to));
        let is_first = flags & (SYNCHRONIZE | ACKNOWLEDGE | RESET) == SYNCHRONIZE;
        if is_first && self.is_over(ends) {
            self.forget(ends);
        }
        match self.connections.get(&ends) {
            Some(Connection::Opening { .. }) => {
                if flags & RESET != 0 {
                    self.connections.remove(&ends);
                }
                return;
            }
            Some(Connection::Open { .. }) => {}
            None if is_first => {
                if let Some(connection) = self.open(ends, outward.bytes, now, outside) {
                    self.connections.insert(ends, connection);
                    return;
                }
            }
            None => {}
        }
        // What belongs to no connection is answered with a reset.
        self.pass_in(outward.bytes, now);
    }

    fn open(
        &mut self,
        (_, to): Ends,
        first: &[u8],
        now: Duration,
        outside: &mut Outside,
    ) -> Option<Connection> {
        let is_opening =
            |connection: &&Connection| matches!(connection, Connection::Opening { .. });
        if self.connections.values().filter(is_opening).count() >= MAX_CONNECTING {
            return None;
        }
        self.make_room()?;
        let to = outside.find(to)?;
        let socket = socket2::Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP)).ok()?;
        socket.set_nonblocking(true).ok()?;
        // Usually the error says that it is not done yet. What is missing here
        // ends with `opened` or its time.
        if let Err(error) = socket.connect(&to.into())
            && matches!(
                error.kind(),
                ErrorKind::NetworkUnreachable
                    | ErrorKind::HostUnreachable
                    | ErrorKind::NetworkDown
                    | ErrorKind::AddrNotAvailable
                    | ErrorKind::PermissionDenied
                    | ErrorKind::ConnectionRefused
            )
        {
            return None;
        }
        Some(Connection::Opening {
            socket,
            to,
            first: first.to_vec(),
            until: now + CONNECT_TIME,
        })
    }

    /// None if there are too many connections
    fn make_room(&mut self) -> Option<()> {
        if self.connections.len() >= MAX_CONNECTIONS {
            let mut all = self.connections.keys().copied();
            let over = all.find(|ends| self.is_over(*ends))?;
            self.forget(over);
        }
        Some(())
    }

    /// Connects somebody on this computer or at home with a port of the guest, who
    /// sees the gateway as the caller. Returns None if there are too many of them.
    pub fn call(
        &mut self,
        stream: TcpStream,
        to: u16,
        is_neighbour: bool,
        now: Duration,
    ) -> Option<()> {
        /// Those that are for everybody (RFC 6335)
        const FIRST_PORT: u16 = 49152;
        let is_calling = |connection: &&Connection| {
            matches!(connection, Connection::Open { inner, .. }
                if self.sockets.get::<Socket>(*inner).state() == State::SynSent)
        };
        let mut most = MAX_CONNECTING;
        if is_neighbour {
            most = MAX_NEIGHBOURS_CONNECTING;
            let is_theirs = |connection: &&Connection| {
                matches!(
                    connection,
                    Connection::Open {
                        is_neighbour: true,
                        ..
                    }
                )
            };
            if self.connections.values().filter(is_theirs).count() >= MAX_NEIGHBOURS {
                return None;
            }
        }
        if self.connections.values().filter(is_calling).count() >= most {
            return None;
        }
        self.make_room()?;
        let gateway = self.gateway;
        // More ports than connections, so one is free.
        let ends = loop {
            self.last_port = self.last_port.wrapping_add(1).max(FIRST_PORT);
            let ends = (to, SocketAddrV4::new(gateway, self.last_port));
            if !self.connections.contains_key(&ends) {
                break ends;
            }
        };
        let mut inner = new_socket();
        inner.set_timeout(Some(ANSWER_TIME));
        let from = (gateway, self.last_port);
        let guest = Ipv4Addr::from(self.cable.ip);
        inner
            .connect(self.interface.context(), (guest, to), from)
            .ok()?;
        self.add(ends, stream, inner, is_neighbour);
        self.poll(now);
        Some(())
    }

    /// Ends what others at home began, at once. The guest hears of it with the next
    /// [`Tcp::work`].
    pub fn send_neighbours_away(&mut self) {
        for connection in self.connections.values_mut() {
            if let Connection::Open {
                stream,
                inner,
                is_neighbour: true,
                ..
            } = connection
            {
                // Fails if they are gone already.
                _ = stream.shutdown(Shutdown::Both);
                self.sockets.get_mut::<Socket>(*inner).abort();
            }
        }
    }

    /// Both sides have finished, and it only waits for late packets.
    fn is_over(&self, ends: Ends) -> bool {
        let Some(Connection::Open { inner, .. }) = self.connections.get(&ends) else {
            return false;
        };
        let state = self.sockets.get::<Socket>(*inner).state();
        matches!(state, State::TimeWait | State::Closed)
    }

    fn forget(&mut self, ends: Ends) {
        if let Some(Connection::Open { inner, .. }) = self.connections.remove(&ends) {
            self.sockets.remove(inner);
        }
        self.cable.sent.remove(&ends);
    }

    fn pass_in(&mut self, packet: &[u8], now: Duration) {
        self.cable.incoming = Some(packet.to_vec());
        self.poll(now);
    }

    fn poll(&mut self, now: Duration) {
        self.interface
            .poll(instant(now), &mut self.cable, &mut self.sockets);
    }

    /// Moves everything that can be moved now. Returns whether there was
    /// something.
    pub fn work(&mut self, now: Duration) -> bool {
        let mut has_moved = false;
        let all: Vec<Ends> = self.connections.keys().copied().collect();
        for ends in all {
            match self.connections.get_mut(&ends) {
                Some(Connection::Opening {
                    socket, to, until, ..
                }) => match opened(socket, *to) {
                    None if now < *until => {}
                    result => {
                        self.finish_opening(ends, result == Some(true), now);
                        has_moved = true;
                    }
                },
                Some(Connection::Open {
                    stream,
                    inner,
                    is_read,
                    is_written,
                    ..
                }) => {
                    let inner = self.sockets.get_mut::<Socket>(*inner);
                    if inner.state() != State::SynSent {
                        inner.set_timeout(Some(GIVE_UP));
                    }
                    has_moved |= exchange(stream, inner, is_read, is_written);
                }
                None => {}
            }
        }
        self.poll(now);
        let sockets = &self.sockets;
        // A closed one still has its ends until it has told the guest.
        let is_done = |connection: &Connection| {
            matches!(connection, Connection::Open { inner, .. }
                if sockets.get::<Socket>(*inner).remote_endpoint().is_none())
        };
        let done: Vec<Ends> = self
            .connections
            .iter()
            .filter(|(_, connection)| is_done(connection))
            .map(|(ends, _)| *ends)
            .collect();
        done.into_iter().for_each(|ends| self.forget(ends));
        has_moved
    }

    /// Lets the guest know whether it is connected.
    fn finish_opening(&mut self, ends: Ends, is_connected: bool, now: Duration) {
        let Some(Connection::Opening { socket, first, .. }) = self.connections.remove(&ends) else {
            return;
        };
        if !is_connected {
            return self.pass_in(&first, now);
        }
        let stream = TcpStream::from(socket);
        let mut inner = new_socket();
        let (_, to) = ends;
        let endpoint = IpListenEndpoint {
            addr: Some((*to.ip()).into()),
            port: to.port(),
        };
        inner.listen(endpoint).expect("the port is not zero");
        let inner = self.add(ends, stream, inner, false);
        // It listens for this one packet only.
        self.pass_in(&first, now);
        if self.sockets.get::<Socket>(inner).is_listening() {
            self.forget(ends);
        }
    }

    fn add(
        &mut self,
        ends: Ends,
        stream: TcpStream,
        inner: Socket<'static>,
        is_neighbour: bool,
    ) -> SocketHandle {
        // The sender has decided already what to send together.
        _ = stream.set_nodelay(true);
        let inner = self.sockets.add(inner);
        self.cable.sent.insert(ends, None);
        self.connections.insert(
            ends,
            Connection::Open {
                stream,
                inner,
                is_read: false,
                is_written: false,
                is_neighbour,
            },
        );
        inner
    }

    /// When the guest has to hear something again
    pub fn next_event(&mut self, now: Duration) -> Option<Duration> {
        let next = self.interface.poll_at(instant(now), &self.sockets)?;
        Some(Duration::from_micros(next.total_micros().max(0) as u64))
    }

    /// Frames that end all connections, for a guest that goes on without them
    pub fn resets(&self) -> Vec<Vec<u8>> {
        self.cable.resets()
    }
}

/// Our end of the guest's network, with one address. The guest can have one of
/// another network.
pub fn new_interface(address: Ipv4Addr, cable: &mut Cable) -> Interface {
    let mut config = Config::new(HardwareAddress::Ip);
    // Nobody should guess the numbers of a connection.
    config.random_seed = RandomState::new().hash_one(0);
    let mut interface = Interface::new(config, cable, Instant::ZERO);
    interface.update_ip_addrs(|own| {
        own.push(IpCidr::new(address.into(), 24))
            .expect("there is room for one");
    });
    interface
        .routes_mut()
        .add_default_ipv4_route(address)
        .expect("there is room for one");
    interface
}

pub fn new_socket() -> Socket<'static> {
    let buffer = || SocketBuffer::new(vec![0; BUFFER]);
    let mut inner = Socket::new(buffer(), buffer());
    inner.set_nagle_enabled(false);
    inner.set_keep_alive(Some(KEEP_ALIVE));
    inner.set_timeout(Some(GIVE_UP));
    inner
}

/// Whether the connection is there. None if that is not known yet
fn opened(socket: &socket2::Socket, to: SocketAddrV4) -> Option<bool> {
    if !matches!(socket.take_error(), Ok(None)) {
        return Some(false);
    }
    match socket.peer_addr() {
        // It cannot be anybody else. But this is what everything depends on.
        Ok(peer) if peer.as_socket() != Some(SocketAddr::V4(to)) => Some(false),
        // If nobody listens at a port of this computer, the system can choose the
        // same one for us, and we would speak with ourselves.
        Ok(peer) => {
            // Windows can know the other end a moment before it lets anybody read. Elsewhere,
            // looking would take away the error of an end that is gone already.
            let first = || socket.peek(&mut [MaybeUninit::uninit()]);
            let is_early = |error: Error| error.kind() == ErrorKind::NotConnected;
            if cfg!(windows) && first().is_err_and(is_early) {
                return None;
            }
            let own = socket.local_addr();
            Some(own.is_ok_and(|own| own.as_socket() != peer.as_socket()))
        }
        Err(error) if error.kind() == ErrorKind::NotConnected => None,
        Err(_) => Some(false),
    }
}

/// The other end of a connection of the guest. No function may wait: what cannot
/// be done now is [`ErrorKind::WouldBlock`]. Reading nothing means that nothing
/// more comes. Any other error ends the connection.
pub trait Stream: Read + Write + Send {
    /// The guest sends nothing more.
    fn finish(&mut self);
}

impl Stream for TcpStream {
    fn finish(&mut self) {
        // Fails if the other side is gone already.
        _ = self.shutdown(Shutdown::Write);
    }
}

/// Moves data between the other end and the guest's socket. A buffer that is full
/// makes the sender wait. Returns whether something moved.
pub fn exchange(
    stream: &mut dyn Stream,
    inner: &mut Socket,
    is_read: &mut bool,
    is_written: &mut bool,
) -> bool {
    enum Step {
        Moved,
        Wait,
        End,
        Fail,
    }
    let step = |result: std::io::Result<usize>| match result {
        Ok(0) => (0, Step::End),
        Ok(count) => (count, Step::Moved),
        Err(error) => match error.kind() {
            ErrorKind::WouldBlock => (0, Step::Wait),
            ErrorKind::Interrupted => (0, Step::Moved),
            _ => (0, Step::Fail),
        },
    };
    let mut has_moved = false;
    // Each loop ends, because only this function empties or fills the buffer.
    while inner.can_recv() {
        match inner.recv(|data| step(stream.write(data))) {
            Ok(Step::Moved) => has_moved = true,
            Ok(Step::Wait) => break,
            Ok(Step::End | Step::Fail) | Err(_) => {
                inner.abort();
                return true;
            }
        }
    }
    let has_guest_finished = matches!(
        inner.state(),
        State::CloseWait | State::LastAck | State::Closing | State::TimeWait
    );
    if has_guest_finished && inner.recv_queue() == 0 && !*is_written {
        *is_written = true;
        has_moved = true;
        stream.finish();
    }
    while !*is_read && inner.can_send() {
        match inner.send(|room| step(stream.read(room))) {
            Ok(Step::Moved) => has_moved = true,
            Ok(Step::Wait) => break,
            Ok(Step::End) => {
                *is_read = true;
                has_moved = true;
                inner.close();
            }
            Ok(Step::Fail) | Err(_) => {
                inner.abort();
                return true;
            }
        }
    }
    has_moved
}

pub fn instant(time: Duration) -> Instant {
    Instant::from_micros(time.as_micros() as i64)
}

pub fn ports(segment: &[u8]) -> Option<[u16; 2]> {
    Some([u16_at(segment, 0)?, u16_at(segment, 2)?])
}

/// What the guest expects next from the other side, and what the other side
/// expects from it
type Numbers = (u32, u32);

fn reset(cable: &Cable, (port, from): Ends, (number, expected): Numbers) -> Vec<u8> {
    let mut segment = [from.port().to_be_bytes(), port.to_be_bytes()].concat();
    segment.extend(number.to_be_bytes());
    segment.extend(expected.to_be_bytes());
    // Length of the header, flags, and nothing else
    segment.extend([
        (HEADER as u8 / 4) << 4,
        RESET | ACKNOWLEDGE,
        0,
        0,
        0,
        0,
        0,
        0,
    ]);
    let mut packet = Ipv4 {
        from: from.ip().octets(),
        to: cable.ip,
        protocol: TCP,
        data: &[],
    };
    let sum = checksum([&packet.pseudo_header(segment.len())[..], &segment]);
    segment[16..18].copy_from_slice(&sum.to_be_bytes());
    packet.data = &segment;
    gateway::to_guest(cable.guest, TYPE_IP, &packet.build())
}

/// Between the guest and our TCP
pub struct Cable {
    /// The guest's address and its card
    pub ip: Ip,
    pub guest: MacAddress,
    /// Frames for the guest
    pub waiting: VecDeque<Vec<u8>>,
    /// A packet from the guest
    pub incoming: Option<Vec<u8>>,
    /// For every open connection, once the guest was sent something
    pub sent: BTreeMap<Ends, Option<Numbers>>,
}

impl Cable {
    pub fn new(ip: Ip) -> Self {
        Self {
            ip,
            guest: MacAddress::default(),
            waiting: VecDeque::new(),
            incoming: None,
            sent: BTreeMap::new(),
        }
    }

    pub fn is_full(&self) -> bool {
        self.waiting.len() >= MAX_WAITING
    }

    /// Whether the guest has sent something. Until then, packets for it are lost.
    pub fn is_guest_known(&self) -> bool {
        self.guest != MacAddress::default()
    }

    /// Frames that end all connections
    pub fn resets(&self) -> Vec<Vec<u8>> {
        let sent = self.sent.iter();
        sent.filter_map(|(ends, sent)| Some(reset(self, *ends, (*sent)?)))
            .collect()
    }

    /// Remembers what a packet for the guest says.
    fn note(&mut self, packet: &[u8]) {
        let Some(packet) = Ipv4::parse(packet) else {
            return;
        };
        let segment = packet.data;
        let numbers = |at| array_at(segment, at).map(u32::from_be_bytes);
        let (Some([from, to]), Some(number), Some(expected)) =
            (ports(segment), numbers(4), numbers(8))
        else {
            return;
        };
        let from = SocketAddrV4::new(packet.from.into(), from);
        let (Some(sent), Some(&[offset, flags])) =
            (self.sent.get_mut(&(to, from)), segment[12..].first_chunk())
        else {
            return;
        };
        let data = segment.len().saturating_sub(usize::from(offset >> 4) * 4) as u32;
        let marks = u32::from(flags & FINISH != 0) + u32::from(flags & SYNCHRONIZE != 0);
        let next = number.wrapping_add(data + marks);
        // Something can be sent again.
        let is_later = |old: u32| next.wrapping_sub(old) as i32 >= 0;
        let next = match *sent {
            Some((old, _)) if !is_later(old) => old,
            _ => next,
        };
        *sent = Some((next, expected));
    }
}

impl Device for Cable {
    type RxToken<'a> = Incoming;
    type TxToken<'a> = Room<'a>;

    fn receive(&mut self, _: Instant) -> Option<(Incoming, Room<'_>)> {
        // Also if no more frames can wait: it may say that the guest has room again,
        // which it says only once.
        let packet = self.incoming.take()?;
        Some((Incoming(packet), Room(self)))
    }

    fn transmit(&mut self, _: Instant) -> Option<Room<'_>> {
        (!self.is_full()).then_some(Room(self))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut capabilities = DeviceCapabilities::default();
        capabilities.medium = Medium::Ip;
        capabilities.max_transmission_unit = MAX_PACKET_BYTES;
        capabilities
    }
}

pub struct Incoming(Vec<u8>);

impl phy::RxToken for Incoming {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, read: F) -> R {
        read(&self.0)
    }
}

/// For one more frame
pub struct Room<'a>(&'a mut Cable);

impl phy::TxToken for Room<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, length: usize, write: F) -> R {
        let mut packet = vec![0; length];
        let result = write(&mut packet);
        let Self(cable) = self;
        cable.note(&packet);
        // Only an answer can come when no more frames can wait. It is lost then, or
        // the guest could fill our memory.
        if cable.is_guest_known() && !cable.is_full() {
            let frame = gateway::to_guest(cable.guest, TYPE_IP, &packet);
            cable.waiting.push_back(frame);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_connection_with_ourselves_is_none() {
        let socket = socket2::Socket::new(Domain::IPV4, Type::STREAM, None).unwrap();
        let any = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0);
        socket.bind(&any.into()).unwrap();
        let own = socket.local_addr().unwrap().as_socket_ipv4().unwrap();
        // Not every system allows it.
        if socket.connect(&own.into()).is_ok() {
            // As every socket here: looking at it must not wait for something to read.
            socket.set_nonblocking(true).unwrap();
            assert_eq!(opened(&socket, own), Some(false));
        }
    }
}
