//! The guest is played by another TCP of smoltcp, the internet by sockets on
//! this computer. Nothing here leads out of it.

use super::*;
use crate::{
    Isolated, Near,
    packet::Ipv4,
    test_guest::{Guest, datagram, frame, pattern},
};
use smoltcp::{iface::SocketHandle, socket::tcp::State as TcpState};
use std::{
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr, TcpListener},
    thread,
};
use vblub_state::testing;

/// Any public address. `Outside::is_here` leads it to this computer.
const SERVER: Ipv4Addr = Ipv4Addr::new(93, 184, 215, 14);

fn nat() -> Nat {
    let mut nat = Nat::new();
    nat.outside.is_here = true;
    nat.names = Names::with(|_| vec![]);
    nat
}

fn listen() -> (TcpListener, u16) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

/// A port where nobody listens. A free one would not do: another test can get it, and
/// Windows tries for two seconds before it says that nobody is there. So it belongs to a
/// connection with somebody else: macOS does not answer at one that is only taken.
fn nobody() -> ((socket2::Socket, TcpListener), u16) {
    let (listener, other) = listen();
    let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
    let any = std::net::SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0);
    socket.bind(&any.into()).unwrap();
    let port = socket
        .local_addr()
        .unwrap()
        .as_socket_ipv4()
        .unwrap()
        .port();
    let other = std::net::SocketAddrV4::new(Ipv4Addr::LOCALHOST, other);
    socket.connect(&other.into()).unwrap();
    ((socket, listener), port)
}

#[test]
fn data_pass_both_ways() {
    let (listener, port) = listen();
    // Answers only after the guest has finished, so both ends close alone.
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut data = vec![];
        stream.read_to_end(&mut data).unwrap();
        data.reverse();
        stream.write_all(&data).unwrap();
    });
    let mut guest = Guest::new(nat());
    let handle = guest.connect(SERVER, port);
    let data = pattern(4_000_000);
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
    server.join().unwrap();
    got.reverse();
    assert!(got == data);
    guest.wait_for(handle, TcpState::TimeWait);
    // Nothing is left to look after.
    guest.wait("the network is idle", |guest| {
        guest.wire.now += Duration::from_millis(100);
        guest.wire.network.next_event().is_none()
    });
}

#[test]
fn resets_pass_both_ways() {
    let (listener, port) = listen();
    let mut guest = Guest::new(nat());
    let handle = guest.connect(SERVER, port);
    guest.wait_for(handle, TcpState::Established);
    let (stream, _) = listener.accept().unwrap();
    // Closing with data that were not read is an error for the other side.
    guest.socket(handle).send_slice(b"unread").unwrap();
    (0..20).for_each(|_| guest.step());
    drop(stream);
    guest.wait_for(handle, TcpState::Closed);

    let handle = guest.connect(SERVER, port);
    guest.wait_for(handle, TcpState::Established);
    let (mut stream, _) = listener.accept().unwrap();
    guest.socket(handle).abort();
    (0..20).for_each(|_| guest.step());
    let mut data = [0];
    assert!(matches!(stream.read(&mut data), Ok(0) | Err(_)));

    let (_socket, port) = nobody();
    let handle = guest.connect(SERVER, port);
    guest.wait_for(handle, TcpState::Closed);
}

#[test]
fn host_cannot_be_reached() {
    let (listener, port) = listen();
    listener.set_nonblocking(true).unwrap();
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    socket.set_nonblocking(true).unwrap();
    let udp_port = socket.local_addr().unwrap().port();
    // A test that ended may have had the same port, and its last data come here.
    let own = format!("only of this test, {}", std::process::id());
    let mut guest = Guest::new(Nat::new());
    let mut goals = vec![
        Ipv4Addr::LOCALHOST,
        Ipv4Addr::new(127, 1, 2, 3),
        gateway::GATEWAY.into(),
        Ipv4Addr::new(192, 168, 0, 1),
        Ipv4Addr::new(169, 254, 169, 254),
    ];
    for interface in if_addrs::get_if_addrs().unwrap() {
        if let IpAddr::V4(own) = interface.ip() {
            goals.push(own);
        }
    }
    for goal in goals {
        let handle = guest.connect(goal, port);
        guest.poll();
        guest.wire.network.send(
            &datagram(goal, [4000, udp_port], own.as_bytes()),
            guest.wire.now,
        );
        // At once, so nothing was tried.
        guest.step();
        assert_eq!(guest.socket(handle).state(), TcpState::Closed, "{goal}");
        assert_eq!(guest.wire.network.next_event(), None, "{goal}");
    }
    let would_block = |kind| kind == io::ErrorKind::WouldBlock;
    assert!(would_block(listener.accept().unwrap_err().kind()));
    let mut data = [0; 100];
    let error = loop {
        match socket.recv(&mut data) {
            Ok(length) => assert_ne!(&data[..length], own.as_bytes()),
            Err(error) => break error,
        }
    };
    assert!(would_block(error.kind()));
}

/// A network with a forwarded port, and that port of this computer
fn forwarded(to: u16) -> (Nat, u16) {
    let mut nat = Nat::new();
    nat.forward(0, to).unwrap();
    let port = nat.forwards[0].port();
    (nat, port)
}

