//! A guest for the tests of this crate: another TCP of smoltcp at the other end
//! of a network.

use crate::{
    Addresses, MAX_FRAME_BYTES, Network,
    gateway::{self, Side},
    packet::Udp,
};
use smoltcp::{
    iface::{Config, Interface, SocketHandle, SocketSet},
    phy::{Device, DeviceCapabilities, Medium, RxToken, TxToken},
    socket::tcp::{Socket, SocketBuffer, State as TcpState},
    time::Instant,
    wire::{HardwareAddress, IpCidr},
};
use std::{collections::VecDeque, net::Ipv4Addr, thread, time::Duration};

pub const MAC: [u8; 6] = [2, 0, 0, 1, 2, 3];
const GATEWAY_MAC: [u8; 6] = *b"\x02vBlub";

pub struct Wire {
    pub network: Box<dyn Network>,
    side: Side,
    pub now: Duration,
    /// Packets that the guest has got
    pub got: VecDeque<Vec<u8>>,
}

pub struct Rx(Vec<u8>);
pub struct Tx<'a>(&'a mut Wire);

impl RxToken for Rx {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, read: F) -> R {
        read(&self.0)
    }
}

impl TxToken for Tx<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, length: usize, write: F) -> R {
        let mut packet = vec![0; length];
        let result = write(&mut packet);
        self.0.network.send(&frame(&packet), self.0.now);
        result
    }
}

impl Device for Wire {
    type RxToken<'a> = Rx;
    type TxToken<'a> = Tx<'a>;

    fn receive(&mut self, _: Instant) -> Option<(Rx, Tx<'_>)> {
        let packet = self.got.pop_front()?;
        Some((Rx(packet), Tx(self)))
    }

    fn transmit(&mut self, _: Instant) -> Option<Tx<'_>> {
        Some(Tx(self))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut capabilities = DeviceCapabilities::default();
        capabilities.medium = Medium::Ip;
        capabilities.max_transmission_unit = 1500;
        capabilities
    }
}

pub struct Guest {
    pub wire: Wire,
    interface: Interface,
    pub sockets: SocketSet<'static>,
    port: u16,
}

impl Guest {
    pub fn new(network: impl Network + 'static) -> Self {
        Self::with(network, &Addresses::default())
    }

    pub fn with(network: impl Network + 'static, addresses: &Addresses) -> Self {
        let side = addresses.side();
        let (own, router) = (Ipv4Addr::from(side.guest), Ipv4Addr::from(side.gateway));
        let mut wire = Wire {
            side,
            network: Box::new(network),
            now: Duration::ZERO,
            got: VecDeque::new(),
        };
        let config = Config::new(HardwareAddress::Ip);
        let mut interface = Interface::new(config, &mut wire, Instant::ZERO);
        interface.update_ip_addrs(|list| {
            list.push(IpCidr::new(own.into(), 24)).unwrap();
        });
        interface
            .routes_mut()
            .add_default_ipv4_route(router)
            .unwrap();
        Self {
            wire,
            interface,
            sockets: SocketSet::new(vec![]),
            port: 50000,
        }
    }

    pub fn connect(&mut self, to: Ipv4Addr, port: u16) -> SocketHandle {
        let buffer = || SocketBuffer::new(vec![0; 60000]);
        let mut socket = Socket::new(buffer(), buffer());
        self.port += 1;
        socket
            .connect(self.interface.context(), (to, port), self.port)
            .unwrap();
        self.sockets.add(socket)
    }

    pub fn listen(&mut self, port: u16) -> SocketHandle {
        let buffer = || SocketBuffer::new(vec![0; 60000]);
        let mut socket = Socket::new(buffer(), buffer());
        socket.listen(port).unwrap();
        self.sockets.add(socket)
    }

    pub fn socket(&mut self, handle: SocketHandle) -> &mut Socket<'static> {
        self.sockets.get_mut(handle)
    }

    /// A millisecond passes.
    pub fn step(&mut self) {
        thread::sleep(Duration::from_millis(1));
        self.pass();
    }

    /// The same without waiting, if no part of this computer has to answer
    pub fn pass(&mut self) {
        self.wire.now += Duration::from_millis(1);
        self.poll();
        if self
            .wire
            .network
            .next_event()
            .is_some_and(|next| next <= self.wire.now)
        {
            while let Some(frame) = self.wire.network.receive(self.wire.now) {
                assert!(frame.len() <= MAX_FRAME_BYTES);
                if frame == gateway::find_guest(&self.wire.side) {
                    let answer = arp_answer(&self.wire.side);
                    self.wire.network.send(&answer, self.wire.now);
                    continue;
                }
                assert_eq!(frame[..14], [&MAC[..], &GATEWAY_MAC, &[8, 0]].concat());
                self.wire.got.push_back(frame[14..].to_vec());
            }
            let next = self.wire.network.next_event();
            assert!(next.is_none_or(|next| next > self.wire.now));
        }
        self.poll();
    }

    pub fn poll(&mut self) {
        let now = Instant::from_micros(self.wire.now.as_micros() as i64);
        self.interface.poll(now, &mut self.wire, &mut self.sockets);
    }

    pub fn wait(&mut self, what: &str, mut is_done: impl FnMut(&mut Self) -> bool) {
        for _ in 0..10_000 {
            if is_done(self) {
                return;
            }
            self.step();
        }
        panic!("it never happens: {what}");
    }

    pub fn wait_for(&mut self, handle: SocketHandle, state: TcpState) {
        self.wait(&format!("{state}"), |guest| {
            guest.socket(handle).state() == state
        });
    }
}

pub fn frame(packet: &[u8]) -> Vec<u8> {
    [&GATEWAY_MAC[..], &MAC, &[8, 0], packet].concat()
}

pub fn datagram(to: Ipv4Addr, ports: [u16; 2], data: &[u8]) -> Vec<u8> {
    let datagram = Udp {
        from: ports[0],
        to: ports[1],
        data,
    };
    frame(&datagram.build(gateway::GUEST, to.octets()))
}

/// What the guest says when somebody looks for its card
fn arp_answer(side: &Side) -> Vec<u8> {
    let answer = [&[0, 1, 8, 0, 6, 4, 0, 2][..], &MAC, &side.guest].concat();
    let to = [&GATEWAY_MAC[..], &side.gateway].concat();
    [&GATEWAY_MAC[..], &MAC, &[8, 6], &answer, &to].concat()
}

pub fn pattern(length: usize) -> Vec<u8> {
    (0..length).map(|at| (at * 7 + at / 251) as u8).collect()
}
