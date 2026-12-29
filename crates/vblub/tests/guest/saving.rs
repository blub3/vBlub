//! Guest program: a firmware that logs into the shared folder over the network and saves
//! over the file "Letter" there, once after each start. It says on the serial port how
//! that went. Nothing gets lost in the network of these tests, so it repeats nothing.
//! While it waits for the network, it sends back what comes to the serial port.
#![no_std]
#![no_main]

use core::arch::global_asm;

global_asm!(
    ".section .reset, \"ax\"",
    ".globl _start",
    "_start:",
    "lis 1, 0x10", // stack below 1 MB of RAM
    "stwu 1, -64(1)",
    "b main",
);

const MAC_IO: u32 = 0x8000_0000;
const CONTROL_A: u32 = MAC_IO + 0x1_3020;
const DATA_A: u32 = MAC_IO + 0x1_3030;

const CARD: u32 = 0x9000_0000;
const TX_KICK: u32 = 0x2000;
const TX_CONFIG: u32 = 0x2004;
const TX_RING: u32 = 0x2008;
const TX_COMPLETION: u32 = 0x2100;
const RX_CONFIG: u32 = 0x4000;
const RX_RING: u32 = 0x4004;
const RX_KICK: u32 = 0x4100;
const TX_MAC: u32 = 0x6030;
const RX_MAC: u32 = 0x6034;
const ADDRESS: u32 = 0x6080;

// Places in RAM
const TX_DESCRIPTORS: u32 = 0x1000;
const RX_DESCRIPTORS: u32 = 0x2000;
const TX_BUFFER: u32 = 0x1_0000;
const RX_BUFFERS: u32 = 0x4_0000;
const BUFFER_BYTES: u32 = 2048;
/// Both rings have so many descriptors.
const RING: u32 = 32;
const OWN: u32 = 1 << 31;
const WHOLE: u32 = 3 << 30;
const STRIP: u32 = 1 << 2;

const OWN_IP: [u8; 4] = [10, 0, 2, 15];
const SERVER: [u8; 4] = [10, 0, 2, 4];
const AFP_PORT: u16 = 548;
const FIN: u8 = 1;
const SYN: u8 = 2;
const RST: u8 = 4;
const PUSH: u8 = 8;
const ACK: u8 = 16;

const COMMAND: u8 = 2;
const OPEN_SESSION: u8 = 4;
const TICKLE: u8 = 5;
const WRITE: u8 = 6;

/// What it saves
const TEXT: &[u8] = b"the guest wrote this";

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    b"panic\n".iter().copied().for_each(put);
    loop {}
}

// What the compiler calls and no library is there for. Volatile, so that it does not make
// calls of the same functions out of them.
#[unsafe(no_mangle)]
unsafe extern "C" fn memcpy(to: *mut u8, from: *const u8, count: usize) -> *mut u8 {
    for at in 0..count {
        unsafe { to.add(at).write_volatile(from.add(at).read_volatile()) };
    }
    to
}

#[unsafe(no_mangle)]
unsafe extern "C" fn memset(to: *mut u8, value: i32, count: usize) -> *mut u8 {
    for at in 0..count {
        unsafe { to.add(at).write_volatile(value as u8) };
    }
    to
}

#[unsafe(no_mangle)]
unsafe extern "C" fn memcmp(one: *const u8, other: *const u8, count: usize) -> i32 {
    for at in 0..count {
        let [one, other] = unsafe { [one.add(at), other.add(at)].map(|it| it.read_volatile()) };
        if one != other {
            return i32::from(one) - i32::from(other);
        }
    }
    0
}

#[unsafe(no_mangle)]
extern "C" fn rust_eh_personality() {}

// SAFETY of these: the addresses are those of devices, or of RAM that nothing else uses.
fn configure(slot: u32, register: u32, value: u32) {
    write(0xf280_0000, 1 << slot | register);
    write(0xf2c0_0000, value);
}