#[test]
fn this_computer_reaches_a_forwarded_port() {
    let (nat, port) = forwarded(80);
    let mut guest = Guest::new(nat);
    // Twice: the guest's card is known the second time.
    for _ in 0..2 {
        let handle = guest.listen(80);
        let client = thread::spawn(move || {
            let mut stream = std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            stream.write_all(&pattern(1_000_000)).unwrap();
            stream.shutdown(std::net::Shutdown::Write).unwrap();
            let mut answer = vec![];
            stream.read_to_end(&mut answer).unwrap();
            answer
        });
        let mut got = vec![];
        guest.wait("the client has finished", |guest| {
            let socket = guest.socket(handle);
            while socket.can_recv() {
                socket
                    .recv(|data| (data.len(), got.extend_from_slice(data)))
                    .unwrap();
            }
            socket.state() == TcpState::CloseWait && socket.recv_queue() == 0
        });
        assert!(got == pattern(1_000_000));
        let socket = guest.socket(handle);
        let caller = socket.remote_endpoint().unwrap();
        assert_eq!(caller.addr, Ipv4Addr::from(gateway::GATEWAY).into());
        socket.send_slice(b"thanks").unwrap();
        socket.close();
        guest.wait("the client is done", |_| client.is_finished());
        assert_eq!(client.join().unwrap(), b"thanks");
        guest.wait_for(handle, TcpState::Closed);
        guest.sockets.remove(handle);
    }
    // It goes on looking for others, but not often.
    let next = guest.wire.network.next_event().unwrap();
    assert!(next <= guest.wire.now + LAST_LOOK);
}

#[test]
fn a_person_can_choose_the_addresses() {
    let router = Ipv4Addr::new(172, 20, 1, 1);
    let addresses = Addresses::new([172, 20, 1, 99].into(), Some(router), &[]).unwrap();
    let mut nat = Nat::with(&addresses);
    nat.outside.is_here = true;
    nat.forward(0, 80).unwrap();
    let port = nat.forwards[0].port();
    let mut guest = Guest::with(nat, &addresses);

    let listening = guest.listen(80);
    let mut caller = std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    caller.write_all(b"hello").unwrap();
    guest.wait("the caller is heard", |guest| {
        guest.socket(listening).recv_queue() == 5
    });
    let remote = guest.socket(listening).remote_endpoint().unwrap();
    assert_eq!(remote.addr, router.into());

    let (listener, port) = listen();
    let handle = guest.connect(SERVER, port);
    guest.wait_for(handle, TcpState::Established);
    let (mut stream, _) = listener.accept().unwrap();
    stream.write_all(b"hello").unwrap();
    guest.wait("the server is heard", |guest| {
        guest.socket(handle).recv_queue() == 5
    });

    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    // A busy system can lose a datagram.
    let time = Some(Duration::from_secs(10));
    socket.set_read_timeout(time).unwrap();
    let to = socket.local_addr().unwrap().port();
    let question = Udp {
        from: 4000,
        to,
        data: b"?",
    };
    let question = frame(&question.build([172, 20, 1, 99], SERVER.octets()));
    let network = &mut guest.wire.network;
    network.send(&question, guest.wire.now);
    let (_, from) = socket.recv_from(&mut [0; 9]).unwrap();
    socket.send_to(b"!", from).unwrap();
    thread::sleep(Duration::from_millis(20));
    let later = guest.wire.now + Duration::from_secs(1);
    let answers = std::iter::from_fn(|| network.receive(later));
    let mut answers = answers.filter_map(|frame| {
        let packet = Ipv4::parse(&frame[14..])?;
        (packet.protocol == UDP).then_some(packet.to)
    });
    assert_eq!(answers.next(), Some([172, 20, 1, 99]));
}

#[test]
fn callers_do_not_wait_for_ever() {
    let connect = |port| {
        let stream = std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        stream.set_nonblocking(true).unwrap();
        stream
    };
    let waits = |mut stream: &std::net::TcpStream| {
        let result = stream.read(&mut [0]);
        matches!(result, Err(error) if error.kind() == io::ErrorKind::WouldBlock)
    };
    // Nobody listens in the guest.
    let (nat, port) = forwarded(80);
    let mut guest = Guest::new(nat);
    let stream = connect(port);
    guest.wait("the guest refuses", |_| !waits(&stream));

    // The guest is not there yet.
    let (mut nat, port) = forwarded(80);
    let streams: Vec<_> = (0..40).map(|_| connect(port)).collect();
    let mut frames = 0;
    for at in 0..100 {
        frames += usize::from(nat.receive(Duration::from_millis(at)).is_some());
        thread::sleep(Duration::from_millis(1));
    }
    assert!(frames > 0 && nat.tcp.count() == 32, "{}", nat.tcp.count());
    assert_eq!(streams.iter().filter(|stream| waits(stream)).count(), 32);
    for at in 0..400 {
        while nat.receive(Duration::from_millis(100 * at)).is_some() {}
    }
    assert!(nat.tcp.is_idle());
    thread::sleep(Duration::from_millis(20));
    assert!(!streams.iter().any(waits));
}

