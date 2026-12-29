use super::*;
use crate::{
    Isolated, Nat,
    gateway::GUEST,
    tcp::MAX_WAITING,
    test_guest::{Guest, MAC, datagram, frame, pattern},
};
use std::{
    io::{self, ErrorKind, Read, Write},
    net::Ipv4Addr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use vblub_state::testing;

const HERE: Ipv4Addr = Ipv4Addr::new(10, 0, 2, 4);
const PORT: u16 = 548;

/// Returns what it gets, and counts who is there.
#[derive(Clone, Default)]
struct Echo {
    present: Arc<AtomicUsize>,
    ever: Arc<AtomicUsize>,
}

struct Talk {
    data: VecDeque<u8>,
    is_finished: bool,
    present: Arc<AtomicUsize>,
}

/// It holds only a little, so the guest has to wait.
const ROOM: usize = 10_000;

impl Service for Echo {
    fn accept(&mut self) -> Box<dyn Stream> {
        self.present.fetch_add(1, Ordering::Relaxed);
        self.ever.fetch_add(1, Ordering::Relaxed);
        Box::new(Talk {
            data: VecDeque::new(),
            is_finished: false,
            present: self.present.clone(),
        })
    }
}

impl Echo {
    fn present(&self) -> usize {
        self.present.load(Ordering::Relaxed)
    }
}

impl Drop for Talk {
    fn drop(&mut self) {
        self.present.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Read for Talk {
    fn read(&mut self, room: &mut [u8]) -> io::Result<usize> {
        if self.data.is_empty() && !self.is_finished {
            return Err(ErrorKind::WouldBlock.into());
        }
        self.data.read(room)
    }
}

impl Write for Talk {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.starts_with(b"fail") {
            return Err(ErrorKind::InvalidData.into());
        }
        let count = data.len().min(ROOM - self.data.len());
        if count == 0 {
            return Err(ErrorKind::WouldBlock.into());
        }
        self.data.extend(&data[..count]);
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Stream for Talk {
    fn finish(&mut self) {
        self.is_finished = true;
    }
}

fn with_echo(network: impl Network + 'static) -> (Guest, Echo) {
    let echo = Echo::default();
    let network = WithService::new(network, PORT, Box::new(echo.clone()));
    (Guest::new(network), echo)
}

#[test]
fn data_pass_both_ways() {
    for is_isolated in [true, false] {
        let (mut guest, echo) = if is_isolated {
            with_echo(Isolated::new())
        } else {
            with_echo(Nat::new())
        };
        let handle = guest.connect(HERE, PORT);
        let data = pattern(1_000_000);
        let (mut sent, mut got) = (0, vec![]);
        guest.wait("everything is back", |guest| {
            let socket = guest.socket(handle);
            if socket.can_send() && sent < data.len() {
                sent += socket.send_slice(&data[sent..]).unwrap();
                if sent == data.len() {
                    socket.close();
                }
            }
            while socket.can_recv() {
                socket
                    .recv(|data| (data.len(), got.extend_from_slice(data)))
                    .unwrap();
            }
            got.len() == data.len()
        });
        assert!(got == data);
        guest.wait_for(handle, TcpState::TimeWait);
        // Nothing is left to look after.
        guest.wait("the network is idle", |guest| {
            guest.wire.now += Duration::from_millis(100);
            guest.wire.network.next_event().is_none()
        });
        assert_eq!(echo.present(), 0);
    }
}

#[test]
fn it_ends_connections_and_has_one_port() {
    let (mut guest, echo) = with_echo(Isolated::new());
    let handle = guest.connect(HERE, PORT);
    guest.wait_for(handle, TcpState::Established);
    guest.socket(handle).send_slice(b"fail").unwrap();
    guest.wait_for(handle, TcpState::Closed);
    assert_eq!(echo.present(), 0);

    let handle = guest.connect(HERE, PORT + 1);
    guest.wait_for(handle, TcpState::Closed);
    // The guest goes away without a goodbye that is polite.
    let handle = guest.connect(HERE, PORT);
    guest.wait("the service has it", |_| echo.present() == 1);
    guest.socket(handle).abort();
    guest.wait("the service lost it", |_| echo.present() == 0);
    assert_eq!(echo.ever.load(Ordering::Relaxed), 2);
}

fn arp(wanted: Ip) -> Vec<u8> {
    let question = [
        &[0, 1, 8, 0, 6, 4, 0, 1][..],
        &MAC,
        &GUEST,
        &[0; 6],
        &wanted,
    ];
    [&[0xff; 6][..], &MAC, &[8, 6], &question.concat()].concat()
}

#[test]
fn the_guest_finds_it_and_the_gateway() {
    let (mut guest, _) = with_echo(Isolated::new());
    let network = &mut guest.wire.network;
    for address in [HERE.octets(), gateway::GATEWAY] {
        network.send(&arp(address), Duration::ZERO);
        let answer = network.receive(Duration::ZERO).unwrap();
        assert_eq!(answer[..12], [MAC, GATEWAY_MAC].concat());
        assert_eq!(answer[28..32], address);
        assert_eq!(network.next_event(), None);
    }
    network.send(&arp([10, 0, 2, 5]), Duration::ZERO);
    assert_eq!(network.receive(Duration::ZERO), None);

    // A question for a name still goes to the gateway, and only there.
    let question = b"\0\x01\x01\0\0\x01\0\0\0\0\0\0\x01a\0\0\x01\0\x01";
    for (to, is_answered) in [(gateway::GATEWAY.into(), true), (HERE, false)] {
        network.send(&datagram(to, [4000, 53], question), Duration::ZERO);
        assert_eq!(network.receive(Duration::ZERO).is_some(), is_answered);
    }
}

/// It finds it through its router, and learns after a restore that the connection
/// is gone.
#[test]
fn a_guest_in_another_network_finds_it() {
    let addresses = Addresses::new([192, 168, 50, 20].into(), None, &[]).unwrap();
    let echo = Echo::default();
    let network = || {
        let isolated = Isolated::with(&addresses);
        WithService::with(isolated, PORT, Box::new(echo.clone()), &addresses)
    };
    let mut guest = Guest::with(network(), &addresses);
    let handle = guest.connect(HERE, PORT);
    guest.wait_for(handle, TcpState::Established);
    guest.socket(handle).send_slice(&pattern(3000)).unwrap();
    guest.wait("data come", |guest| {
        guest.socket(handle).recv_queue() == 3000
    });
    let state = vblub_state::save(&*guest.wire.network);
    let mut other = network();
    vblub_state::restore(&mut other, &state).unwrap();
    guest.wire.network = Box::new(other);
    guest.step();
    assert_eq!(guest.socket(handle).state(), TcpState::Closed);
}

#[test]
fn the_quietest_makes_room() {
    let (mut guest, echo) = with_echo(Isolated::new());
    let mut all = vec![];
    for _ in 0..MAX_CONNECTIONS {
        let handle = guest.connect(HERE, PORT);
        guest.wait_for(handle, TcpState::Established);
        all.push(handle);
    }
    // The first one is the oldest, but it is in use.
    guest.socket(all[0]).send_slice(b"hello").unwrap();
    guest.wait("an answer", |guest| guest.socket(all[0]).recv_queue() == 5);
    let new = guest.connect(HERE, PORT);
    guest.wait_for(new, TcpState::Established);
    guest.wait_for(all[1], TcpState::Closed);
    for handle in [all[0], all[2], all[3]] {
        assert_eq!(guest.socket(handle).state(), TcpState::Established);
    }
    guest.wait("the service knows", |_| echo.present() == MAX_CONNECTIONS);
}

#[test]
fn connections_end_with_a_restore() {
    // The guest goes on with the service or without it.
    for has_service in [true, false] {
        let (mut guest, echo) = with_echo(Isolated::new());
        let handle = guest.connect(HERE, PORT);
        guest.wait_for(handle, TcpState::Established);
        guest.socket(handle).send_slice(&pattern(3000)).unwrap();
        guest.wait("data come", |guest| {
            guest.socket(handle).recv_queue() == 3000
        });
        let state = vblub_state::save(&*guest.wire.network);
        let mut other: Box<dyn Network> = if has_service {
            // It had other connections, which it forgets.
            let (mut guest, _) = with_echo(Isolated::new());
            let handle = guest.connect(HERE, PORT);
            guest.wait_for(handle, TcpState::Established);
            guest.wire.network
        } else {
            Box::new(Isolated::new())
        };
        vblub_state::restore(&mut *other, &state).unwrap();
        assert!(vblub_state::save(&*other) == state);
        guest.wire.network = other;
        assert_eq!(echo.present(), 0);
        guest.step();
        assert_eq!(guest.socket(handle).state(), TcpState::Closed);
        if has_service {
            let handle = guest.connect(HERE, PORT);
            guest.wait_for(handle, TcpState::Established);
        }
    }
}

/// Nonsense with correct checksums gets as far as it can.
#[test]
fn random_frames_do_no_harm() {
    let echo = Echo::default();
    let mut network = WithService::new(Isolated::new(), PORT, Box::new(echo.clone()));
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    let mut random = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 24) as u32
    };
    let mut fetched = 0;
    for count in 0..20_000 {
        let now = Duration::from_micros(count * 250);
        let length = 20 + random() as usize % 60;
        let mut data: Vec<u8> = (0..length).map(|_| random() as u8).collect();
        let mut sent = if random() % 8 == 0 {
            datagram(HERE, [random() as u16, 67], &data)
        } else {
            // A few ports, so that the segments meet
            data[..2].copy_from_slice(&(random() as u16 % 10).to_be_bytes());
            data[2..4].copy_from_slice(&PORT.to_be_bytes());
            if random() % 4 != 0 {
                data[12] = 0x50;
            }
            if random() % 3 == 0 {
                data[13] = SYNCHRONIZE;
            }
            data[16..18].fill(0);
            let mut packet = crate::packet::Ipv4 {
                from: GUEST,
                to: HERE.octets(),
                protocol: TCP,
                data: &[],
            };
            let header = packet.pseudo_header(data.len());
            let sum = crate::packet::checksum([&header[..], &data]);
            data[16..18].copy_from_slice(&sum.to_be_bytes());
            packet.data = &data;
            frame(&packet.build())
        };
        if random() % 8 == 0 {
            sent.truncate(random() as usize % (sent.len() + 1));
        }
        network.send(&sent, now);
        // Sometimes the guest fetches nothing for a while.
        if count / 1000 % 2 == 0 {
            while network.receive(now).is_some() {
                fetched += 1;
            }
            assert!(network.next_event().is_none_or(|next| next > now));
        }
        assert!(network.cable.waiting.len() <= MAX_WAITING);
        assert!(network.connections.len() <= MAX_CONNECTIONS);
        assert_eq!(network.connections.len(), network.sockets.iter().count());
        assert_eq!(network.connections.len(), network.cable.sent.len());
        assert!(echo.present() <= MAX_CONNECTIONS);
    }
    assert!(fetched > 1000);
}

#[test]
fn damaged_states_do_no_harm() {
    let fresh = || WithService::new(Isolated::new(), PORT, Box::new(Echo::default()));
    let mut network = fresh();
    network.send(&arp(HERE.octets()), Duration::ZERO);
    network.send(&arp(gateway::GATEWAY), Duration::ZERO);
    testing::transfer(&network, &mut fresh());
    testing::damage(&network, fresh, |network| {
        while network.receive(Duration::ZERO).is_some() {}
    });
}
