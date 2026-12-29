//! The network card, used like a driver uses it.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};
use vblub_machine::Machine;
use vblub_net::{Isolated, MAX_FRAME_BYTES, Network};
use vblub_ppc::Bus;
use vblub_state::{Reader, State, StateError, Writer, crc32};

const RAM_BYTES: u32 = 1 << 20;
const REGISTERS: u32 = 0x9000_0000;
const STATUS: u32 = 0xc;
const MASK: u32 = 0x10;
const ACKNOWLEDGE: u32 = 0x14;
const ALIAS: u32 = 0x1c;
const ERRORS: u32 = 0x1000;
const RESET: u32 = 0x1010;
const TX_KICK: u32 = 0x2000;
const TX_CONFIG: u32 = 0x2004;
const TX_RING: u32 = 0x2008;
const TX_COMPLETION: u32 = 0x2100;
const RX_CONFIG: u32 = 0x4000;
const RX_RING: u32 = 0x4004;
const RX_KICK: u32 = 0x4100;
const RX_COMPLETION: u32 = 0x4104;
const TX_MAC_STATUS: u32 = 0x6010;
const TX_MAC_MASK: u32 = 0x6020;
const TX_MAC: u32 = 0x6030;
const RX_MAC: u32 = 0x6034;
const ADDRESS: u32 = 0x6080;
const ALTERNATE: u32 = 0x608c;
const HASH: u32 = 0x60c0;
const PHY: u32 = 0x620c;
const PHY_CONFIG: u32 = 0x6210;

// Places in RAM
const TX_DESCRIPTORS: u32 = 0x1000;
const RX_DESCRIPTORS: u32 = 0x2000;
const TX_BUFFERS: u32 = 0x1_0000;
const RX_BUFFERS: u32 = 0x4_0000;
const BUFFER_BYTES: u32 = 2048;

const FIRST: u32 = 1 << 31;
const LAST: u32 = 1 << 30;
const OWN: u32 = 1 << 31;
const BUS_ERROR: u32 = 1 << 18;
const STRIP: u32 = 1 << 2;

const MAC: [u8; 6] = [2, 0x11, 0x22, 0x33, 0x44, 0x55];

/// The other end of the cable, in the hands of the test
#[derive(Clone, Default)]
struct Cable(Arc<Mutex<Ends>>);

#[derive(Default)]
struct Ends {
    sent: Vec<Vec<u8>>,
    /// With the time when they arrive
    coming: VecDeque<(Duration, Vec<u8>)>,
}

impl Cable {
    fn take_sent(&self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.0.lock().unwrap().sent)
    }

    fn arrive(&self, time: Duration, frame: Vec<u8>) {
        self.0.lock().unwrap().coming.push_back((time, frame));
    }

    fn waiting(&self) -> usize {
        self.0.lock().unwrap().coming.len()
    }
}

impl Network for Cable {
    fn send(&mut self, frame: &[u8], _: Duration) {
        self.0.lock().unwrap().sent.push(frame.to_vec());
    }

    fn receive(&mut self, now: Duration) -> Option<Vec<u8>> {
        let coming = &mut self.0.lock().unwrap().coming;
        coming
            .pop_front_if(|(time, _)| *time <= now)
            .map(|(_, frame)| frame)
    }

    fn next_event(&self) -> Option<Duration> {
        self.0.lock().unwrap().coming.front().map(|(time, _)| *time)
    }
}

impl State for Cable {
    fn save(&self, _: &mut Writer) {}

    fn restore(&mut self, _: &mut Reader) -> Result<(), StateError> {
        Ok(())
    }
}

struct Guest {
    machine: Machine,
}

impl Guest {
    /// With the card switched on, but nothing set up
    fn new(network: Option<Box<dyn Network>>) -> Self {
        let machine = Machine::new(RAM_BYTES, &[0; 4]).unwrap();
        assert!(machine.board.set_mac_address(MAC));
        if let Some(network) = network {
            machine.board.connect_network(network);
        }
        let guest = Self { machine };
        for (register, value) in [(0x10, REGISTERS), (4, 6)] {
            guest.write(0xf280_0000, 1 << 15 | register);
            guest.write(0xf2c0_0000, value);
        }
        guest
    }