#[test]
fn forwarded_ports_are_for_this_computer() {
    let (nat, port) = forwarded(80);
    for interface in if_addrs::get_if_addrs().unwrap() {
        if let IpAddr::V4(own) = interface.ip()
            && !own.is_loopback()
        {
            let time = Duration::from_millis(500);
            assert!(std::net::TcpStream::connect_timeout(&(own, port).into(), time).is_err());
        }
    }
    drop(nat);
    // Somebody else has the port, even if on all addresses.
    let other = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    let taken = other.local_addr().unwrap().port();
    let mut nat = Nat::new();
    assert!(nat.forward(taken, 80).is_err());
    assert_eq!(nat.next_event(), None);
}

/// Forwards stay, and the guest learns that its connections are gone.
#[test]
fn forwards_go_on_after_a_restore() {
    let (nat, port) = forwarded(80);
    let mut guest = Guest::new(nat);
    let handle = guest.listen(80);
    let _client = std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    guest.wait_for(handle, TcpState::Established);
    let state = vblub_state::save(&*guest.wire.network);
    let (mut other, port) = forwarded(80);
    vblub_state::restore(&mut other, &state).unwrap();
    guest.wire.network = Box::new(other);
    guest.wait_for(handle, TcpState::Closed);
    let handle = guest.listen(80);
    let _client = std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    guest.wait_for(handle, TcpState::Established);
}

#[test]
fn a_slow_guest_slows_the_sender() {
    let (listener, port) = listen();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        // In small pieces, as Windows takes a large one at once, whatever its size.
        let piece = pattern(10_000);
        for _ in 0..3000 {
            stream.write_all(&piece).unwrap();
        }
    });
    let mut nat = nat();
    // A guest that never fetches a frame
    let first = {
        let mut segment = [
            &[0xc0, 0][..],
            &port.to_be_bytes(),
            &[0, 0, 0, 1, 0, 0, 0, 0],
        ]
        .concat();
        segment.extend([0x50, 2, 0xff, 0xff, 0, 0, 0, 0]);
        let mut packet = Ipv4 {
            from: gateway::GUEST,
            to: SERVER.octets(),
            protocol: TCP,
            data: &[],
        };
        let sum = crate::packet::checksum([&packet.pseudo_header(20)[..], &segment]);
        segment[16..18].copy_from_slice(&sum.to_be_bytes());
        packet.data = &segment;
        frame(&packet.build())
    };
    nat.send(&first, Duration::ZERO);
    for at in 0..2000 {
        nat.work(Duration::from_millis(at));
        assert!(nat.tcp.cable.waiting.len() <= crate::tcp::MAX_WAITING);
        nat.send(&first, Duration::from_millis(at));
    }
    drop(nat);
    assert!(server.join().is_err(), "it was all taken");
}

#[test]
fn datagrams_pass_both_ways() {
    let server = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    // A busy system can lose a datagram.
    let time = Some(Duration::from_secs(10));
    server.set_read_timeout(time).unwrap();
    let port = server.local_addr().unwrap().port();
    let mut nat = nat();
    let mut now = Duration::ZERO;
    nat.send(&datagram(SERVER, [4000, port], b"question"), now);
    let mut data = [0; 100];
    let (length, from) = server.recv_from(&mut data).unwrap();
    assert_eq!(&data[..length], b"question");
    // Somebody else knows the port, but is not heard.
    let stranger = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    _ = stranger.send_to(b"stranger", from);
    server.send_to(&[1; 1473], from).unwrap();
    server.send_to(b"answer", from).unwrap();
    let mut frames = vec![];
    for _ in 0..200 {
        now += Duration::from_millis(2);
        frames.extend(nat.receive(now));
        thread::sleep(Duration::from_millis(1));
    }
    let [frame] = &frames[..] else {
        panic!("{} answers", frames.len());
    };
    let packet = Ipv4::parse(&frame[14..]).unwrap();
    assert_eq!((packet.from, packet.to), (SERVER.octets(), gateway::GUEST));
    let answer = Udp::parse(&packet).unwrap();
    assert_eq!((answer.from, answer.to), (port, 4000));
    assert_eq!(answer.data, b"answer");

    // Forgotten after a while
    assert!(nat.next_event().is_some());
    assert_eq!(nat.receive(now + SILENCE), None);
    assert_eq!(nat.next_event(), None);
}

