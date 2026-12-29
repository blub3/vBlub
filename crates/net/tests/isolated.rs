//! The isolated network, by the frames it gets and gives. The expected bytes
//! are written out here, independently of the crate's own code.

use std::time::Duration;
use vblub_net::{Addresses, Isolated, MAX_FRAME_BYTES, Network};
use vblub_state::testing;

const GUEST: [u8; 6] = [2, 0, 0, 1, 2, 3];
const GATEWAY: [u8; 6] = *b"\x02vBlub";
const ALL: [u8; 6] = [0xff; 6];
const GATEWAY_IP: [u8; 4] = [10, 0, 2, 2];
const GUEST_IP: [u8; 4] = [10, 0, 2, 15];
const NO_IP: [u8; 4] = [0; 4];

fn ask(frame: &[u8]) -> Option<Vec<u8>> {
    ask_in(Isolated::new(), frame)
}

fn ask_in(mut network: Isolated, frame: &[u8]) -> Option<Vec<u8>> {
    network.send(frame, Duration::ZERO);
    let answer = network.receive(Duration::ZERO);
    assert_eq!(network.receive(Duration::ZERO), None);
    assert_eq!(network.next_event(), None);
    answer
}

/// Ones' complement sum of big-endian words; 0xffff if it includes a correct
/// checksum
fn sum(data: &[u8]) -> u16 {
    data.chunks(2).fold(0, |sum: u16, word| {
        let word = u16::from_be_bytes([word[0], *word.get(1).unwrap_or(&0)]);
        let (sum, carry) = sum.overflowing_add(word);
        sum + u16::from(carry)
    })
}

fn ip(to_mac: [u8; 6], from: [u8; 4], to: [u8; 4], protocol: u8, data: &[u8]) -> Vec<u8> {
    let length = (20 + data.len() as u16).to_be_bytes();
    let mut header = [
        0x45, 0, length[0], length[1], 0x12, 0x34, 0x40, 0, 64, protocol, 0, 0,
    ]
    .to_vec();
    header.extend([from, to].concat());
    let check = !sum(&header);
    header[10..12].copy_from_slice(&check.to_be_bytes());
    [&to_mac[..], &GUEST, &[8, 0], &header, data].concat()
}

fn udp(to_mac: [u8; 6], from: [u8; 4], to: [u8; 4], ports: [u16; 2], data: &[u8]) -> Vec<u8> {
    let length = 8 + data.len() as u16;
    let mut datagram: Vec<u8> = [ports[0], ports[1], length, 0]
        .iter()
        .flat_map(|value| value.to_be_bytes())
        .collect();
    datagram.extend(data);
    let pseudo = [&from[..], &to, &[0, 17], &length.to_be_bytes()].concat();
    let check = !sum(&[&pseudo[..], &datagram].concat());
    datagram[6..8].copy_from_slice(&check.to_be_bytes());
    ip(to_mac, from, to, 17, &datagram)
}

/// Checks everything up to the data of a UDP answer to the guest.
fn udp_data(frame: &[u8], to: [u8; 4], ports: [u16; 2]) -> &[u8] {
    assert_eq!(frame[..14], [&GUEST[..], &GATEWAY, &[8, 0]].concat());
    let packet = &frame[14..];
    assert_eq!(
        usize::from(packet[2]) << 8 | usize::from(packet[3]),
        packet.len()
    );
    assert_eq!(
        (packet[0], packet[9], sum(&packet[..20])),
        (0x45, 17, 0xffff)
    );
    assert_eq!(packet[12..20], [GATEWAY_IP, to].concat());
    let datagram = &packet[20..];
    let numbers = [ports[0], ports[1], datagram.len() as u16];
    let numbers: Vec<_> = numbers.iter().flat_map(|n| n.to_be_bytes()).collect();
    assert_eq!(datagram[..6], numbers);
    let pseudo = [&packet[12..20], &[0, 17], &datagram[4..6]].concat();
    assert_eq!(sum(&[&pseudo, datagram].concat()), 0xffff);
    &datagram[8..]
}