    /// Both rings with 32 descriptors, everything on, and an own address
    fn ready(network: impl Network + 'static) -> Self {
        let guest = Self::new(Some(Box::new(network)));
        guest.set(TX_RING, TX_DESCRIPTORS);
        guest.set(RX_RING, RX_DESCRIPTORS);
        for n in 0..32 {
            guest.free(n);
        }
        guest.set(RX_KICK, 28);
        for register in [TX_CONFIG, RX_CONFIG, TX_MAC] {
            guest.set(register, 1);
        }
        guest.set(RX_MAC, 1 | STRIP);
        guest
    }

    fn read(&self, address: u32) -> u32 {
        self.machine.board.read_u32(address).unwrap().swap_bytes()
    }

    fn write(&self, address: u32, value: u32) {
        let value = value.swap_bytes();
        self.machine.board.write_u32(address, value).unwrap();
    }

    fn get(&self, register: u32) -> u32 {
        self.read(REGISTERS + register)
    }

    fn set(&self, register: u32, value: u32) {
        self.write(REGISTERS + register, value);
    }

    fn bytes(&self, address: u32, count: u32) -> Vec<u8> {
        let byte = |address| self.machine.board.read_u8(address).unwrap();
        (address..address + count).map(byte).collect()
    }

    /// Fills a transmit descriptor and its buffer.
    fn put(&self, n: u32, flags: u32, data: &[u8]) {
        let buffer = TX_BUFFERS + n * BUFFER_BYTES;
        for (address, byte) in (buffer..).zip(data) {
            self.machine.board.write_u8(address, *byte).unwrap();
        }
        self.describe(TX_DESCRIPTORS, n, [flags | data.len() as u32, 0, buffer, 0]);
    }

    /// Makes a receive descriptor free.
    fn free(&self, n: u32) {
        let buffer = RX_BUFFERS + n * BUFFER_BYTES;
        let size = OWN | BUFFER_BYTES << 16;
        self.describe(RX_DESCRIPTORS, n, [size, 0, buffer, 0]);
    }

    fn describe(&self, ring: u32, n: u32, words: [u32; 4]) {
        for (address, word) in (ring + 16 * n..).step_by(4).zip(words) {
            self.write(address, word);
        }
    }

    /// The first two words of a receive descriptor
    fn result(&self, n: u32) -> [u32; 2] {
        [0, 4].map(|word| self.read(RX_DESCRIPTORS + 16 * n + word))
    }

    /// A received frame, if the descriptor was used
    fn received(&self, n: u32) -> Option<Vec<u8>> {
        let [first, _] = self.result(n);
        let length = first >> 16;
        (length < 0x8000).then(|| self.bytes(RX_BUFFERS + n * BUFFER_BYTES, length))
    }

    /// Lets something happen that makes the card look for frames.
    fn look(&self) {
        self.set(RX_KICK, self.get(RX_KICK));
    }

    fn phy(&self, request: u32) -> u32 {
        self.set(PHY, request | 0x4002_0000);
        self.get(PHY)
    }
}

fn frame(to: [u8; 6], length: usize) -> Vec<u8> {
    let mut frame = [&to[..], &[2, 0, 0, 0, 0, 1, 8, 0]].concat();
    frame.extend((14..length).map(|n| n as u8));
    frame
}

/// Ones' complement sum of big-endian words
fn sum(data: &[u8]) -> u16 {
    data.chunks(2).fold(0, |sum: u16, word| {
        let word = u16::from_be_bytes([word[0], *word.get(1).unwrap_or(&0)]);
        let (sum, carry) = sum.overflowing_add(word);
        sum + u16::from(carry)
    })
}