/// Asks for something of a kind and returns the data of the answer.
fn ask(nat: &mut Nat, name: &[u8], kind: u8) -> Vec<u8> {
    let start = [0xab, 0xcd, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    let query = [&start[..], name, &[0, kind, 0, 1]].concat();
    let frame = datagram(gateway::GATEWAY.into(), [4000, 53], &query);
    for at in 0..5000 {
        // It asks twice, but gets one answer.
        if at < 2 {
            nat.send(&frame, Duration::from_millis(2 * at));
        }
        if let Some(frame) = nat.receive(Duration::from_millis(2 * at)) {
            let packet = Ipv4::parse(&frame[14..]).unwrap();
            return Udp::parse(&packet).unwrap().data.to_vec();
        }
        thread::sleep(Duration::from_millis(1));
    }
    panic!("no answer");
}

#[test]
fn names_do_not_lead_inside() {
    let answers = |name: &str| -> Vec<IpAddr> {
        let addresses = match name {
            "public.example." => "93.184.215.14 ::1 93.184.215.14 2606:2800::1 8.8.8.8",
            "mixed.example." => "10.0.0.1 93.184.215.14 127.0.0.1",
            "inside.example." => "192.168.1.1 ::ffff:127.0.0.1 fe80::1",
            _ => "",
        };
        let addresses = addresses.split_whitespace();
        addresses.map(|ip| ip.parse().unwrap()).collect()
    };
    let mut nat = nat();
    nat.names = Names::with(answers);
    let mut check = |name: &[u8], kind, flags: [u8; 2], addresses: &[[u8; 4]]| {
        let answer = ask(&mut nat, name, kind);
        assert_eq!(answer[..4], [0xab, 0xcd, flags[0], flags[1]]);
        assert_eq!(answer[4..12], [0, 1, 0, addresses.len() as u8, 0, 0, 0, 0]);
        let records = &answer[12 + name.len() + 4..];
        let expected: Vec<u8> = addresses
            .iter()
            .flat_map(|ip| [&[0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4], &ip[..]].concat())
            .collect();
        assert_eq!(records, expected);
        while nat.receive(Duration::from_secs(100)).is_some() {}
    };
    const FOUND: [u8; 2] = [0x81, 0x80];
    const UNKNOWN: [u8; 2] = [0x81, 0x83];
    let server = [93, 184, 215, 14];
    check(b"\x06public\x07example\0", 1, FOUND, &[server, [8; 4]]);
    check(b"\x05mixed\x07example\0", 1, FOUND, &[server]);
    // Nobody can tell what is inside from what is not there.
    check(b"\x06inside\x07example\0", 1, UNKNOWN, &[]);
    check(b"\x07nothing\x07example\0", 1, UNKNOWN, &[]);
    // Addresses of version 6, and a name that is none
    check(b"\x06public\x07example\0", 28, FOUND, &[]);
    check(b"\x03a b\0", 1, FOUND, &[]);
}

#[test]
fn few_connections_open_at_once() {
    let (_listener, port) = listen();
    let mut guest = Guest::new(nat());
    let handles: Vec<_> = (0..40).map(|_| guest.connect(SERVER, port)).collect();
    guest.poll();
    guest.step();
    let mut count = |state| {
        let is_so = |handle: &&SocketHandle| guest.socket(**handle).state() == state;
        handles.iter().filter(is_so).count()
    };
    assert_eq!(count(TcpState::Closed), 8);
}

/// A keep-alive connection must not keep the host busy.
#[test]
fn quiet_connections_are_looked_at_less_often() {
    let (listener, port) = listen();
    let mut guest = Guest::new(nat());
    let handle = guest.connect(SERVER, port);
    guest.wait_for(handle, TcpState::Established);
    let (mut stream, _) = listener.accept().unwrap();
    (0..5).for_each(|_| guest.step());
    let wait = |guest: &mut Guest| {
        assert_eq!(guest.wire.network.receive(guest.wire.now), None);
        let next = guest.wire.network.next_event().unwrap();
        let time = next - guest.wire.now;
        guest.wire.now = next;
        time
    };
    let mut longest = Duration::ZERO;
    for _ in 0..200 {
        let time = wait(&mut guest);
        assert!(time >= longest && time <= LAST_LOOK, "{time:?}");
        longest = time;
    }
    assert_eq!(longest, LAST_LOOK);
    // Data come with the next look, and more is expected soon.
    stream.write_all(b"news").unwrap();
    thread::sleep(Duration::from_millis(20));
    let frame = guest.wire.network.receive(guest.wire.now).unwrap();
    guest.wire.got.push_back(frame[14..].to_vec());
    guest.poll();
    assert_eq!(guest.socket(handle).recv_queue(), 4);
    assert!(wait(&mut guest) <= LOOK);
}

#[test]
fn connections_end_with_a_restore() {
    let (listener, port) = listen();
    let mut network = nat();
    // The guest goes on with either network.
    for is_isolated in [false, true] {
        let mut guest = Guest::new(network);
        let handle = guest.connect(SERVER, port);
        guest.wait_for(handle, TcpState::Established);
        let (mut stream, _) = listener.accept().unwrap();
        stream.write_all(&pattern(5000)).unwrap();
        guest.wait("data come", |guest| {
            guest.socket(handle).recv_queue() == 5000
        });
        let state = vblub_state::save(&*guest.wire.network);
        let mut other: Box<dyn Network> = if is_isolated {
            Box::new(Isolated::new())
        } else {
            Box::new(nat())
        };
        vblub_state::restore(&mut *other, &state).unwrap();
        assert!(vblub_state::save(&*other) == state);
        guest.wire.network = other;
        guest.step();
        assert_eq!(guest.socket(handle).state(), TcpState::Closed);
        network = nat();
    }
}

/// In the middle of a fast download, the guest's window is full, and more frames
/// wait for it. Some systems ignore a reset at the edge of their window. They
/// learn it with the answer to what they say next.
#[test]
fn a_download_ends_with_a_restore() {
    let (listener, port) = listen();
    let mut guest = Guest::new(nat());
    let handle = guest.connect(SERVER, port);
    guest.wait_for(handle, TcpState::Established);
    let (stream, _) = listener.accept().unwrap();
    // More than fits into all buffers on the way
    stream.set_nonblocking(true).unwrap();
    while (&stream).write(&[1; 1 << 16]).is_ok() {}
    // The program in the guest reads nothing.
    guest.wait("its window is full", |guest| {
        guest.socket(handle).recv_queue() == 60_000
    });
    // It reads something, and the next data are on their way.
    let read = guest
        .socket(handle)
        .recv(|data| (data.len().min(20_000), ()));
    read.unwrap();
    guest.poll();
    let state = vblub_state::save(&*guest.wire.network);
    let mut other = nat();
    vblub_state::restore(&mut other, &state).unwrap();
    // The first frames are data. The resets come after them.
    let mut frames: Vec<_> = std::iter::from_fn(|| other.receive(guest.wire.now)).collect();
    let reset = frames.pop().unwrap();
    assert_eq!(reset[47], 0x14);
    assert!(!frames.is_empty() && frames.iter().all(|frame| frame.len() > 54));
    // This guest ignores the reset.
    guest.wire.network = Box::new(other);
    guest
        .wire
        .got
        .extend(frames.iter().map(|frame| frame[14..].to_vec()));
    guest.wait_for(handle, TcpState::Closed);
}

/// The guest says only once that it has room again. If that is lost, the download
/// stands still until a timer of ours asks, a second or more later.
#[test]
fn a_guest_is_heard_while_no_more_frames_can_wait() {
    const WINDOW: usize = 60_000;
    let (listener, port) = listen();
    let mut guest = Guest::new(nat());
    let mut connections = vec![];
    for _ in 0..10 {
        let handle = guest.connect(SERVER, port);
        guest.wait_for(handle, TcpState::Established);
        connections.push((handle, listener.accept().unwrap().0));
    }
    let (full, others) = connections.split_at(3);
    assert!(others.len() * WINDOW / 1460 > crate::tcp::MAX_WAITING);
    let send = |mut stream: &std::net::TcpStream| {
        stream.set_nonblocking(true).unwrap();
        while stream.write(&[1; 1 << 16]).is_ok() {}
    };
    full.iter().for_each(|(_, stream)| send(stream));
    guest.wait("three windows are full", |guest| {
        let mut full = full.iter();
        full.all(|(handle, _)| guest.socket(*handle).recv_queue() == WINDOW)
    });
    others.iter().for_each(|(_, stream)| send(stream));
    // The others get so much at once that no more frames can wait.
    guest.wire.now += LAST_LOOK;
    let frame = guest.wire.network.receive(guest.wire.now).unwrap();
    guest.wire.got.push_back(frame[14..].to_vec());
    for (handle, _) in full {
        while guest.socket(*handle).can_recv() {
            let read = guest.socket(*handle).recv(|data| (data.len(), ()));
            read.unwrap();
        }
    }
    guest.poll();
    (0..300).for_each(|_| guest.step());
    let got = full
        .iter()
        .map(|(handle, _)| guest.socket(*handle).recv_queue());
    assert_eq!(got.collect::<Vec<_>>(), [WINDOW; 3]);
}

/// Nonsense with correct checksums gets as far as it can. It goes only to one
/// port of this computer that listens, or to addresses that are blocked.
#[test]
fn random_frames_do_no_harm() {
    // Also the port with this number for datagrams, so that nobody else gets them
    let (_listener, _socket, port) = loop {
        let (listener, port) = listen();
        if let Ok(socket) = UdpSocket::bind((Ipv4Addr::LOCALHOST, port)) {
            break (listener, socket, port);
        }
    };
    let mut nat = nat();
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    let mut random = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 24) as u32
    };
    let (mut fetched, mut most) = (0, 0);
    for count in 0..20_000 {
        let now = Duration::from_micros(count * 250);
        let length = random() as usize % 80;
        let mut data: Vec<u8> = (0..length).map(|_| random() as u8).collect();
        let to = match random() % 8 {
            0 => gateway::GATEWAY,
            1 => [192, 168, 0, 1],
            _ => SERVER.octets(),
        };
        let kind = random() % 4;
        let mut sent = if kind == 0 {
            data
        } else if kind == 1 {
            let ports = [
                random() as u16 % 200,
                if random() % 2 == 0 { 53 } else { port },
            ];
            datagram(to.into(), ports, &data)
        } else {
            data.resize(length.max(20), 0);
            // A few ports, so that the segments meet
            data[..2].copy_from_slice(&(random() as u16 % 200).to_be_bytes());
            data[2..4].copy_from_slice(&port.to_be_bytes());
            if random() % 4 != 0 {
                data[12] = 0x50;
            }
            let mut packet = Ipv4 {
                from: gateway::GUEST,
                to,
                protocol: TCP,
                data: &[],
            };
            data[16..18].fill(0);
            let header = packet.pseudo_header(data.len());
            let sum = crate::packet::checksum([&header[..], &data]);
            data[16..18].copy_from_slice(&sum.to_be_bytes());
            packet.data = &data;
            frame(&packet.build())
        };
        if random() % 8 == 0 {
            sent.truncate(random() as usize % (sent.len() + 1));
        }
        nat.send(&sent, now);
        // Sometimes the guest fetches nothing for a while.
        if count / 1000 % 2 == 0 {
            while nat.receive(now).is_some() {
                fetched += 1;
            }
        }
        assert!(nat.tcp.cable.waiting.len() <= crate::tcp::MAX_WAITING);
        assert!(nat.pairs.len() <= MAX_PAIRS);
        most = most.max(nat.tcp.count());
    }
    assert!((50..=crate::tcp::MAX_CONNECTIONS).contains(&most), "{most}");
    assert!(fetched > 1000);
}

