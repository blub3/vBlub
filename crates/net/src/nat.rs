//! A network that leads to the internet, but only from the guest's side.

use crate::{
    Addresses, HomeNetwork, MAX_FRAME_BYTES, Network,
    forward::{Forward, Home},
    gateway::{self, Outward, Reply, Side},
    isolated::{restore_frames, save_frames},
    names::Names,
    outside::Outside,
    packet::{TCP, TYPE_IP, UDP, Udp},
    tcp::{Ends, Tcp},
};
use socket2::{Domain, Protocol, Socket, Type};
use std::{
    collections::BTreeMap,
    io::{self, Write as _},
    net::{SocketAddrV4, UdpSocket},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};
use vblub_state::{Reader, State, StateError, Writer};

/// How often to look at the host's sockets while something moves
const LOOK: Duration = Duration::from_millis(2);
/// The longer nothing moved, the less often: the next look is after this part
/// of the quiet time, so that no answer comes much later than it could.
const QUIET_SHARE: u32 = 8;
const LAST_LOOK: Duration = Duration::from_millis(50);
/// No event is nearer than this.
pub const SHORTEST: Duration = Duration::from_micros(100);

const MAX_PAIRS: usize = 64;
/// Nobody says when an exchange over UDP is over.
const SILENCE: Duration = Duration::from_secs(60);
/// Longer datagrams would have to be sent in pieces.
const MAX_DATAGRAM: usize = 1472;

/// Passes the guest's connections on as those of an ordinary program.
///
/// The guest is not trusted: it reaches public addresses only, never the host
/// or its neighbours. Nobody can begin a conversation with the guest, except for
/// programs on this computer through the ports of [`Nat::forward`], and for the
/// network at home after [`Nat::open_to`].
///
/// With [`Nat::to_host`], it is a network with this computer instead of the
/// internet.
pub struct Nat {
    side: Side,
    outside: Outside,
    tcp: Tcp,
    /// One for the guest's port and whom it speaks to
    pairs: BTreeMap<Ends, Pair>,
    names: Names,
    forwards: Vec<Forward>,
    home: Option<Home>,
    /// When to look at everything again
    next: Option<Duration>,
    /// When something came or went last
    moved: Duration,
}

/// A socket that hears one address only
struct Pair {
    socket: UdpSocket,
    /// When something was sent or received last
    used: Duration,
}

impl Default for Nat {
    fn default() -> Self {
        Self::new()
    }
}

impl Nat {
    pub fn new() -> Self {
        Self::with(&Addresses::default())
    }

    pub fn with(addresses: &Addresses) -> Self {
        Self::build(addresses, Outside::default())
    }

    /// Leads to nothing but some TCP ports of 127.0.0.1, which the guest finds at
    /// its router. Each comes with the port that the guest uses, and ours.
    ///
    /// Programs that listen there often trust whoever comes, because only this
    /// computer can. So a person has to choose each. They are not in a saved
    /// state: what was taken away stays away.
    pub fn to_host(addresses: &Addresses, ports: &[(u16, u16)]) -> Self {
        let router = addresses.side().gateway.into();
        Self::build(addresses, Outside::only_host(router, ports))
    }

    fn build(addresses: &Addresses, outside: Outside) -> Self {
        let side = addresses.side();
        Self {
            outside,
            tcp: Tcp::new(&side),
            side,
            pairs: BTreeMap::new(),
            names: Names::new(),
            forwards: Vec::new(),
            home: None,
            next: None,
            moved: Duration::ZERO,
        }
    }

    /// Lets programs on this computer reach a port of the guest by one of
    /// ours. Fails if somebody has ours already.
    pub fn forward(&mut self, port: u16, to: u16) -> io::Result<()> {
        self.forwards.push(Forward::new(port, to)?);
        self.next = Some(Duration::ZERO);
        Ok(())
    }

    /// Opens all forwarded ports to a network, whenever this computer is in it.
    /// Returns a problem that a person should know; the ports are for this
    /// computer in any case.
    pub fn open_to(&mut self, network: HomeNetwork) -> Option<String> {
        self.open(Home::new(network))
    }