#[test]
fn firmware_finds_the_address() {
    let guest = Guest::new(None);
    assert_eq!(
        [0, 4, 8].map(|n| guest.get(ADDRESS + n)),
        [0x4455, 0x2233, 0x0211]
    );
    guest.set(ADDRESS, 7);
    guest.set(RESET, 3);
    assert_eq!((guest.get(RESET), guest.get(ADDRESS)), (0, 0x4455));
    assert!(!guest.machine.board.set_mac_address([0; 6]));
    assert!(!guest.machine.board.set_mac_address([3, 0, 0, 0, 0, 1]));
}

/// As Mac OS 9 does it
#[test]
fn registers_have_parts() {
    let guest = Guest::new(None);
    let board = &guest.machine.board;
    let address = REGISTERS + ADDRESS;
    assert_eq!(board.read_u16(address).unwrap().swap_bytes(), 0x4455);
    assert_eq!(board.read_u8(address + 1).unwrap(), 0x44);

    guest.set(MASK, 0x1234_5678);
    board
        .write_u16(REGISTERS + MASK, 0xabcd_u16.swap_bytes())
        .unwrap();
    assert_eq!(guest.get(MASK), 0x1234_abcd);
    board.write_u8(REGISTERS + MASK + 3, 0xff).unwrap();
    assert_eq!(guest.get(MASK), 0xff34_abcd);

    // Nothing goes over the end of a register, and here are none.
    assert_eq!(board.read_u32(REGISTERS + MASK + 1), Ok(0));
    for offset in [0x20, 0x1014, 0x5000, 0x6220, 0x1f_fffc] {
        guest.set(offset, 1);
        assert_eq!(guest.get(offset), 0);
    }
    assert_eq!(board.read_u32(REGISTERS + 0x20_0000), Ok(0));
}

/// Otherwise the driver of Mac OS 9 gives up.
#[test]
fn phy_is_attached() {
    let guest = Guest::new(None);
    let address = REGISTERS + PHY_CONFIG;
    let attached = || guest.machine.board.read_u16(address).unwrap().swap_bytes() & 0x300;
    assert_eq!(attached(), 0x100);
    guest.set(PHY_CONFIG, 0);
    guest.set(RESET, 3);
    assert_eq!(attached(), 0x100);
}

#[test]
fn link_needs_a_network() {
    const READ: u32 = 2 << 28;
    const WRITE: u32 = 1 << 28;
    let cable: Box<dyn Network> = Box::new(Cable::default());
    for (network, status) in [(None, 0x7809), (Some(cable), 0x782d)] {
        let guest = Guest::new(network);
        assert_eq!(guest.phy(READ | 1 << 18), 0x6007_0000 | status);
        assert_eq!(guest.phy(READ | 2 << 18) & 0xffff, 0x0040);
        guest.phy(WRITE | 4 << 18 | 0x0061);
        assert_eq!(guest.phy(READ | 4 << 18) & 0xffff, 0x0061);
        // Nothing is at address 1.
        guest.phy(WRITE | 1 << 23 | 4 << 18 | 0x1234);
        assert_eq!(guest.phy(READ | 1 << 23 | 4 << 18) & 0xffff, 0xffff);
        assert_eq!(guest.phy(READ | 4 << 18) & 0xffff, 0x0061);
    }
}