#[test]
fn damaged_frames_and_states_do_no_harm() {
    let mut nat = nat();
    let sensible = datagram(SERVER, [4000, 9], b"data");
    // One altered byte is always noticed, so nobody is called.
    for at in 14..sensible.len() {
        for change in [1, 0x80, 0xff] {
            let mut frame = sensible.clone();
            frame[at] ^= change;
            nat.send(&frame, Duration::ZERO);
            nat.send(&frame[..at], Duration::ZERO);
        }
    }
    assert!(nat.pairs.is_empty() && nat.tcp.is_idle());

    let question = b"\0\x01\x01\0\0\x02\0\0\0\0\0\0";
    let question = datagram(gateway::GATEWAY.into(), [4000, 53], question);
    nat.send(&question, Duration::ZERO);
    assert_eq!(nat.tcp.cable.waiting.len(), 1);
    testing::damage(&nat, self::nat, |nat| {
        while nat.receive(Duration::ZERO).is_some() {}
    });
}

/// A made-up network at home, in which this computer has the address 127.0.0.1.
/// So nothing here listens to a real one.
fn at_home(start: Ipv4Addr, bits: u32) -> Home {
    fn find() -> io::Result<Vec<Near>> {
        let own = Ipv4Addr::LOCALHOST;
        // It is in both, but its own address belongs to the first one only.
        let networks = [(own, 32), (Ipv4Addr::new(192, 168, 1, 0), 24)];
        let near = networks.map(|(start, bits)| Near {
            name: "test".into(),
            own,
            network: HomeNetwork::made_up(start, bits),
        });
        Ok(near.into())
    }
    Home::with(HomeNetwork::made_up(start, bits), find)
}