fn read(address: u32) -> u32 {
    unsafe { (address as *const u32).read_volatile().swap_bytes() }
}

fn write(address: u32, value: u32) {
    unsafe { (address as *mut u32).write_volatile(value.swap_bytes()) }
}

fn put(byte: u8) {
    unsafe {
        while (CONTROL_A as *const u8).read_volatile() & 4 == 0 {}
        (DATA_A as *mut u8).write_volatile(byte);
    }
}

/// Shows that the machine runs.
fn repeat_sign() {
    // SAFETY: as above
    unsafe {
        if (CONTROL_A as *const u8).read_volatile() & 1 != 0 {
            put((DATA_A as *const u8).read_volatile());
        }
    }
}

fn say(text: &str) {
    text.bytes().for_each(put);
}

fn say_code(text: &str, code: u32) {
    say(text);
    for shift in (0..8).rev() {
        put(b"0123456789abcdef"[(code >> (4 * shift) & 15) as usize]);
    }
    put(b'\n');
}

/// A few bytes that are put together
struct Bytes<const MOST: usize> {
    all: [u8; MOST],
    length: usize,
}

impl<const MOST: usize> Bytes<MOST> {
    fn of(parts: &[&[u8]]) -> Self {
        let mut bytes = Self {
            all: [0; MOST],
            length: 0,
        };
        parts.iter().for_each(|part| bytes.add(part));
        bytes
    }

    fn add(&mut self, part: &[u8]) {
        self.all[self.length..][..part.len()].copy_from_slice(part);
        self.length += part.len();
    }

    fn get(&self) -> &[u8] {
        &self.all[..self.length]
    }
}

/// Ones' complement sum of big-endian words
fn sum(start: u32, data: &[u8]) -> u32 {
    let words = data.chunks(2);
    let word = |word: &[u8]| u32::from(word[0]) << 8 | u32::from(*word.get(1).unwrap_or(&0));
    words.fold(start, |sum, part| sum + word(part))
}

fn checksum(mut sum: u32) -> [u8; 2] {
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    (!(sum as u16)).to_be_bytes()
}

fn number(data: &[u8]) -> u32 {
    data.iter()
        .fold(0, |number, byte| number << 8 | u32::from(*byte))
}

struct Card {
    own: [u8; 6],
    server: [u8; 6],
    /// Descriptors that come next
    tx: u32,
    rx: u32,
}

impl Card {
    fn new() -> Self {
        let [low, middle, high] = [0, 4, 8].map(|n| read(CARD + ADDRESS + n) as u16);
        let [[a, b], [c, d], [e, f]] = [high, middle, low].map(u16::to_be_bytes);
        write(CARD + TX_RING, TX_DESCRIPTORS);
        write(CARD + RX_RING, RX_DESCRIPTORS);
        (0..RING).for_each(Self::free);
        write(CARD + RX_KICK, RING - 4);
        for register in [TX_CONFIG, RX_CONFIG, TX_MAC] {
            write(CARD + register, 1);
        }
        write(CARD + RX_MAC, 1 | STRIP);
        Self {
            own: [a, b, c, d, e, f],
            server: [0xff; 6],
            tx: 0,
            rx: 0,
        }
    }

    fn free(n: u32) {
        let descriptor = RX_DESCRIPTORS + 16 * n;
        write(descriptor + 8, RX_BUFFERS + n * BUFFER_BYTES);
        write(descriptor, OWN | BUFFER_BYTES << 16);
    }

    fn send(&mut self, kind: u16, parts: &[&[u8]]) {
        let mut at = TX_BUFFER;
        let head: [&[u8]; 3] = [&self.server, &self.own, &kind.to_be_bytes()];
        for byte in head.iter().chain(parts).copied().flatten() {
            // SAFETY: as above
            unsafe { (at as *mut u8).write_volatile(*byte) };
            at += 1;
        }
        let descriptor = TX_DESCRIPTORS + 16 * self.tx;
        write(descriptor + 4, 0);
        write(descriptor + 8, TX_BUFFER);
        write(descriptor, WHOLE | (at - TX_BUFFER));
        self.tx = (self.tx + 1) % RING;
        write(CARD + TX_KICK, self.tx);
        while read(CARD + TX_COMPLETION) != self.tx {}
    }