#[test]
fn frames_are_sent() {
    let cable = Cable::default();
    let guest = Guest::ready(cable.clone());
    let long = frame([0xff; 6], 1518);
    let short = frame([0xff; 6], 20);
    guest.put(0, FIRST, &long[..14]);
    guest.put(1, 0, &long[14..1000]);
    guest.put(2, LAST, &long[1000..]);
    guest.put(3, FIRST | LAST, &short);

    // The end of the frame is not there yet.
    guest.set(TX_KICK, 2);
    assert_eq!((cable.take_sent().len(), guest.get(TX_COMPLETION)), (0, 0));
    guest.set(TX_KICK, 3);
    assert_eq!(cable.take_sent(), [long]);
    assert_eq!(guest.get(ALIAS), 3 << 19 | 6);
    assert_eq!(guest.get(STATUS), 3 << 19 | 6);
    assert_eq!(guest.get(STATUS), 3 << 19);
    // With an interrupt, and filled up to the length Ethernet demands
    guest.write(TX_DESCRIPTORS + 3 * 16 + 4, 1);
    guest.set(TX_KICK, 4);
    let mut padded = short;
    padded.resize(60, 0);
    assert_eq!(cable.take_sent(), [padded]);
    assert_eq!(guest.get(ALIAS), 4 << 19 | 7);
    guest.set(ACKNOWLEDGE, 5);
    assert_eq!(guest.get(ALIAS), 4 << 19 | 2);
}

#[test]
fn ring_has_no_end() {
    let cable = Cable::default();
    let guest = Guest::ready(cable.clone());
    for n in 0..32 {
        guest.put(n, FIRST | LAST, &frame([n as u8; 6], 60));
    }
    guest.set(TX_KICK, 31);
    assert_eq!(cable.take_sent().len(), 31);
    guest.set(TX_KICK, 3);
    let to: Vec<_> = cable.take_sent().iter().map(|frame| frame[0]).collect();
    assert_eq!((to, guest.get(TX_COMPLETION)), (vec![31, 0, 1, 2], 3));
    // Numbers outside of the ring are taken as if it was repeated.
    guest.set(TX_KICK, 0xffff_ffe5);
    assert_eq!((cable.take_sent().len(), guest.get(TX_COMPLETION)), (2, 5));
}

#[test]
fn nothing_is_sent_while_a_part_is_off() {
    let cable = Cable::default();
    let guest = Guest::ready(cable.clone());
    guest.put(0, FIRST | LAST, &frame(MAC, 60));
    for register in [TX_CONFIG, TX_MAC] {
        guest.set(register, 0);
        guest.set(TX_KICK, 1);
        assert_eq!(cable.take_sent().len(), 0);
        guest.set(register, 1);
        assert_eq!(cable.take_sent().len(), 1);
        guest.set(RESET, 1);
        assert_eq!(
            [TX_KICK, TX_COMPLETION, TX_CONFIG].map(|r| guest.get(r)),
            [0; 3]
        );
        assert_eq!(guest.get(TX_RING), TX_DESCRIPTORS);
        guest.set(TX_CONFIG, 1);
    }
    guest.set(0x6000, 1);
    assert_eq!((guest.get(0x6000), guest.get(TX_MAC)), (0, 0));
}

#[test]
fn checksum_is_inserted() {
    let cable = Cable::default();
    let guest = Guest::ready(cable.clone());
    // Of a TCP segment, whose checksum is 16 bytes after its start
    for length in [60, 61, 1514] {
        let mut data = frame([0xff; 6], length);
        data[50..52].copy_from_slice(&[0x12, 0x34]);
        guest.set(RESET, 1);
        guest.set(TX_CONFIG, 1);
        guest.put(0, FIRST | LAST | 1 << 29 | 34 << 15 | 50 << 21, &data);
        guest.set(TX_KICK, 1);
        let sent = cable.take_sent().remove(0);
        // The old contents of the field count too.
        assert_eq!(sent[50..52], (!sum(&data[34..])).to_be_bytes());
        data[50..52].copy_from_slice(&sent[50..52]);
        assert_eq!(sent, data);
    }
    // Places outside of the frame
    for place in [
        63 << 15 | 10 << 21,
        34 << 15 | 59 << 21,
        34 << 15 | 255 << 21,
    ] {
        guest.set(RESET, 1);
        guest.set(TX_CONFIG, 1);
        guest.put(0, FIRST | LAST | 1 << 29 | place, &frame(MAC, 60));
        guest.set(TX_KICK, 1);
        assert_eq!(cable.take_sent().len(), 1);
    }
}