#[test]
fn neighbours_reach_an_open_port() {
    let (mut nat, own_port) = forwarded(80);
    assert_eq!(nat.forwards[0].home_port(), None);
    assert_eq!(nat.open(at_home(Ipv4Addr::LOCALHOST, 32)), None);
    let port = nat.forwards[0].home_port().unwrap();
    let mut guest = Guest::new(nat);
    // This computer still reaches it, too.
    for port in [port, own_port] {
        let handle = guest.listen(80);
        let _client = std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        guest.wait_for(handle, TcpState::Established);
        guest.sockets.remove(handle);
    }
}

#[test]
fn strangers_are_sent_away() {
    let (mut nat, _) = forwarded(80);
    assert_eq!(nat.open(at_home(Ipv4Addr::new(192, 168, 1, 0), 24)), None);
    let port = nat.forwards[0].home_port().unwrap();
    let mut stream = std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    thread::sleep(Duration::from_millis(20));
    // The guest hears nothing of it.
    assert_eq!(nat.receive(Duration::ZERO), None);
    assert!(nat.tcp.is_idle());
    match stream.read(&mut [0]) {
        Ok(count) => assert_eq!(count, 0),
        // Closed with an error, but not silent
        Err(error) => {
            let is_silent = matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            );
            assert!(!is_silent, "{error}");
        }
    }
}

#[test]
fn neighbours_get_a_part_of_the_connections() {
    let (mut nat, own_port) = forwarded(80);
    nat.open(at_home(Ipv4Addr::LOCALHOST, 32));
    let port = nat.forwards[0].home_port().unwrap();
    let connect = |port| std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    let mut streams: Vec<_> = (0..24).map(|_| connect(port)).collect();
    thread::sleep(Duration::from_millis(20));
    nat.work(Duration::ZERO);
    assert_eq!(nat.tcp.count(), 16);
    // There is room for this computer.
    streams.push(connect(own_port));
    thread::sleep(Duration::from_millis(20));
    nat.work(Duration::from_millis(100));
    assert_eq!(nat.tcp.count(), 17);
}

#[test]
fn ports_close_away_from_home() {
    thread_local! {
        static IS_HERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    fn find() -> io::Result<Vec<Near>> {
        let near = Near {
            name: "test".into(),
            own: Ipv4Addr::LOCALHOST,
            network: HomeNetwork::made_up(Ipv4Addr::LOCALHOST, 32),
        };
        Ok(IS_HERE.get().then_some(near).into_iter().collect())
    }
    let home = Home::with(HomeNetwork::made_up(Ipv4Addr::LOCALHOST, 32), find);
    let (mut nat, own_port) = forwarded(80);
    let problem = nat.open(home).unwrap();
    assert!(problem.contains("not in 127.0.0.1/32"), "{problem}");
    let is_open = |nat: &Nat| nat.forwards[0].home_port().is_some();
    assert!(!is_open(&nat));
    IS_HERE.set(true);
    // It does not look all the time.
    nat.work(Duration::from_secs(1));
    assert!(!is_open(&nat));
    nat.work(Duration::from_secs(6));
    assert!(is_open(&nat));
    let port = nat.forwards[0].home_port().unwrap();
    IS_HERE.set(false);
    nat.work(Duration::from_secs(12));
    assert!(!is_open(&nat));
    assert!(std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err());
    assert!(std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, own_port)).is_ok());
    // The time of a restored machine can be earlier.
    let state = vblub_state::save(&nat);
    IS_HERE.set(true);
    vblub_state::restore(&mut nat, &state).unwrap();
    nat.work(Duration::ZERO);
    assert!(is_open(&nat));
}