fn arp(kind: u8, from: [u8; 4], wanted: [u8; 4]) -> Vec<u8> {
    let start = [0, 1, 8, 0, 6, 4, 0, kind];
    [
        &ALL[..],
        &GUEST,
        &[8, 6],
        &start,
        &GUEST,
        &from,
        &[0; 6],
        &wanted,
    ]
    .concat()
}

#[test]
fn gateway_tells_its_hardware_address() {
    let start = [0, 1, 8, 0, 6, 4, 0, 2];
    for from in [GUEST_IP, NO_IP] {
        let expected = [
            &GUEST[..],
            &GATEWAY,
            &[8, 6],
            &start,
            &GATEWAY,
            &GATEWAY_IP,
            &GUEST,
            &from,
        ];
        assert_eq!(ask(&arp(1, from, GATEWAY_IP)), Some(expected.concat()));
    }
    // Nobody else is there. The guest finds out that its address is free.
    for wanted in [GUEST_IP, [10, 0, 2, 3], NO_IP] {
        assert_eq!(ask(&arp(1, NO_IP, wanted)), None);
    }
    assert_eq!(ask(&arp(2, GUEST_IP, GATEWAY_IP)), None);
}

fn dhcp(own: [u8; 4], flags: u8, options: &[u8]) -> Vec<u8> {
    let mut message = vec![1, 1, 6, 0, 0xde, 0xad, 0xbe, 0xef, 0, 7, flags, 0];
    message.extend(own);
    message.resize(28, 0);
    message.extend(GUEST);
    message.resize(236, 0);
    message.extend([99, 130, 83, 99]);
    message.extend(options);
    message
}

/// Kind of message, address, and the options after the kind
fn ask_dhcp(from: [u8; 4], message: &[u8], to: [u8; 4]) -> Option<(u8, [u8; 4], Vec<u8>)> {
    let target = if from == NO_IP {
        (ALL, [255; 4])
    } else {
        (GATEWAY, GATEWAY_IP)
    };
    let answer = ask(&udp(target.0, from, target.1, [68, 67], message))?;
    let data = udp_data(&answer, to, [67, 68]);
    assert!(data.len() >= 300);
    assert_eq!(data[..8], [2, 1, 6, 0, 0xde, 0xad, 0xbe, 0xef]);
    assert_eq!(data[10], message[10]);
    assert_eq!(data[28..34], GUEST);
    assert_eq!(data[236..242], [99, 130, 83, 99, 53, 1]);
    let end = data.iter().rposition(|byte| *byte != 0).unwrap();
    assert_eq!(data[end], 255);
    let given = data[16..20].try_into().unwrap();
    Some((data[242], given, data[243..end].to_vec()))
}

#[test]
fn guest_gets_an_address() {
    let server = [54, 4, 10, 0, 2, 2];
    let network = [
        &[1, 4, 255, 255, 255, 0, 3, 4][..],
        &GATEWAY_IP,
        &[6, 4],
        &GATEWAY_IP,
    ]
    .concat();
    let lease = [&server[..], &[51, 4, 0, 1, 0x51, 0x80], &network].concat();

    // First exchange, with and without the wish for a broadcast
    let discover = [53, 1, 1, 0, 0, 55, 2, 1, 3, 255];
    let offer = Some((2, GUEST_IP, lease.clone()));
    assert_eq!(ask_dhcp(NO_IP, &dhcp(NO_IP, 0, &discover), GUEST_IP), offer);
    assert_eq!(
        ask_dhcp(NO_IP, &dhcp(NO_IP, 0x80, &discover), [255; 4]),
        offer
    );
    let accept = Some((5, GUEST_IP, lease));
    let want = [&[53, 1, 3, 50, 4, 10, 0, 2, 15], &server[..], &[255]].concat();
    assert_eq!(ask_dhcp(NO_IP, &dhcp(NO_IP, 0, &want), GUEST_IP), accept);
    // Again after half of the time
    let renew = dhcp(GUEST_IP, 0, &[53, 1, 3, 255]);
    assert_eq!(ask_dhcp(GUEST_IP, &renew, GUEST_IP), accept);
    // The address that the guest had in another network
    let old = dhcp(NO_IP, 0, &[53, 1, 3, 50, 4, 192, 168, 1, 7, 255]);
    let refused = Some((6, NO_IP, server.to_vec()));
    assert_eq!(ask_dhcp(NO_IP, &old, [255; 4]), refused);
    // It has an address and only asks for the rest.
    let own = [10, 0, 2, 77];
    let inform = dhcp(own, 0, &[53, 1, 8, 255]);
    let rest = [&server[..], &network].concat();
    assert_eq!(ask_dhcp(own, &inform, own), Some((5, NO_IP, rest)));
}