#[test]
fn wrong_frames_to_send_are_dropped() {
    let cable = Cable::default();
    let guest = Guest::ready(cable.clone());
    guest.put(0, FIRST, &frame(MAC, 1518));
    guest.put(1, LAST, &[0]);
    guest.put(2, FIRST | LAST, &frame(MAC, 60));
    // Far too long, and its buffer is not looked at
    let end = RAM_BYTES - 16;
    guest.describe(TX_DESCRIPTORS, 3, [FIRST | LAST | 0x7fff, 0, end, 0]);
    guest.set(TX_KICK, 4);
    assert_eq!(cable.take_sent(), [frame(MAC, 60)]);
    assert_eq!(guest.get(TX_COMPLETION), 4);
    guest.set(TX_MAC_MASK, !4);
    assert_eq!(guest.get(ALIAS) >> 14 & 1, 1);
    assert_eq!((guest.get(TX_MAC_STATUS), guest.get(TX_MAC_STATUS)), (5, 0));
    assert_eq!(guest.get(ALIAS) >> 14 & 1, 0);
}

#[test]
fn addresses_outside_of_the_ram_stop_the_card() {
    let buffer = |low, high| [FIRST | LAST | 60, 0, low, high];
    let good = buffer(TX_BUFFERS, 0);
    let cases = [
        (TX_DESCRIPTORS, 0, buffer(RAM_BYTES - 59, 0)),
        (TX_DESCRIPTORS, 0, buffer(u32::MAX, 0)),
        (TX_DESCRIPTORS, 0, buffer(TX_BUFFERS, 1)),
        (TX_DESCRIPTORS, 1, good),
        (RAM_BYTES, 0, good),
        (0xffff_f800, 0, good),
    ];
    for (ring, ring_high, descriptor) in cases {
        let cable = Cable::default();
        let guest = Guest::ready(cable.clone());
        guest.describe(TX_DESCRIPTORS, 0, descriptor);
        guest.set(TX_RING, ring);
        guest.set(TX_RING + 4, ring_high);
        guest.set(TX_KICK, 1);
        assert_eq!(cable.take_sent().len(), 0);
        assert_eq!((guest.get(TX_CONFIG), guest.get(TX_COMPLETION)), (0, 0));
        assert_eq!(
            (guest.get(STATUS), guest.get(STATUS)),
            (BUS_ERROR, BUS_ERROR)
        );
        assert_eq!((guest.get(ERRORS), guest.get(STATUS)), (4, 0));
    }

    let size = OWN | BUFFER_BYTES << 16;
    let good = [size, 0, RX_BUFFERS, 0];
    let cases = [
        (RX_DESCRIPTORS, 0, [size, 0, RAM_BYTES - 59, 0]),
        (RX_DESCRIPTORS, 0, [size, 0, u32::MAX, 0]),
        (RX_DESCRIPTORS, 0, [size, 0, RX_BUFFERS, 1]),
        (RX_DESCRIPTORS, 1, good),
        (RAM_BYTES, 0, good),
    ];
    for (ring, ring_high, descriptor) in cases {
        let cable = Cable::default();
        let guest = Guest::ready(cable.clone());
        guest.describe(RX_DESCRIPTORS, 0, descriptor);
        guest.set(RX_RING, ring);
        guest.set(RX_RING + 4, ring_high);
        guest.set(RX_CONFIG, 7 << 10 | 1);
        cable.arrive(Duration::ZERO, frame(MAC, 60));
        guest.look();
        assert_eq!(
            (guest.get(RX_CONFIG), guest.get(RX_COMPLETION)),
            (7 << 10, 0)
        );
        assert_eq!(guest.get(STATUS), BUS_ERROR);
    }
}