/// The machine is never asked for a frame here, as if it was paused.
#[test]
fn ports_close_at_once() {
    let (mut nat, own_port) = forwarded(80);
    assert_eq!(nat.open(at_home(Ipv4Addr::LOCALHOST, 32)), None);
    let port = nat.forwards[0].home_port().unwrap();
    let nat = SharedNat::new(nat);
    let mut guest = Guest::new(nat.clone());
    let connect = |port| {
        let stream = std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        let time = Some(Duration::from_secs(10));
        stream.set_read_timeout(time).unwrap();
        stream
    };
    let [(theirs, mut neighbour), (ours, mut own)] = [port, own_port].map(|port| {
        let handle = guest.listen(80);
        let stream = connect(port);
        guest.wait_for(handle, TcpState::Established);
        (handle, stream)
    });
    // Nobody has let this one in yet.
    let mut waiting = connect(port);

    nat.close_to_home();
    for stream in [&mut neighbour, &mut waiting] {
        match stream.read(&mut [0]) {
            Ok(count) => assert_eq!(count, 0),
            Err(error) => {
                let kinds = [io::ErrorKind::WouldBlock, io::ErrorKind::TimedOut];
                assert!(!kinds.contains(&error.kind()), "{error}");
            }
        }
    }
    assert!(std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err());

    // The guest hears of it, and this computer goes on.
    guest.wait_for(theirs, TcpState::Closed);
    own.write_all(b"news").unwrap();
    guest.wait("data come", |guest| guest.socket(ours).recv_queue() == 4);
    // It does not open again by itself.
    guest.wire.now += Duration::from_secs(20);
    guest.step();
    assert_eq!(nat.lock().forwards[0].home_port(), None);
    assert_eq!(nat.lock().tcp.count(), 1);
    // Nothing is left to close.
    nat.close_to_home();
}

/// A network with this computer where the guest's port 80 leads to one of ours
fn to_host(ports: &[(u16, u16)]) -> Guest {
    Guest::new(Nat::to_host(&Addresses::default(), ports))
}

#[test]
fn a_listed_port_of_the_host_is_reached() {
    let (listener, port) = listen();
    let (_socket, nobody) = nobody();
    let mut guest = to_host(&[(80, port), (81, nobody)]);
    let handle = guest.connect(gateway::GATEWAY.into(), 80);
    guest.wait_for(handle, TcpState::Established);
    let (mut stream, from) = listener.accept().unwrap();
    assert!(from.ip().is_loopback());
    guest.socket(handle).send_slice(b"hello").unwrap();
    guest.step();
    let mut data = [0; 5];
    stream.read_exact(&mut data).unwrap();
    assert_eq!(&data, b"hello");
    stream.write_all(&pattern(1000)).unwrap();
    guest.wait("the answer is there", |guest| {
        guest.socket(handle).recv_queue() == 1000
    });

    // As a real computer, it refuses if nobody listens.
    let handle = guest.connect(gateway::GATEWAY.into(), 81);
    guest.wait_for(handle, TcpState::Closed);

    // With own addresses, it is at the router.
    let (_listener, port) = listen();
    let addresses = Addresses::new([192, 168, 50, 20].into(), None, &[]).unwrap();
    let mut guest = Guest::with(Nat::to_host(&addresses, &[(80, port)]), &addresses);
    let handle = guest.connect([192, 168, 50, 1].into(), 80);
    guest.wait_for(handle, TcpState::Established);
}

#[test]
fn nothing_else_of_the_host_shows() {
    let (listed, listed_port) = listen();
    let (listener, port) = listen();
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let udp_port = socket.local_addr().unwrap().port();
    let free = {
        let (_listener, port) = listen();
        port
    };
    listed.set_nonblocking(true).unwrap();
    listener.set_nonblocking(true).unwrap();
    socket.set_nonblocking(true).unwrap();
    // The number of the UDP port is listed, too, but that is for TCP.
    let mut guest = to_host(&[(80, listed_port), (udp_port, listed_port)]);
    let router = Ipv4Addr::from(gateway::GATEWAY);
    let mut goals = vec![
        // The same for the guest: one with somebody and one without
        (router, port),
        (router, free),
        // Ours of a pair is not the guest's.
        (router, listed_port),
        (Ipv4Addr::LOCALHOST, 80),
        (Ipv4Addr::LOCALHOST, listed_port),
        (SERVER, 80),
        ([10, 0, 2, 3].into(), 80),
        ([192, 168, 0, 1].into(), 80),
    ];
    for interface in if_addrs::get_if_addrs().unwrap() {
        if let IpAddr::V4(own) = interface.ip() {
            goals.push((own, 80));
        }
    }
    for (goal, port) in goals {
        let handle = guest.connect(goal, port);
        guest.poll();
        // At once, so nothing was tried.
        guest.step();
        let state = guest.socket(handle).state();
        assert_eq!(state, TcpState::Closed, "{goal}:{port}");
        assert_eq!(guest.wire.network.next_event(), None, "{goal}:{port}");
    }
    for goal in [router, Ipv4Addr::LOCALHOST, SERVER] {
        let frame = datagram(goal, [4000, udp_port], b"hello");
        guest.wire.network.send(&frame, guest.wire.now);
        guest.step();
        assert_eq!(guest.wire.network.next_event(), None);
    }
    let would_block = |kind| kind == io::ErrorKind::WouldBlock;
    assert!(would_block(listed.accept().unwrap_err().kind()));
    assert!(would_block(listener.accept().unwrap_err().kind()));
    assert!(would_block(socket.recv(&mut [0]).unwrap_err().kind()));
}