#[test]
fn a_person_can_choose_the_addresses() {
    const OWN: [u8; 4] = [192, 168, 50, 20];
    const ROUTER: [u8; 4] = [192, 168, 50, 254];
    const NAMES: [[u8; 4]; 2] = [[192, 168, 50, 7], [192, 168, 50, 8]];
    let names = NAMES.map(Into::into);
    let addresses = Addresses::new(OWN.into(), Some(ROUTER.into()), &names).unwrap();
    let ask = |frame: &[u8]| ask_in(Isolated::with(&addresses), frame);

    let discover = dhcp(NO_IP, 0, &[53, 1, 1, 255]);
    let offer = ask(&udp(ALL, NO_IP, [255; 4], [68, 67], &discover)).unwrap();
    assert_eq!(offer[26..34], [ROUTER, OWN].concat());
    let message = &offer[42..];
    assert_eq!(message[16..20], OWN);
    let expected = [
        &[53, 1, 2, 54, 4][..],
        &ROUTER,
        &[51, 4, 0, 1, 0x51, 0x80, 1, 4, 255, 255, 255, 0, 3, 4],
        &ROUTER,
        &[6, 8],
        &NAMES.concat(),
        &[255],
    ];
    let expected = expected.concat();
    assert_eq!(message[240..][..expected.len()], expected);

    let query = b"\0\x01\x01\0\0\x01\0\0\0\0\0\0\x01a\0\0\x01\0\x01";
    let ping = [8, 0, 0xf7, 0xff, 0, 0, 0, 0];
    for (server, is_name_server) in [(NAMES[0], true), (NAMES[1], true), (ROUTER, false)] {
        assert_eq!(ask(&arp(1, OWN, server)).unwrap()[28..32], server);
        let answer = ask(&ip(GATEWAY, OWN, server, 1, &ping)).unwrap();
        assert_eq!(answer[26..34], [server, OWN].concat());
        let answer = ask(&udp(GATEWAY, OWN, server, [5353, 53], query));
        assert_eq!(answer.is_some(), is_name_server);
        if let Some(answer) = answer {
            assert_eq!(answer[26..34], [server, OWN].concat());
        }
    }
    // The usual ones are nobody here.
    assert_eq!(ask(&arp(1, OWN, GATEWAY_IP)), None);
    assert_eq!(ask(&udp(GATEWAY, OWN, GATEWAY_IP, [5353, 53], query)), None);
}