#[test]
fn frames_are_received() {
    let cable = Cable::default();
    let guest = Guest::ready(cable.clone());
    guest.set(RX_CONFIG, 34 << 13 | 2 << 10 | 1);
    let long = frame(MAC, 1518);
    cable.arrive(Duration::ZERO, long.clone());
    cable.arrive(Duration::ZERO, frame(MAC, 20));
    guest.look();
    let start = |n| RX_BUFFERS + n * BUFFER_BYTES + 2;
    assert_eq!(guest.bytes(start(0), 1518), long);
    let checksum = u32::from(!sum(&long[34..]));
    assert_eq!(guest.result(0), [1518 << 16 | checksum, 0]);
    let mut short = frame(MAC, 20);
    short.resize(60, 0);
    assert_eq!(guest.bytes(start(1), 60), short);
    assert_eq!(guest.result(1), [60 << 16 | 0xffff, 0]);
    assert_eq!((guest.get(RX_COMPLETION), guest.get(STATUS)), (2, 0x10));

    // With the checksum of the frame at its end
    guest.set(RX_MAC, 1);
    cable.arrive(Duration::ZERO, frame(MAC, 100));
    guest.look();
    let mut with_checksum = frame(MAC, 100);
    with_checksum.extend(crc32(&with_checksum).to_le_bytes());
    assert_eq!(guest.bytes(start(2), 104), with_checksum);
    assert_eq!(guest.result(2)[0] >> 16, 104);
}

#[test]
fn frames_wait_for_free_descriptors() {
    let cable = Cable::default();
    let guest = Guest::ready(cable.clone());
    for n in 0..40 {
        cable.arrive(Duration::ZERO, frame(MAC, 60 + n));
    }
    guest.look();
    assert_eq!((guest.get(RX_COMPLETION), cable.waiting()), (28, 12));
    assert_eq!(guest.received(27), Some(frame(MAC, 87)));
    assert_eq!(guest.received(28), None);
    (0..8).for_each(|n| guest.free(n));
    guest.set(RX_KICK, 4);
    assert_eq!((guest.get(RX_COMPLETION), cable.waiting()), (4, 4));
    assert_eq!(guest.received(3), Some(frame(MAC, 95)));
    // A receiver that is switched off hears nothing.
    guest.set(RX_MAC, 0);
    assert_eq!((guest.get(RX_COMPLETION), cable.waiting()), (4, 0));
}

#[test]
fn unsuitable_frames_are_lost() {
    let cable = Cable::default();
    let guest = Guest::ready(cable.clone());
    guest.describe(RX_DESCRIPTORS, 0, [OWN | 100 << 16, 0, RX_BUFFERS, 0]);
    for length in [101, 1519, 100_000] {
        cable.arrive(Duration::ZERO, frame(MAC, length));
    }
    cable.arrive(Duration::ZERO, vec![]);
    cable.arrive(Duration::ZERO, MAC[..5].to_vec());
    guest.look();
    assert_eq!((guest.get(RX_COMPLETION), cable.waiting()), (0, 0));
    cable.arrive(Duration::ZERO, frame(MAC, 100));
    guest.look();
    assert_eq!(guest.received(0), Some(frame(MAC, 100)));
}

/// As Mac OS 9 has them, 1536 bytes apart
#[test]
fn buffers_without_a_size_take_every_frame() {
    let cable = Cable::default();
    let guest = Guest::ready(cable.clone());
    guest.describe(RX_DESCRIPTORS, 0, [OWN, 0, RX_BUFFERS, 0]);
    // The most that is written: 7 bytes left free, and the checksum
    guest.set(RX_CONFIG, 1 | 7 << 10);
    guest.set(RX_MAC, 1);
    let longest = frame(MAC, MAX_FRAME_BYTES);
    let board = &guest.machine.board;
    for at in 0..BUFFER_BYTES {
        board.write_u8(RX_BUFFERS + at, 0xee).unwrap();
    }
    cable.arrive(Duration::ZERO, frame(MAC, MAX_FRAME_BYTES + 1));
    cable.arrive(Duration::ZERO, longest.clone());
    guest.look();
    assert_eq!((guest.get(RX_COMPLETION), cable.waiting()), (1, 0));

    let byte = |at| board.read_u8(RX_BUFFERS + at).unwrap();
    let start = 7..7 + MAX_FRAME_BYTES as u32;
    assert_eq!(start.map(byte).collect::<Vec<_>>(), longest);
    assert!((1529..BUFFER_BYTES).all(|at| byte(at) == 0xee));
}