    fn open(&mut self, mut home: Home) -> Option<String> {
        let problem = home.follow(&mut self.forwards, Duration::ZERO);
        let problem = problem.or_else(|| (!home.is_near()).then(|| home.closed()));
        self.home = Some(home);
        problem
    }

    /// Takes back [`Nat::open_to`], also for those who are connected. This computer
    /// still reaches the forwarded ports.
    pub fn close_to_home(&mut self) {
        self.home = None;
        for forward in &mut self.forwards {
            forward.close_to_home();
        }
        self.tcp.send_neighbours_away();
        self.next = Some(Duration::ZERO);
    }

    /// Leads those who came to the guest. Returns whether there was somebody.
    fn receive_visitors(&mut self, now: Duration) -> bool {
        let mut has_moved = false;
        for forward in &self.forwards {
            while let Some(stream) = forward.accept() {
                has_moved = true;
                // One too many is sent away.
                self.tcp.call(stream, forward.to, false, now);
            }
        }
        if let Some(home) = &mut self.home {
            if let Some(change) = home.follow(&mut self.forwards, now) {
                // Nobody may be there any more who reads it.
                _ = writeln!(io::stderr(), "[{change}]");
            }
            for forward in &self.forwards {
                while let Some(stream) = forward.accept_neighbour(home.network) {
                    has_moved = true;
                    self.tcp.call(stream, forward.to, true, now);
                }
            }
        }
        // Our packets need the address of the card. TCP repeats what gets lost
        // until it is known.
        if has_moved && !self.tcp.cable.is_guest_known() {
            self.tcp
                .cable
                .waiting
                .push_back(gateway::find_guest(&self.side));
        }
        has_moved
    }

    fn send_datagram(&mut self, outward: &Outward, now: Duration) {
        let packet = &outward.packet;
        let Some(datagram) = Udp::parse(packet) else {
            return;
        };
        let to = SocketAddrV4::new(packet.to.into(), datagram.to);
        let ends = (datagram.from, to);
        if !self.pairs.contains_key(&ends) {
            let Some(to) = self.outside.find_for_datagram(to) else {
                return;
            };
            let Ok(socket) = connect(to) else {
                return;
            };
            if self.pairs.len() >= MAX_PAIRS
                && let Some((&oldest, _)) = self.pairs.iter().min_by_key(|(_, pair)| pair.used)
            {
                self.pairs.remove(&oldest);
            }
            self.pairs.insert(ends, Pair { socket, used: now });
        }
        if let Some(pair) = self.pairs.get_mut(&ends) {
            pair.used = now;
            // It may get lost, as everywhere.
            _ = pair.socket.send(datagram.data);
        }
    }