    /// Waits for a frame.
    fn receive(&mut self) -> Bytes<{ BUFFER_BYTES as usize }> {
        let descriptor = RX_DESCRIPTORS + 16 * self.rx;
        let length = loop {
            let length = read(descriptor) >> 16;
            if length < 0x8000 {
                break length.min(BUFFER_BYTES);
            }
            repeat_sign();
        };
        let mut frame = Bytes::of(&[]);
        for at in 0..length {
            let from = (RX_BUFFERS + self.rx * BUFFER_BYTES + at) as *const u8;
            // SAFETY: as above
            frame.all[at as usize] = unsafe { from.read_volatile() };
        }
        frame.length = length as usize;
        Self::free(self.rx);
        // The card takes them in groups of four.
        write(CARD + RX_KICK, self.rx & !3);
        self.rx = (self.rx + 1) % RING;
        frame
    }

    fn send_arp(&mut self, operation: u8, to: [u8; 6], ip: [u8; 4]) {
        let head = [0, 1, 8, 0, 6, 4, 0, operation];
        let own = self.own;
        self.send(0x0806, &[&head, &own, &OWN_IP, &to, &ip]);
    }

    fn find_server(&mut self) {
        self.send_arp(1, [0; 6], SERVER);
        loop {
            let frame = self.receive();
            let frame = frame.get();
            if frame[12..14] == [8, 6] && frame[21] == 2 && frame[28..32] == SERVER {
                self.server.copy_from_slice(&frame[22..28]);
                return;
            }
        }
    }
}

struct Connection {
    card: Card,
    sent: u32,
    received: u32,
    /// What came and was not used yet
    waiting: Bytes<4096>,
}

impl Connection {
    fn open(card: Card) -> Self {
        let mut this = Self {
            card,
            sent: 1000,
            received: 0,
            waiting: Bytes::of(&[]),
        };
        this.send(SYN, &[]);
        this.sent += 1;
        while this.received == 0 {
            this.work();
        }
        this
    }

    fn send(&mut self, flags: u8, data: &[u8]) {
        const HEAD: usize = 20;
        let mut tcp = Bytes::<HEAD>::of(&[
            &50_000_u16.to_be_bytes(),
            &AFP_PORT.to_be_bytes(),
            &self.sent.to_be_bytes(),
            &self.received.to_be_bytes(),
            &[5 << 4, flags],
            &2048_u16.to_be_bytes(),
            &[0; 4],
        ]);
        let length = (HEAD + data.len()) as u32;
        let addresses = sum(sum(6 + length, &OWN_IP), &SERVER);
        let check = checksum(sum(sum(addresses, tcp.get()), data));
        tcp.all[16..18].copy_from_slice(&check);
        let [high, low] = (20 + length as u16).to_be_bytes();
        let mut ip = Bytes::<20>::of(&[
            &[0x45, 0, high, low, 0, 0, 0x40, 0, 64, 6, 0, 0],
            &OWN_IP,
            &SERVER,
        ]);
        let check = checksum(sum(0, ip.get()));
        ip.all[10..12].copy_from_slice(&check);
        self.card.send(0x0800, &[ip.get(), tcp.get(), data]);
        self.sent += data.len() as u32;
    }