/// The flags of a frame to this address, if it is let through
fn passes(mode: u32, to: [u8; 6], set_up: impl Fn(&Guest)) -> Option<u32> {
    let cable = Cable::default();
    let guest = Guest::ready(cable.clone());
    set_up(&guest);
    guest.set(RX_MAC, 1 | STRIP | mode);
    cable.arrive(Duration::ZERO, frame(to, 60));
    guest.look();
    assert_eq!(cable.waiting(), 0);
    guest.received(0).map(|_| guest.result(0)[1])
}

#[test]
fn only_wanted_frames_arrive() {
    const PROMISCUOUS: u32 = 1 << 3;
    const ALL_GROUPS: u32 = 1 << 4;
    const HASH_FILTER: u32 = 1 << 5;
    let other = [2, 9, 9, 9, 9, 9];
    // Of Bonjour, which Leopard uses
    let group = [1, 0, 0x5e, 0, 0, 0xfb];
    let nothing = |_: &Guest| {};
    assert_eq!(passes(0, MAC, nothing), Some(0));
    assert_eq!(passes(0, [0xff; 6], nothing), Some(0));
    assert_eq!(passes(0, other, nothing), None);
    assert_eq!(passes(0, group, nothing), None);
    assert_eq!(passes(PROMISCUOUS, other, nothing), Some(0));
    assert_eq!(passes(PROMISCUOUS, group, nothing), Some(0));
    assert_eq!(passes(ALL_GROUPS, other, nothing), None);
    assert_eq!(passes(ALL_GROUPS, group, nothing), Some(0));

    let alternate = |guest: &Guest| {
        for (n, part) in [0x0909, 0x0909, 0x0209].into_iter().enumerate() {
            guest.set(ALTERNATE + 4 * n as u32, part);
        }
    };
    assert_eq!(passes(0, other, alternate), Some(1 << 29));

    // The number of the bit: the lowest eight bits of the address's CRC-32, reversed and
    // inverted
    let mut crc = u32::MAX;
    for bit in (0..48).map(|n| group[n / 8] >> (n % 8) & 1) {
        let high = crc >> 31;
        crc <<= 1;
        if high != u32::from(bit) {
            crc ^= 0x04c1_1db7;
        }
    }
    let bit = u32::from((crc as u8).reverse_bits() ^ 0xff);
    let register = HASH + 4 * (15 - bit / 16);
    let only = |guest: &Guest| guest.set(register, 1 << (bit % 16));
    assert_eq!(passes(HASH_FILTER, group, only), Some(1 << 28));
    assert_eq!(passes(0, group, only), None);
    let all_others = |guest: &Guest| {
        for n in 0..16 {
            guest.set(HASH + 4 * n, 0xffff);
        }
        guest.set(register, 0xffff & !(1 << (bit % 16)));
    };
    assert_eq!(passes(HASH_FILTER, group, all_others), None);
    assert_eq!(passes(HASH_FILTER, other, all_others), None);
}

#[test]
fn frames_arrive_with_time() {
    let cable = Cable::default();
    let mut guest = Guest::ready(cable.clone());
    // Nothing else makes the card look.
    cable.arrive(Duration::from_millis(3), frame(MAC, 60));
    guest.look();
    assert_eq!(guest.received(0), None);
    let ticks = vblub_machine::TIME_BASE_HZ / 1000;
    guest.machine.advance_time(3 * ticks - 1);
    assert_eq!(guest.received(0), None);
    guest.machine.advance_time(1);
    assert_eq!(guest.received(0), Some(frame(MAC, 60)));
}