/// Asking the resolver would tell others what the guest looks for.
#[test]
fn a_guest_with_only_the_host_has_no_names() {
    const NAME_ERROR: u8 = 3;
    let mut nat = Nat::to_host(&Addresses::default(), &[(80, 80)]);
    nat.names = Names::with(|_| panic!("somebody asked"));
    let name = b"\x07example\x03com\0";
    for kind in [1, 28] {
        assert_eq!(ask(&mut nat, name, kind)[3] & 15, NAME_ERROR);
        assert!(nat.names.is_idle());
        while nat.receive(Duration::ZERO).is_some() {}
    }
}

/// What a person took from the list stays away, whatever was saved.
#[test]
fn a_restore_brings_no_port_back() {
    let (listener, port) = listen();
    let mut guest = to_host(&[(80, port)]);
    let handle = guest.connect(gateway::GATEWAY.into(), 80);
    guest.wait_for(handle, TcpState::Established);
    // Also this end can take a moment.
    let (stream, _) = listener.accept().unwrap();
    // One more is on its way.
    let second = guest.connect(gateway::GATEWAY.into(), 80);
    guest.poll();
    let state = vblub_state::save(&*guest.wire.network);
    drop(stream);
    // It can arrive late, and would look like one of the new network then.
    drop(listener.accept().unwrap());
    listener.set_nonblocking(true).unwrap();

    let mut other = Nat::to_host(&Addresses::default(), &[]);
    vblub_state::restore(&mut other, &state).unwrap();
    guest.wire.network = Box::new(other);
    guest.wait_for(handle, TcpState::Closed);
    guest.wait_for(second, TcpState::Closed);
    let handle = guest.connect(gateway::GATEWAY.into(), 80);
    guest.wait_for(handle, TcpState::Closed);
    thread::sleep(Duration::from_millis(20));
    let result = listener.accept();
    let is_nobody = |error: &io::Error| error.kind() == io::ErrorKind::WouldBlock;
    assert!(result.as_ref().is_err_and(is_nobody), "{result:?}");

    // The list of the new process counts, also if the old one was empty.
    let state = vblub_state::save(&*guest.wire.network);
    let mut other = Nat::to_host(&Addresses::default(), &[(80, port)]);
    vblub_state::restore(&mut other, &state).unwrap();
    guest.wire.network = Box::new(other);
    let handle = guest.connect(gateway::GATEWAY.into(), 80);
    guest.wait_for(handle, TcpState::Established);
}

#[test]
fn a_guest_can_open_only_so_many_at_the_host() {
    let (listener, port) = listen();
    listener.set_nonblocking(true).unwrap();
    let mut guest = to_host(&[(80, port)]);
    let (mut open, mut streams) = (vec![], vec![]);
    for number in 0..crate::tcp::MAX_CONNECTIONS {
        let handle = guest.connect(gateway::GATEWAY.into(), 80);
        guest.wait_for(handle, TcpState::Established);
        open.push(handle);
        // What the guest takes for a connection is one for the other end, too.
        guest.wait(&format!("number {number} is accepted"), |guest| {
            assert_eq!(guest.socket(handle).state(), TcpState::Established);
            match listener.accept() {
                Ok((stream, _)) => streams.push(stream),
                Err(error) => assert_eq!(error.kind(), io::ErrorKind::WouldBlock, "{error}"),
            }
            streams.len() > number
        });
    }
    for (number, handle) in open.iter().enumerate() {
        let state = guest.socket(*handle).state();
        assert_eq!(state, TcpState::Established, "number {number}");
    }
    let handle = guest.connect(gateway::GATEWAY.into(), 80);
    guest.wait_for(handle, TcpState::Closed);
    assert_eq!(guest.socket(open[0]).state(), TcpState::Established);
}

/// The way from this computer to the guest is the same as with the internet.
#[test]
fn the_host_reaches_a_guest_that_reaches_only_it() {
    let mut nat = Nat::to_host(&Addresses::default(), &[]);
    nat.forward(0, 80).unwrap();
    let port = nat.forwards[0].port();
    let mut guest = Guest::new(nat);
    let handle = guest.listen(80);
    let _client = std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    guest.wait_for(handle, TcpState::Established);
}