    /// Takes one frame.
    fn work(&mut self) {
        let frame = self.card.receive();
        let frame = frame.get();
        if frame[12..14] == [8, 6] && frame[21] == 1 && frame[38..42] == OWN_IP {
            let (mut mac, mut ip) = ([0; 6], [0; 4]);
            mac.copy_from_slice(&frame[22..28]);
            ip.copy_from_slice(&frame[28..32]);
            self.card.send_arp(2, mac, ip);
            return;
        }
        if frame[12..14] != [8, 0] || frame[23] != 6 || frame[26..30] != SERVER {
            return;
        }
        let end = 14 + number(&frame[16..18]) as usize;
        let tcp = &frame[14 + 4 * usize::from(frame[14] & 15)..end];
        let data = &tcp[4 * usize::from(tcp[12] >> 4)..];
        let flags = tcp[13];
        assert!(flags & (RST | FIN) == 0);
        if flags & SYN != 0 {
            self.received = number(&tcp[4..8]) + 1;
        } else if data.is_empty() || number(&tcp[4..8]) != self.received {
            return;
        } else {
            self.waiting.add(data);
            self.received += data.len() as u32;
        }
        self.send(ACK, &[]);
    }

    /// The answer to a request: its code and its data
    fn ask(&mut self, command: u8, offset: u32, data: &[u8]) -> (u32, [u8; 8]) {
        let request = Bytes::<256>::of(&[
            &[0, command, 0, 0],
            &offset.to_be_bytes(),
            &(data.len() as u32).to_be_bytes(),
            &[0; 4],
            data,
        ]);
        self.send(PUSH | ACK, request.get());
        loop {
            if let Some(answer) = self.message() {
                return answer;
            }
        }
    }

    /// Waits for a message of the server. None: it only asks whether the guest is there.
    fn message(&mut self) -> Option<(u32, [u8; 8])> {
        let whole = |waiting: &[u8]| {
            let length = waiting.get(8..12).map(number)?;
            Some(16 + length as usize).filter(|all| *all <= waiting.len())
        };
        let end = loop {
            if let Some(end) = whole(self.waiting.get()) {
                break end;
            }
            self.work();
        };
        let all = self.waiting.get();
        let mut data = [0; 8];
        for (to, from) in data.iter_mut().zip(&all[16..end]) {
            *to = *from;
        }
        let answer = (all[0] == 1).then(|| (number(&all[4..8]), data));
        let is_tickle = all[1] == TICKLE;
        self.waiting = Bytes::of(&[&all[end..]]);
        if is_tickle {
            self.send(PUSH | ACK, &[0, TICKLE, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        }
        answer
    }
}

/// The code of the first thing that did not work, or 0
fn save(connection: &mut Connection) -> u32 {
    let mut ask = |command, offset, data: &[u8]| match connection.ask(command, offset, data) {
        (0, answer) => Ok(answer),
        (code, _) => Err(code),
    };
    let mut save = || {
        ask(OPEN_SESSION, 0, &[1, 4, 0, 0, 4, 0])?;
        ask(COMMAND, 0, b"\x12\x06AFP2.2\x0fNo User Authent")?;
        ask(COMMAND, 0, b"\x18\0\0\x20\x06shared")?;
        let open = b"\x1a\0\0\x01\0\0\0\x02\0\0\0\x03\x02\x06Letter";
        let [_, _, high, low, ..] = ask(COMMAND, 0, open)?;
        // Data has the bit 9.
        ask(COMMAND, 0, &[31, 0, high, low, 2, 0, 0, 0, 0, 0])?;
        let write = Bytes::<64>::of(&[
            &[33, 0, high, low, 0, 0, 0, 0],
            &(TEXT.len() as u32).to_be_bytes(),
            TEXT,
        ]);
        ask(WRITE, 12, write.get())?;
        ask(COMMAND, 0, &[4, 0, high, low])?;
        Ok(())
    };
    save().err().unwrap_or(0)
}

#[unsafe(no_mangle)]
extern "C" fn main() -> ! {
    configure(23, 0x10, MAC_IO);
    configure(23, 4, 2);
    configure(15, 0x10, CARD);
    configure(15, 4, 6);
    let mut card = Card::new();
    card.find_server();
    let mut connection = Connection::open(card);
    let code = save(&mut connection);
    say_code("saved ", code);
    loop {
        connection.message();
    }
}