/// Interrupts go to line 0x1e of KeyLargo's controller.
#[test]
fn interrupts_reach_the_controller() {
    let cable = Cable::default();
    let guest = Guest::ready(cable.clone());
    let mac_io = 0x8008_0000;
    for (register, value) in [(0x10, mac_io), (4, 2)] {
        guest.write(0xf280_0000, 1 << 23 | register);
        guest.write(0xf2c0_0000, value);
    }
    let pic = mac_io + 0x4_0000;
    let line = pic + 0x1_0000 + 0x20 * 0x1e;
    // Priority 5, vector 0x42, level, for processor 0
    guest.write(line, 1 << 22 | 5 << 16 | 0x42);
    guest.write(line + 0x10, 1);
    guest.write(pic + 0x2_0080, 0);
    let vector = || {
        let vector = guest.read(pic + 0x2_00a0) & 0xff;
        guest.write(pic + 0x2_00b0, 0);
        vector
    };
    cable.arrive(Duration::ZERO, frame(MAC, 60));
    guest.look();
    assert_ne!(vector(), 0x42);
    guest.set(MASK, !0x10);
    assert_eq!(vector(), 0x42);
    guest.get(STATUS);
    assert_ne!(vector(), 0x42);
    // The number of the last frame alone is no reason.
    guest.put(0, FIRST | LAST, &frame(MAC, 60));
    guest.set(TX_KICK, 1);
    assert_ne!(vector(), 0x42);
}

#[test]
fn largest_rings_are_handled() {
    let cable = Cable::default();
    let guest = Guest::ready(cable.clone());
    // 8192 descriptors that never end a frame, in a size that does not exist
    guest.set(TX_CONFIG, 0x1f);
    guest.set(TX_RING, 0x8_0000);
    guest.set(TX_KICK, 8191);
    assert_eq!((cable.take_sent().len(), guest.get(TX_COMPLETION)), (0, 0));
    guest.set(TX_KICK, 8192);
    assert_eq!(guest.get(STATUS), 0);
}

/// Everything together with the isolated network, and a copy of the machine
#[test]
fn saved_machine_keeps_its_connection() {
    let ask = |guest: &Guest, n| {
        // Who has 10.0.2.2?
        let request = [
            &[0xff; 6][..],
            &MAC,
            &[8, 6, 0, 1, 8, 0, 6, 4, 0, 1],
            &MAC,
            &[10, 0, 2, 15, 0, 0, 0, 0, 0, 0, 10, 0, 2, 2],
        ];
        guest.put(n, FIRST | LAST, &request.concat());
        guest.set(TX_KICK, n + 1);
    };
    let mut guest = Guest::ready(Isolated::new());
    // An answer that waits in the network is saved too.
    guest.set(RX_KICK, 0);
    ask(&guest, 0);
    let mut saved = Vec::new();
    guest.machine.save(&mut saved).unwrap();

    let other = Guest::new(Some(Box::new(Isolated::new())));
    assert!(other.machine.board.set_mac_address([2, 0, 0, 0, 0, 9]));
    let machine = other.machine.restore(&mut &saved[..]).unwrap();
    let mut other = Guest { machine };
    for guest in [&guest, &other] {
        guest.set(RX_KICK, 28);
        assert_eq!(
            guest.received(0).unwrap()[22..32],
            *b"\x02vBlub\x0a\0\x02\x02"
        );
        ask(guest, 1);
        assert_eq!(guest.received(1), guest.received(0));
    }
    let [mut one, mut two] = [Vec::new(), Vec::new()];
    guest.machine.save(&mut one).unwrap();
    other.machine.save(&mut two).unwrap();
    assert!(one == two);
    other.set(RESET, 3);
    assert_eq!(other.get(ADDRESS), 0x4455);

    let error = Guest::new(None).machine.restore(&mut &saved[..]).err();
    assert!(error.unwrap().to_string().contains("network"));
}