#[test]
fn senseless_dhcp_messages_are_ignored() {
    let ignored = |message: &[u8]| ask_dhcp(NO_IP, message, GUEST_IP).is_none();
    let discover = dhcp(NO_IP, 0, &[53, 1, 1, 255]);
    assert!(!ignored(&discover));
    // An answer, another kind of network, a longer address, no cookie
    for at in [0, 1, 2, 236] {
        let mut message = discover.clone();
        message[at] ^= 3;
        assert!(ignored(&message), "{at}");
    }
    let other_server = [53, 1, 3, 54, 4, 10, 0, 2, 9, 255];
    let options: [&[u8]; 8] = [
        &[],
        &[53],
        &[53, 1],
        &[53, 0, 255],
        &[53, 2, 1, 1, 255],
        &[53, 1, 7, 255],
        &[255, 53, 1, 1],
        &other_server,
    ];
    for options in options {
        assert!(ignored(&dhcp(NO_IP, 0, options)), "{options:?}");
    }
}

#[test]
fn gateway_answers_a_ping() {
    // With an odd length, and the longest that fits
    for length in [0, 3, 56, 1472] {
        let body: Vec<_> = (0..length).map(|n| n as u8).collect();
        let message = |kind| {
            let mut message = [&[kind, 0, 0, 0, 0x55, 0xaa, 0, 9], &body[..]].concat();
            let check = !sum(&message);
            message[2..4].copy_from_slice(&check.to_be_bytes());
            message
        };
        let mut request = ip(GATEWAY, GUEST_IP, GATEWAY_IP, 1, &message(8));
        // Short frames are padded.
        request.resize(request.len().max(60), 0);
        let answer = ask(&request).unwrap();
        assert_eq!(answer[..14], [&GUEST[..], &GATEWAY, &[8, 0]].concat());
        assert_eq!((answer[23], sum(&answer[14..34])), (1, 0xffff));
        assert_eq!(answer[26..34], [GATEWAY_IP, GUEST_IP].concat());
        assert_eq!(answer[34..], message(0));

        let elsewhere = ip(GATEWAY, GUEST_IP, [192, 0, 2, 1], 1, &message(8));
        assert_eq!(ask(&elsewhere), None);
        request[36] ^= 1;
        assert_eq!(ask(&request), None, "wrong checksum");
    }
}

fn ask_dns(query: &[u8]) -> Option<Vec<u8>> {
    let frame = udp(GATEWAY, GUEST_IP, GATEWAY_IP, [5353, 53], query);
    ask(&frame).map(|answer| udp_data(&answer, GUEST_IP, [53, 5353]).to_vec())
}

#[test]
fn every_name_is_unknown() {
    let question = b"\x03www\x05apple\x03com\0\0\x01\0\x01";
    let query = [&[0x12, 0x34, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0], &question[..]].concat();
    let unknown = [
        &[0x12, 0x34, 0x81, 0x83, 0, 1, 0, 0, 0, 0, 0, 0],
        &question[..],
    ]
    .concat();
    assert_eq!(ask_dns(&query), Some(unknown.clone()));
    // Whatever comes after the question is not repeated.
    let with_more = [&query[..], &[0, 0, 41, 16, 0, 0, 0, 0, 0, 0, 0]].concat();
    assert_eq!(ask_dns(&with_more), Some(unknown));

    let refused = |flags: [u8; 2]| {
        let [high, low] = flags;
        Some(vec![0x12, 0x34, high, low, 0, 0, 0, 0, 0, 0, 0, 0])
    };
    let changed = |at: usize, value| {
        let mut query = query.clone();
        query[at] = value;
        ask_dns(&query)
    };
    assert_eq!(changed(2, 0x29), refused([0xa9, 0x84]), "operation");
    assert_eq!(changed(5, 2), refused([0x81, 0x81]), "two questions");
    assert_eq!(changed(12, 0xc0), refused([0x81, 0x81]), "pointer");
    assert_eq!(changed(12, 60), refused([0x81, 0x81]), "long label");
    assert_eq!(changed(2, 0x81), None, "an answer");
    assert_eq!(ask_dns(&query[..query.len() - 1]), refused([0x81, 0x81]));
    assert_eq!(ask_dns(&query[..11]), None);
    // A name of more than 255 bytes
    let long = [&query[..12], &[1, b'a'].repeat(128), &[0, 0, 1, 0, 1]].concat();
    assert_eq!(ask_dns(&long), refused([0x81, 0x81]));
}