    fn receive_datagrams(&mut self, now: Duration) {
        let cable = &mut self.tcp.cable;
        self.pairs.retain(|(port, from), pair| {
            let mut data = [0; MAX_DATAGRAM + 1];
            while !cable.is_full() {
                match pair.socket.recv(&mut data) {
                    Ok(length) => {
                        pair.used = now;
                        if length > MAX_DATAGRAM {
                            continue;
                        }
                        let datagram = Udp {
                            from: from.port(),
                            to: *port,
                            data: &data[..length],
                        };
                        let packet = datagram.build(from.ip().octets(), self.side.guest);
                        let frame = gateway::to_guest(cable.guest, TYPE_IP, &packet);
                        cable.waiting.push_back(frame);
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    // For example, nobody is there. The guest may try again.
                    Err(_) => return false,
                }
            }
            now < pair.used + SILENCE
        });
    }

    fn work(&mut self, now: Duration) {
        let has_moved = self.receive_visitors(now) | self.tcp.work(now);
        self.receive_datagrams(now);
        while !self.tcp.cable.is_full()
            && let Some(frame) = self.names.next()
        {
            self.tcp.cable.waiting.push_back(frame);
        }
        if has_moved || !self.tcp.cable.waiting.is_empty() {
            self.moved = now;
        }
        let is_idle = self.forwards.is_empty()
            && self.tcp.is_idle()
            && self.pairs.is_empty()
            && self.names.is_idle();
        self.next = (!is_idle).then(|| {
            let look = next_look(now, self.moved);
            let event = self.tcp.next_event(now).unwrap_or(look);
            event.clamp(now + SHORTEST, look)
        });
    }
}

/// When to look at the host's sockets again, if something `moved` last then
pub fn next_look(now: Duration, moved: Duration) -> Duration {
    let quiet = now.saturating_sub(moved) / QUIET_SHARE;
    now + quiet.clamp(LOOK, LAST_LOOK)
}

fn connect(to: SocketAddrV4) -> io::Result<UdpSocket> {
    // It gets its port when it is connected. With one before that, it would
    // hear anybody for a moment.
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_nonblocking(true)?;
    socket.connect(&to.into())?;
    Ok(socket.into())
}

impl Network for Nat {
    fn send(&mut self, frame: &[u8], now: Duration) {
        if frame.len() > MAX_FRAME_BYTES {
            return;
        }
        if let Some(card) = gateway::guest_card(frame, self.side.guest) {
            self.tcp.cable.guest = card;
        }
        let answer = match gateway::answer(frame, &self.side) {
            Some(Reply::Frame(frame)) => Some(frame),
            Some(Reply::Question(question)) if self.outside.has_names() => self.names.ask(question),
            Some(Reply::Question(question)) => Some(question.unknown()),
            Some(Reply::Outward(outward)) => {
                match outward.packet.protocol {
                    TCP => self.tcp.send(&outward, now, &mut self.outside),
                    UDP => self.send_datagram(&outward, now),
                    _ => {}
                }
                None
            }
            None => None,
        };
        if !self.tcp.cable.is_full() {
            self.tcp.cable.waiting.extend(answer);
        }
        self.next = Some(now);
        self.moved = now;
    }

    fn receive(&mut self, now: Duration) -> Option<Vec<u8>> {
        if self.tcp.cable.waiting.is_empty() && self.next.is_some_and(|next| next <= now) {
            self.work(now);
        }
        self.tcp.cable.waiting.pop_front()
    }

    fn next_event(&self) -> Option<Duration> {
        if self.tcp.cable.waiting.is_empty() {
            self.next
        } else {
            Some(Duration::ZERO)
        }
    }
}

/// A [`Nat`] that somebody can still close while the machine has it. That works
/// at once, also if the machine is paused and never asks for a frame.
#[derive(Clone)]
pub struct SharedNat(Arc<Mutex<Nat>>);

impl SharedNat {
    pub fn new(nat: Nat) -> Self {
        Self(Arc::new(Mutex::new(nat)))
    }

    fn lock(&self) -> MutexGuard<'_, Nat> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// See [`Nat::close_to_home`]
    pub fn close_to_home(&self) {
        self.lock().close_to_home();
    }
}

impl Network for SharedNat {
    fn send(&mut self, frame: &[u8], now: Duration) {
        self.lock().send(frame, now);
    }

    fn receive(&mut self, now: Duration) -> Option<Vec<u8>> {
        self.lock().receive(now)
    }

    fn next_event(&self) -> Option<Duration> {
        self.lock().next_event()
    }
}

impl State for SharedNat {
    fn save(&self, to: &mut Writer) {
        self.lock().save(to);
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        self.lock().restore(from)
    }
}

/// Sockets cannot be saved. The guest learns after a restore that its
/// connections are gone, instead of waiting for them.
impl State for Nat {
    fn save(&self, to: &mut Writer) {
        let resets = self.tcp.resets();
        let frames: Vec<_> = self.tcp.cable.waiting.iter().chain(&resets).collect();
        save_frames(frames.into_iter(), to);
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        let waiting = restore_frames(from)?;
        self.tcp = Tcp::new(&self.side);
        self.tcp.cable.waiting = waiting;
        self.pairs.clear();
        self.names.forget();
        self.next = (!self.forwards.is_empty()).then_some(Duration::ZERO);
        self.moved = Duration::ZERO;
        if let Some(home) = &mut self.home {
            home.look_now();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