/// Every frame that gets an answer
fn sensible_frames() -> Vec<Vec<u8>> {
    let ping = [8, 0, 0xf7, 0xff, 0, 0, 0, 0];
    let query = b"\0\x01\x01\0\0\x01\0\0\0\0\0\0\x01a\0\0\x01\0\x01";
    let discover = dhcp(NO_IP, 0, &[53, 1, 1, 255]);
    vec![
        arp(1, GUEST_IP, GATEWAY_IP),
        ip(GATEWAY, GUEST_IP, GATEWAY_IP, 1, &ping),
        udp(GATEWAY, GUEST_IP, GATEWAY_IP, [1000, 53], query),
        udp(ALL, NO_IP, [255; 4], [68, 67], &discover),
    ]
}

#[test]
fn others_are_not_answered() {
    for frame in sensible_frames() {
        assert!(ask(&frame).is_some());
        // To another card, from a group
        for (at, value) in [(0, 0), (6, 3)] {
            let mut frame = frame.clone();
            frame[at] = value;
            assert_eq!(ask(&frame), None);
        }
    }
    // Damaged IP headers, a fragment, a damaged UDP datagram
    let query = &sensible_frames()[2];
    for (at, value) in [
        (14, 0x55),
        (14, 0x44),
        (17, 19),
        (20, 0x20),
        (24, 0),
        (50, 1),
    ] {
        let mut frame = query.clone();
        frame[at] = value;
        assert_eq!(ask(&frame), None, "{at}");
    }
}

/// Damaged frames must not cause a panic, nor may an answer be too long.
#[test]
fn damaged_frames_do_no_harm() {
    let mut random = 1u32;
    let mut random = || {
        random ^= random << 13;
        random ^= random >> 17;
        random ^= random << 5;
        random as usize
    };
    for frame in sensible_frames() {
        for length in 0..frame.len() {
            ask(&frame[..length]);
        }
        for _ in 0..20_000 {
            let mut frame = frame.clone();
            for _ in 0..random() % 4 {
                let at = random() % frame.len();
                frame[at] = random() as u8;
            }
            // Otherwise the checksum refuses almost all of them.
            if frame[12..14] == [8, 0] {
                frame[24..26].fill(0);
                let header = 14 + usize::from(frame[14] & 15) * 4;
                let check = !sum(&frame[14..header.min(frame.len())]);
                frame[24..26].copy_from_slice(&check.to_be_bytes());
                if frame[23] == 17 {
                    frame[40..42].fill(0);
                }
            }
            if let Some(answer) = ask(&frame) {
                assert!(answer.len() <= MAX_FRAME_BYTES);
            }
        }
    }
    assert_eq!(ask(&[0; MAX_FRAME_BYTES + 1]), None);
}

#[test]
fn few_answers_wait() {
    let mut network = Isolated::new();
    for _ in 0..1000 {
        network.send(&sensible_frames()[0], Duration::ZERO);
    }
    let waiting = std::iter::from_fn(|| network.receive(Duration::ZERO)).count();
    assert_eq!(waiting, 64);
}

#[test]
fn waiting_answers_are_saved() {
    let mut network = Isolated::new();
    for frame in sensible_frames() {
        network.send(&frame, Duration::ZERO);
    }
    let mut other = Isolated::new();
    other.send(&sensible_frames()[1], Duration::ZERO);
    testing::transfer(&network, &mut other);
    testing::damage(&network, Isolated::new, |network| {
        while network.receive(Duration::ZERO).is_some() {}
    });
    let answers = |mut network: Isolated| {
        std::iter::from_fn(move || network.receive(Duration::ZERO)).collect::<Vec<_>>()
    };
    let expected = answers(network);
    assert_eq!(expected.len(), 4);
    assert_eq!(answers(other), expected);
}
