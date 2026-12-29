//! What generated code and the functions that it calls work with.

use crate::{
    memory_operand::{memory_operand, needs_alignment},
    translate::Mode,
    whole::{Found, Whole},
};
use std::{
    collections::HashMap,
    hash::{BuildHasherDefault, Hasher},
    mem::offset_of,
    sync::atomic::AtomicU64,
};
use vblub_ppc::{Bus, Checkstop, Cpu, Notices, fpscr, hid0, instruction::Instruction, msr};

/// Pages per translation table
pub const PAGES: usize = 256;
pub const PAGE: u32 = 0xffff_f000;
pub const INSTRUCTIONS_PER_PAGE: usize = 1024;
/// No page address is like this one.
const EMPTY: u32 = 1;

/// Where a page of guest addresses is in the memory of the host
#[derive(Clone, Copy)]
#[repr(C)]
pub struct DataPage {
    /// Address of the page, or `EMPTY`, separately for loads and stores
    pub load: u32,
    pub store: u32,
    /// What to add to a guest address
    pub distance: u64,
}

const NO_PAGE: DataPage = DataPage {
    load: EMPTY,
    store: EMPTY,
    distance: 0,
};

/// The translations for one kind of access
#[derive(Clone, Copy)]
#[repr(C)]
pub struct DataTable {
    pub pages: [DataPage; PAGES],
    /// 1 for pages where `dcbz` raises an exception
    no_zeroing: [u8; PAGES],
    /// What to add to a guest address for the physical one. The result is odd
    /// where reservations do not work.
    physical: [u32; PAGES],
}

pub const NO_ZEROING: i32 = offset_of!(DataTable, no_zeroing) as i32;
pub const PHYSICAL: i32 = offset_of!(DataTable, physical) as i32;

const NO_PAGES: DataTable = DataTable {
    pages: [NO_PAGE; PAGES],
    no_zeroing: [0; PAGES],
    physical: [0; PAGES],
};

/// Blocks that were entered recently, by their address. All targets that one
/// `tlbie` names have to be in the places of a single page, so there may be up
/// to 64 pages of them.
pub const TARGETS: usize = 16 * INSTRUCTIONS_PER_PAGE;
const _: () = assert!(TARGETS.is_power_of_two() && TARGETS <= 64 * INSTRUCTIONS_PER_PAGE);

#[derive(Clone, Copy)]
#[repr(C)]
pub struct Target {
    /// Address of the first instruction, changed by `Context::segment_keys`,
    /// and `Context::mode`
    pub key: u64,
    pub code: *const u8,
}

const NO_TARGET: Target = Target {
    key: 1,
    code: std::ptr::null(),
};

/// Why generated code returned. Its registers are all stored then, and
/// `Cpu::pc` is up to date.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Exit {
    /// Only in answers of functions: go on
    None = 0,
    /// The next block has more instructions than may still run.
    Budget = 1,
    /// The instruction at `pc` needs the interpreter.
    Interpret = 2,
    /// The block at `pc` is not in `targets`.
    Unknown = 3,
    /// The same, and the jump at `link` may lead to it directly.
    Link = 4,
    /// The last instruction raised an exception.
    Exception = 5,
}

impl Exit {
    pub fn from_code(code: u32) -> Self {
        match code {
            1 => Self::Budget,
            2 => Self::Interpret,
            3 => Self::Unknown,
            4 => Self::Link,
            5 => Self::Exception,
            _ => Self::None,
        }
    }
}

/// The blocks from one page, for one address and mode
struct Page {
    /// Positions in the code buffer by the first instruction, `UNKNOWN` or
    /// `INTERPRET`
    blocks: Box<[u32; INSTRUCTIONS_PER_PAGE]>,
}

/// The translations of one physical page
#[derive(Default)]
struct Copies {
    /// Cache lines of 32 bytes that instructions came from
    lines: u128,
    keys: Vec<PageKey>,
}

/// All blocks
#[derive(Default)]
pub struct Pages {
    pages: HashMap<PageKey, Page, BuildHasherDefault<PageHasher>>,
    copies: HashMap<u32, Copies, BuildHasherDefault<PageHasher>>,
}

impl Pages {
    pub fn is_empty(&self) -> bool {
        self.pages.is_empty()
    }

    /// The entry for an instruction
    pub fn block(&self, key: PageKey, index: usize) -> u32 {
        self.pages
            .get(&key)
            .map_or(UNKNOWN, |page| page.blocks[index])
    }

    /// Notes a block, or `INTERPRET`, that depends on some instructions from
    /// `index` on.
    pub fn insert(&mut self, key: PageKey, index: usize, block: u32, instructions: usize) {
        let copies = self.copies.entry(key.0).or_default();
        for n in index / 8..=(index + instructions - 1) / 8 {
            copies.lines |= 1 << n;
        }
        let page = self.pages.entry(key).or_insert_with(|| {
            copies.keys.push(key);
            Page {
                blocks: Box::new([UNKNOWN; INSTRUCTIONS_PER_PAGE]),
            }
        });
        page.blocks[index] = block;
    }

    fn clear(&mut self) {
        self.pages.clear();
        self.copies.clear();
    }

    /// Drops the page if instructions came from one of these lines. Returns the
    /// effective pages it was at.
    fn invalidate_lines(&mut self, page: u32, lines: u128) -> Vec<u32> {
        if self
            .copies
            .get(&page)
            .is_none_or(|copies| copies.lines & lines == 0)
        {
            return vec![];
        }
        let keys = self.copies.remove(&page).unwrap_or_default().keys;
        for key in &keys {
            self.pages.remove(key);
        }
        keys.iter().map(|key| key.1).collect()
    }
}

/// Mixes numbers quickly. The guest could only slow itself down with bad ones.
#[derive(Default)]
struct PageHasher(u64);

impl Hasher for PageHasher {
    fn finish(&self) -> u64 {
        // The table uses the lowest and the highest bits.
        self.0 ^ self.0 >> 32
    }

    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.write_u32((*byte).into());
        }
    }

    fn write_u32(&mut self, n: u32) {
        self.0 = (self.0.rotate_left(23) ^ u64::from(n)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

pub const UNKNOWN: u32 = 0;
/// The instruction is for the interpreter. No block can be at this position.
pub const INTERPRET: u32 = 1;

/// Physical page, effective page, mode
type PageKey = (u32, u32, u32);

/// Bits of `Context::mode`. Above them, a target's key has the number of the
/// segment's contents.
const MODE_BITS: u32 = 5;
const SEGMENT_NUMBERS: u32 = 1 << (32 - MODE_BITS);
/// So many contents of segment registers have a number at the same time.
const KNOWN_SEGMENTS: usize = 1 << 16;
/// A mode without blocks: the machine has to look at the processor.
const STOP: u32 = 1 << (MODE_BITS - 1);

/// Vectors that generated code needs
#[derive(Clone, Copy)]
#[repr(usize)]
pub enum Constant {
    Zero,
    Ones,
    /// The byte 31, or 16, 16 times
    Low5Bits,
    Sixteen,
    /// Bytes 15 to 0, the last one being at the lowest address
    Descending,
    /// The same the other way round: reverses the order of bytes
    Reversed,
    /// Bytes 0 to 15, and the same plus 0x70: the shuffle instruction gives zero
    /// for numbers from 0x80 on
    Ascending,
    AscendingUpTo7f,
    /// Words with 31, or 32
    Shift31,
    Word32,
    /// Words with 0x4000
    Half15,
    /// The lower halves of halfwords and words
    LowHalves16,
    LowHalves32,
    /// Limits of signed bytes in halfwords, and of halfwords in words
    Max8,
    Min8,
    Max16,
    Min16,
    /// The largest signed word
    Max32,
    /// Parts of four numbers in single precision
    Signs,
    Exponents,
    /// The exponent of numbers that become zero, depending on VSCR[NJ]: 0, or
    /// something that is no exponent
    Flushed,
    /// 1 in double precision, and the sign
    OneDouble,
    SignDouble,
    /// Twice the bits of the smallest normalized number if VSCR[NJ] is set, or
    /// something that is not twice any bits
    LeastDoubled,
}

impl Constant {
    pub fn offset(self) -> i32 {
        CONSTANTS + 16 * self as i32
    }

    const COUNT: usize = Self::LeastDoubled as usize + 1;
}

const fn words(value: u32) -> u128 {
    value as u128 * 0x0000_0001_0000_0001_0000_0001_0000_0001
}

/// In the order of `Constant`
const CONSTANT_VALUES: [u128; Constant::COUNT] = [
    0,
    u128::MAX,
    words(0x1f1f_1f1f),
    words(0x1010_1010),
    0x0001_0203_0405_0607_0809_0a0b_0c0d_0e0f,
    0x0001_0203_0405_0607_0809_0a0b_0c0d_0e0f,
    0x0f0e_0d0c_0b0a_0908_0706_0504_0302_0100,
    0x7f7e_7d7c_7b7a_7978_7776_7574_7372_7170,
    words(31),
    words(32),
    words(0x4000),
    words(0x00ff_00ff),
    words(0xffff),
    words(0x007f_007f),
    words(0xff80_ff80),
    words(0x7fff),
    words(0xffff_8000),
    words(0x7fff_ffff),
    words(0x8000_0000),
    words(0x7f80_0000),
    words(1),
    0x3ff0_0000_0000_0000,
    1 << 63,
    words(1),
];

/// The host's MXCSR: exceptions off, round to nearest
const MXCSR: u32 = 0x1f80;
/// A flag of an exception that happened, here "inexact"
const MXCSR_HAPPENED: u32 = 1 << 5;
/// Denormalized operands count as zero.
const MXCSR_FLUSH: u32 = 1 << 6;
const VSCR_NJ: u32 = 1 << 16;

/// What the FPSCR does not show yet. Generated code writes here instead,
/// because the next instruction usually changes the same bits.
#[derive(Default)]
#[repr(C)]
struct Status {
    /// The last arithmetic instruction, or 0, and its operands A, B and C.
    /// It decides about FR, FI and FPRF.
    instruction: u32,
    operands: [u64; 3],
    /// FPCC from a comparison after that, with `KNOWN`, or 0
    compared: u32,
    /// FI from a conversion after that, with `KNOWN`, or 0. FR is 0 then.
    inexact: u32,
}

/// Marks values in `Status` as present.
pub const KNOWN: u32 = 16;

const STATUS: usize = offset_of!(Context, status);
pub const STATUS_INSTRUCTION: i32 = (STATUS + offset_of!(Status, instruction)) as i32;
pub const STATUS_A: i32 = (STATUS + offset_of!(Status, operands)) as i32;
pub const STATUS_B: i32 = STATUS_A + 8;
pub const STATUS_C: i32 = STATUS_A + 16;
pub const STATUS_COMPARED: i32 = (STATUS + offset_of!(Status, compared)) as i32;
pub const STATUS_INEXACT: i32 = (STATUS + offset_of!(Status, inexact)) as i32;
/// Both of these at once
pub const STATUS_LATER: i32 = STATUS_COMPARED;

type Helper = extern "sysv64" fn(*mut Context, u32) -> u32;

#[repr(C)]
pub struct Context {
    /// Condition register fields, one per byte, field 7 first
    pub cr: [u8; 8],
    /// In the upper half: mode of the running blocks
    pub mode: u64,
    /// What the segment of an address contributes to the key of a target by
    /// exclusive or; see `segment_key`.
    segment_keys: [u64; 16],
    /// The one of the tables in `whole` that applies now, or in `data`
    pub table: *const u8,
    /// Instructions that may still run, valid after an exit
    pub remaining: i32,
    /// Instructions from the last tick of the time base to the end of this run
    pub time: u32,
    /// Position of a jump that wants a new target, valid after `Exit::Link`
    pub link: *const u8,
    pub plain_helper: Helper,
    pub memory_helper: Helper,
    pub system_helper: Helper,
    /// Values for the host's MXCSR, for `FloatMode::Scalar` and `Vector`
    mxcsr: [u32; 2],
    /// For reading the MXCSR
    host_flags: u32,
    status: Status,
    constants: [u128; Constant::COUNT],
    /// Data translations for: real addresses, supervisor, user
    pub data: [DataTable; 3],
    pub targets: [Target; TARGETS],
    /// See `vblub_ppc::Counters`; null if no other processor runs meanwhile
    pub counters: *const AtomicU64,
    /// Not 0 if other processors have to learn something before the next `sync`
    /// is complete
    pub has_announced: u32,

    // Valid while generated code runs
    cpu: *mut Cpu,
    bus: *const (dyn Bus + 'static),
    pub checkstop: Option<Checkstop>,

    /// All blocks. Without any, the code buffer is free.
    pub pages: Pages,
    /// For each segment, the places in `data` that its pages may have
    data_of_segment: [[u64; PAGES / 64]; 16],
    /// The segment registers that `segment_keys` and `data` are for
    segments: [u32; 16],
    /// The BATs that `targets` and `data` are for
    ibat: [[u32; 2]; 8],
    dbat: [[u32; 2]; 8],
    /// A number for each contents of a segment register, so that targets stay
    /// valid while the guest runs in another address space. The whole register
    /// counts, because its key and no-execute bits decide about permission.
    segment_numbers: HashMap<u32, u32, BuildHasherDefault<PageHasher>>,
    /// The next one. None is used twice, except after emptying `targets`.
    next_number: u32,
    /// `tlbie` classes that `targets` depends on
    target_classes: u64,
    /// Used in place of `data`, except where the system does not allow it
    pub whole: Option<Box<Whole>>,
}

pub const CR: i32 = offset_of!(Context, cr) as i32;
pub const MODE: i32 = offset_of!(Context, mode) as i32;
pub const SEGMENT_KEYS: i32 = offset_of!(Context, segment_keys) as i32;
pub const REMAINING: i32 = offset_of!(Context, remaining) as i32;
pub const LINK: i32 = offset_of!(Context, link) as i32;
pub const PLAIN_HELPER: i32 = offset_of!(Context, plain_helper) as i32;
pub const MEMORY_HELPER: i32 = offset_of!(Context, memory_helper) as i32;
pub const MXCSR_AT: i32 = offset_of!(Context, mxcsr) as i32;
pub const HOST_FLAGS: i32 = offset_of!(Context, host_flags) as i32;
const CONSTANTS: i32 = offset_of!(Context, constants) as i32;
pub const SYSTEM_HELPER: i32 = offset_of!(Context, system_helper) as i32;
pub const TABLE: i32 = offset_of!(Context, table) as i32;
pub const TIME: i32 = offset_of!(Context, time) as i32;
pub const TARGETS_AT: i32 = offset_of!(Context, targets) as i32;
pub const COUNTERS: i32 = offset_of!(Context, counters) as i32;
pub const HAS_ANNOUNCED: i32 = offset_of!(Context, has_announced) as i32;

/// Which of the data tables applies
fn data_table(msr: u32) -> usize {
    match (msr & msr::DR != 0, msr & msr::PR != 0) {
        (false, _) => 0,
        (true, false) => 1,
        (true, true) => 2,
    }
}

/// The number of a segment's contents, for the upper end of a target's key.
/// Address bits below the page change with it, and the place in the table with
/// them, so that address spaces do not push out each other's targets. The page
/// stays recognizable, which `tlbie` and `icbi` need.
fn segment_key(number: u32) -> u64 {
    let spread = number.wrapping_mul(0x9e37_79b9) >> 22 << 2;
    u64::from(number) << (32 + MODE_BITS) | u64::from(spread)
}

/// Whether registers have the same values. Not `==`, because that calls the C
/// library, whose `memcmp` takes several times as long for so few bytes, on
/// macOS even longer if they are not at a multiple of 16, and this happens
/// whenever translated code is entered.
fn are_same(a: &[u32; 16], b: &[u32; 16]) -> bool {
    a.iter().zip(b).fold(0, |all, (a, b)| all | (a ^ b)) == 0
}

fn are_same_blocks(a: &[[u32; 2]; 8], b: &[[u32; 2]; 8]) -> bool {
    let pairs = a.as_flattened().iter().zip(b.as_flattened());
    pairs.fold(0, |all, (a, b)| all | (a ^ b)) == 0
}

/// Spreads the fields of the condition register over bytes.
pub fn unpack_cr(cr: u32) -> [u8; 8] {
    let mut x = u64::from(cr);
    x = (x | x << 16) & 0x0000_ffff_0000_ffff;
    x = (x | x << 8) & 0x00ff_00ff_00ff_00ff;
    x = (x | x << 4) & 0x0f0f_0f0f_0f0f_0f0f;
    x.to_le_bytes()
}

pub fn pack_cr(fields: [u8; 8]) -> u32 {
    let mut x = u64::from_le_bytes(fields);
    x = (x | x >> 4) & 0x00ff_00ff_00ff_00ff;
    x = (x | x >> 8) & 0x0000_ffff_0000_ffff;
    (x | x >> 16) as u32
}

impl Context {
    pub fn new() -> Box<Self> {
        Box::new(Self {
            cr: [0; 8],
            mode: 0,
            segment_keys: [segment_key(0); 16],
            table: std::ptr::null(),
            remaining: 0,
            time: 0,
            link: std::ptr::null(),
            plain_helper,
            memory_helper,
            system_helper,
            mxcsr: [MXCSR; 2],
            host_flags: 0,
            status: Status::default(),
            constants: CONSTANT_VALUES,
            data: [NO_PAGES; 3],
            targets: [NO_TARGET; TARGETS],
            counters: std::ptr::null(),
            has_announced: 0,
            cpu: std::ptr::null_mut(),
            bus: std::ptr::null::<vblub_ppc::Ram>(),
            checkstop: None,
            pages: Pages::default(),
            data_of_segment: [[0; PAGES / 64]; 16],
            segments: [0; 16],
            ibat: [[0; 2]; 8],
            dbat: [[0; 2]; 8],
            segment_numbers: HashMap::from_iter([(0, 0)]),
            next_number: 1,
            target_classes: 0,
            whole: None,
        })
    }

    /// Prepares for running code. The pointers must stay valid meanwhile.
    pub fn enter(&mut self, cpu: *mut Cpu, bus: &dyn Bus) {
        self.cpu = cpu;
        // SAFETY: only the lifetime changes. `Jit::enter` uses the pointer no
        // longer than the reference is valid.
        self.bus = unsafe {
            std::mem::transmute::<*const (dyn Bus + '_), *const (dyn Bus + 'static)>(bus)
        };
    }

    pub fn clear_data(&mut self) {
        if let Some(whole) = &mut self.whole {
            return whole.clear();
        }
        self.data = [NO_PAGES; 3];
        self.data_of_segment = Default::default();
    }

    /// Forgets the pages of a segment.
    fn drop_data_segment(&mut self, segment: usize) {
        if let Some(whole) = &mut self.whole {
            // Its pages stay in the space that they belong to.
            return whole.change_segments();
        }
        let places = std::mem::take(&mut self.data_of_segment[segment]);
        for (n, mut places) in (0..).step_by(64).zip(places) {
            while places != 0 {
                let place = n + places.trailing_zeros() as usize;
                self.data[1].pages[place] = NO_PAGE;
                self.data[2].pages[place] = NO_PAGE;
                places &= places - 1;
            }
        }
    }

    /// Forgets the pages that `tlbie` names.
    pub fn drop_data_class(&mut self, address: u32) {
        if let Some(whole) = &mut self.whole {
            return whole.drop_class(address);
        }
        let class = (address >> 12) as usize % 64;
        for table in &mut self.data[1..] {
            for page in table.pages.iter_mut().skip(class).step_by(64) {
                *page = NO_PAGE;
            }
        }
    }

    /// Takes over the state of the processor that decides which blocks run.
    /// Returns None if none may, because of an interrupt or tracing.
    pub fn update_mode(&mut self, cpu: &Cpu) -> Option<Mode> {
        // What depends on these registers is only used while addresses are
        // translated. Mac OS 9 writes them all for every task, with translation
        // off, and often in the end they are as before.
        let (fetches, accesses) = (cpu.msr & msr::IR != 0, cpu.msr & msr::DR != 0);
        if fetches && !are_same_blocks(&self.ibat, &cpu.ibat) {
            self.ibat = cpu.ibat;
            self.clear_targets();
        }
        if accesses && self.whole.is_none() && !are_same_blocks(&self.dbat, &cpu.dbat) {
            self.update_data_blocks(cpu);
        }
        // Comparing them here, and not at mtsr, also finds registers that were
        // changed from outside, and does not believe an mtsr that failed.
        if (fetches || accesses) && !are_same(&self.segments, &cpu.sr) {
            self.update_segments(cpu);
        }
        self.table = match &mut self.whole {
            Some(whole) => {
                whole.choose(cpu);
                whole.table()
            }
            None => (&raw const self.data[data_table(cpu.msr)]).cast(),
        };
        let interrupt =
            cpu.msr & msr::EE != 0 && (cpu.external_interrupt || cpu.decrementer_pending);
        let stop = interrupt || cpu.msr & (msr::SE | msr::BE) != 0;
        let mode = Mode::new(cpu.msr);
        let number = if stop { STOP } else { mode.number() };
        self.mode = u64::from(number) << 32;
        (!stop).then_some(mode)
    }

    fn update_data_blocks(&mut self, cpu: &Cpu) {
        // Data BATs do not lead to code. Mac OS X moves two of them all the time
        // to copy memory, so only what they map is dropped.
        for n in 0..8 {
            let (old, new) = (self.dbat[n], cpu.dbat[n]);
            if old != new {
                self.dbat[n] = new;
                self.drop_data_block(old[0]);
                self.drop_data_block(new[0]);
            }
        }
    }

    /// Forgets the pages in the block of a BAT with this upper half.
    fn drop_data_block(&mut self, upper: u32) {
        // Valid neither for the supervisor nor for users
        if upper & 3 == 0 {
            return;
        }
        // Address bits that the block's size leaves free
        let free = (upper & 0x1ffc) << 15 | 0x1_ffff;
        let first = (upper & !free) as usize >> 12;
        for place in first..=first + (free as usize >> 12).min(PAGES - 1) {
            for table in &mut self.data[1..] {
                let entry = &mut table.pages[place % PAGES];
                let inside = |page: u32| (page ^ upper) & PAGE & !free == 0;
                if inside(entry.load) || inside(entry.store) {
                    *entry = NO_PAGE;
                }
            }
        }
    }

    fn update_segments(&mut self, cpu: &Cpu) {
        for (segment, value) in cpu.sr.into_iter().enumerate() {
            if self.segments[segment] != value {
                self.segments[segment] = value;
                self.drop_data_segment(segment);
                self.segment_keys[segment] = segment_key(self.segment_number(value));
            }
        }
    }

    /// The number for the contents of a segment register
    fn segment_number(&mut self, value: u32) -> u32 {
        if let Some(number) = self.segment_numbers.get(&value) {
            return *number;
        }
        if self.segment_numbers.len() == KNOWN_SEGMENTS || self.next_number == SEGMENT_NUMBERS {
            // This gives numbers to the current contents, with `value`.
            self.clear_targets();
            return self.segment_numbers[&value];
        }
        let number = self.next_number;
        self.next_number += 1;
        self.segment_numbers.insert(value, number);
        number
    }

    /// Brings the FPSCR up to date.
    pub fn settle_status(&mut self, cpu: &mut Cpu) {
        let status = std::mem::take(&mut self.status);
        if status.instruction != 0 {
            cpu.repeat_status(Instruction(status.instruction), status.operands);
        }
        if status.compared != 0 {
            let compared = (status.compared & !KNOWN) << fpscr::FPRF_SHIFT;
            cpu.fpscr = cpu.fpscr & !fpscr::FPCC | compared;
        }
        if status.inexact != 0 {
            let inexact = if status.inexact & 1 != 0 {
                fpscr::FI
            } else {
                0
            };
            cpu.fpscr = cpu.fpscr & !(fpscr::FR | fpscr::FI) | inexact;
        }
    }

    /// Takes over VSCR[NJ].
    pub fn update_vector_mode(&mut self, cpu: &Cpu) {
        let flush = cpu.vscr & VSCR_NJ != 0;
        self.mxcsr[1] = MXCSR | if flush { MXCSR_FLUSH } else { 0 };
        self.constants[Constant::Flushed as usize] = words(u32::from(!flush));
        self.constants[Constant::LeastDoubled as usize] =
            words(if flush { 0x0080_0000 << 1 } else { 1 });
    }

    /// Takes over FPSCR[NI]. The fast way of the arithmetic instructions never
    /// has a denormalized result. The careful one goes to the interpreter if the
    /// host notes an exception. If one is noted from the start, it always does,
    /// and generated code needs no test of its own.
    ///
    /// The host's own way to flush results would not do: Rust code runs with
    /// this value, too.
    pub fn update_scalar_mode(&mut self, cpu: &Cpu) {
        let flush = cpu.fpscr & fpscr::NI != 0;
        self.mxcsr[0] = MXCSR | if flush { MXCSR_HAPPENED } else { 0 };
    }

    /// Drops all blocks and translations.
    pub fn clear(&mut self) {
        self.pages.clear();
        self.clear_tables();
    }

    fn clear_tables(&mut self) {
        self.clear_data();
        self.clear_targets();
    }

    fn clear_targets(&mut self) {
        self.target_classes = 0;
        self.segment_numbers.clear();
        if self.next_number > SEGMENT_NUMBERS - 16 {
            // Numbers start again, and old entries could seem valid.
            self.targets = [NO_TARGET; TARGETS];
            self.next_number = 0;
        }
        // Nothing has the new numbers yet.
        for segment in 0..16 {
            let number = self.segment_number(self.segments[segment]);
            self.segment_keys[segment] = segment_key(number);
        }
    }

    /// Forgets the targets in one page. Their places are next to each other.
    fn drop_targets_of_page(&mut self, page: u32) {
        let first = page as usize / 4 % TARGETS;
        for target in &mut self.targets[first..first + INSTRUCTIONS_PER_PAGE] {
            // The lower half of a key is the address.
            if target.key as u32 & PAGE == page {
                *target = NO_TARGET;
            }
        }
    }

    /// Forgets the targets that `tlbie` names.
    fn drop_targets_of_class(&mut self, address: u32) {
        let class = address >> 12 & 63;
        if self.target_classes >> class & 1 == 0 {
            return;
        }
        self.target_classes &= !(1 << class);
        let first = (address & PAGE) as usize / 4 % TARGETS;
        for target in &mut self.targets[first..first + INSTRUCTIONS_PER_PAGE] {
            if target.key as u32 >> 12 & 63 == class {
                *target = NO_TARGET;
            }
        }
    }

    /// Lets `find` in generated code lead from an address to a block.
    ///
    /// The segment is part of the key even if it did not lead to the block,
    /// because the address is real, which the mode says, or in a BAT. Such a
    /// block is right for all contents of the segment, also for those of a
    /// direct-store segment, so there may be more targets than necessary, but
    /// no wrong ones. Changing a BAT forgets them all.
    pub fn add_target(&mut self, address: u32, code: *const u8) {
        self.target_classes |= 1 << (address >> 12 & 63);
        let segment = self.segment_keys[(address >> 28) as usize];
        let key = self.mode | u64::from(address) ^ segment;
        self.targets[key as usize / 4 % TARGETS] = Target { key, code };
    }

    /// Prepares for instructions that change what the tables depend on, except
    /// segment registers and BATs, which `update_mode` looks at afterwards. It does
    /// no harm if the instruction then raises an exception.
    pub fn before(&mut self, cpu: &Cpu, bus: &dyn Bus, i: Instruction) {
        if i.opcode() != 31 {
            return;
        }
        let value = cpu.gpr[i.rd()];
        match i.extended_opcode() {
            // tlbie
            306 => {
                let address = cpu.gpr[i.rb()];
                self.drop_class(address);
                self.has_announced = 1;
            }
            // mtspr
            467 => match i.spr() {
                // SDR1
                25 => self.clear_tables(),
                // HID0: ICFI invalidates the instruction cache, after which the
                // guest may rely on seeing changed code everywhere.
                1008 if value & hid0::ICFI != 0 => self.clear(),
                // Of the others, only this bit has to do with addresses: it
                // switches BATs 4-7 on.
                1008 if cpu.uses_high_bats(value) != cpu.uses_high_bats(cpu.hid0) => {
                    self.clear_tables();
                }
                _ => {}
            },
            // icbi
            982 => {
                let base = if i.ra() == 0 { 0 } else { cpu.gpr[i.ra()] };
                let address = base.wrapping_add(cpu.gpr[i.rb()]);
                if let Some(physical) = cpu.data_address(bus, address, false) {
                    self.invalidate_lines(physical & PAGE, 1 << (physical >> 5 & 127));
                    self.has_announced = 1;
                }
            }
            _ => {}
        }
    }

    /// Does the same for the instructions of another processor.
    pub fn obey(&mut self, notices: &Notices) {
        for address in notices.translations() {
            self.drop_class(address);
        }
        let Some(code) = notices.code() else {
            self.clear();
            return;
        };
        for &(page, lines) in code {
            self.invalidate_lines(page, lines);
        }
    }

    /// `tlbie`
    fn drop_class(&mut self, address: u32) {
        self.drop_data_class(address);
        self.drop_targets_of_class(address);
    }

    fn invalidate_lines(&mut self, page: u32, lines: u128) {
        // Jumps lead directly only to blocks of the same page.
        for page in self.pages.invalidate_lines(page, lines) {
            self.drop_targets_of_page(page);
        }
    }

    /// Makes sure that the page of `address` is in the table, if it is plain
    /// memory that may be accessed.
    fn find_page(&mut self, cpu: &Cpu, bus: &dyn Bus, address: u32, store: bool) -> bool {
        if let Some(whole) = &mut self.whole {
            return find_whole_page(whole, cpu, bus, address, store);
        }
        let table = &mut self.data[data_table(cpu.msr)];
        let place = (address >> 12) as usize % PAGES;
        let entry = &mut table.pages[place];
        let page = address & PAGE;
        if page == if store { entry.store } else { entry.load } {
            return true;
        }
        let Some((physical, zeroing)) = cpu.data_translation(bus, page, store) else {
            return false;
        };
        let Some(memory) = bus.direct_page(physical, store) else {
            return false;
        };
        let distance = (memory.as_ptr() as u64).wrapping_sub(page.into());
        if entry.distance != distance {
            *entry = NO_PAGE;
        }
        entry.distance = distance;
        table.no_zeroing[place] = u8::from(!zeroing);
        table.physical[place] =
            (physical & PAGE).wrapping_sub(page) | u32::from(!bus.has_reservations(physical));
        self.data_of_segment[(address >> 28) as usize][place / 64] |= 1 << (place % 64);
        if store {
            entry.store = page;
        } else {
            entry.load = page;
        }
        true
    }

    fn interpret(&mut self, cpu: &mut Cpu, bus: &dyn Bus, i: Instruction) -> Exit {
        cpu.cr = pack_cr(self.cr);
        if matches!(i.opcode(), 59 | 63) {
            self.settle_status(cpu);
        }
        let result = cpu.run_fetched(i, bus);
        self.cr = unpack_cr(cpu.cr);
        // Opcode 63 has everything that writes the FPSCR as a whole.
        if i.opcode() == 63 {
            self.update_scalar_mode(cpu);
        }
        // mtvscr
        if i.0 & (63 << 26 | 0x7ff) == 4 << 26 | 1604 {
            self.update_vector_mode(cpu);
        }
        match result {
            Ok(true) => Exit::None,
            Ok(false) => Exit::Exception,
            Err(checkstop) => {
                self.checkstop = Some(checkstop);
                Exit::Exception
            }
        }
    }
}

/// `Context::find_page` for whole tables
fn find_whole_page(whole: &mut Whole, cpu: &Cpu, bus: &dyn Bus, address: u32, store: bool) -> bool {
    if whole.has(address, store) {
        return true;
    }
    let page = address & PAGE;
    let Some((physical, zeroing)) = cpu.data_translation(bus, page, store) else {
        return false;
    };
    let Some(memory) = bus.direct_page(physical, store) else {
        return false;
    };
    whole.insert(
        page,
        Found {
            distance: (memory.as_ptr() as u64).wrapping_sub(page.into()),
            physical: (physical & PAGE).wrapping_sub(page)
                | u32::from(!bus.has_reservations(physical)),
            store,
            zeroing,
        },
    );
    true
}

/// The host's MXCSR without the flags of past exceptions. Rust code may only
/// run with the usual one.
fn host_mode() -> u32 {
    let mut value = 0_u32;
    // SAFETY: this only stores the register in `value`.
    unsafe {
        std::arch::asm!("stmxcsr [{}]", in(reg) &raw mut value, options(nostack, preserves_flags));
    }
    value & !0x3f
}

/// Interprets an instruction that does not access memory. Generated code calls
/// this with the `pc` already set.
extern "sysv64" fn plain_helper(context: *mut Context, instruction: u32) -> u32 {
    debug_assert_eq!(host_mode(), MXCSR);
    // SAFETY: generated code passes the context that it was entered with, and
    // uses neither it nor the processor during the call. `Jit::enter` holds
    // exclusive references to both.
    let (context, cpu, bus) = unsafe {
        let context = &mut *context;
        let (cpu, bus) = (context.cpu, context.bus);
        (context, &mut *cpu, &*bus)
    };
    context.interpret(cpu, bus, Instruction(instruction)) as u32
}

/// Interprets a load or store if it stays in plain memory. Otherwise it does
/// nothing and asks for the interpreter, which also knows the time that
/// devices need.
extern "sysv64" fn memory_helper(context: *mut Context, instruction: u32) -> u32 {
    debug_assert_eq!(host_mode(), MXCSR);
    // SAFETY: as in `plain_helper`
    let (context, cpu, bus) = unsafe {
        let context = &mut *context;
        let (cpu, bus) = (context.cpu, context.bus);
        (context, &mut *cpu, &*bus)
    };
    let i = Instruction(instruction);
    let Some(operand) = memory_operand(cpu, i) else {
        return Exit::Interpret as u32;
    };
    if let Some(whole) = &mut context.whole {
        whole.count(operand.address);
    }
    let is_aligned = operand.address.is_multiple_of(4) || !needs_alignment(i);
    if is_aligned
        && operand.bytes != 0
        && cpu
            .data_address(bus, operand.address, operand.store)
            .is_some()
    {
        let last = operand.address.wrapping_add(operand.bytes - 1);
        for address in [operand.address, last] {
            if !context.find_page(cpu, bus, address, operand.store) {
                return Exit::Interpret as u32;
            }
        }
    }
    context.interpret(cpu, bus, i) as u32
}

/// Interprets an instruction that may change the state of the processor, and
/// prepares for the block at the new `pc`. It returns 0 also after entering the
/// handler of an exception.
extern "sysv64" fn system_helper(context: *mut Context, instruction: u32) -> u32 {
    debug_assert_eq!(host_mode(), MXCSR);
    // SAFETY: as in `plain_helper`
    let (context, cpu, bus) = unsafe {
        let context = &mut *context;
        let (cpu, bus) = (context.cpu, context.bus);
        (context, &mut *cpu, &*bus)
    };
    let i = Instruction(instruction);
    // An instruction that begins a nap takes no time, which only the machine
    // can arrange.
    let is_mtmsr = i.opcode() == 31 && i.extended_opcode() == 146;
    if is_mtmsr && cpu.gpr[i.rd()] & msr::POW != 0 {
        return Exit::Interpret as u32;
    }
    context.before(cpu, bus, i);
    context.interpret(cpu, bus, i);
    if context.checkstop.is_some() {
        return Exit::Exception as u32;
    }
    context.update_mode(cpu);
    Exit::None as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Jit;
    use std::sync::Mutex;
    use vblub_ppc::{BusError, Ram};

    /// Which of the pages 0x2000_0000 and 0x2002_0000 remain after a data BAT
    /// changed
    #[test]
    fn a_data_bat_drops_what_it_maps() {
        const BLOCK: u32 = 0x2000_0000;
        const NEXT: u32 = BLOCK + 0x2_0000;
        let page = |address| DataPage {
            load: address,
            store: address,
            ..NO_PAGE
        };
        let on = |address| address | 2;
        for (before, after, kept) in [
            // Switched off: nothing depends on it.
            ([0, 0x12], [0, 0x0004_0012], [true, true]),
            ([on(BLOCK), 0x12], [0, 0x12], [false, true]),
            ([0, 0x12], [on(NEXT), 0x12], [true, false]),
            ([on(BLOCK), 0x12], [on(NEXT), 0x12], [false, false]),
            // Only protection, only WIMG, only the mode
            ([on(BLOCK), 0x12], [on(BLOCK), 0x11], [false, true]),
            ([on(BLOCK), 0x12], [on(BLOCK), 0x2a], [false, true]),
            ([on(BLOCK), 0x12], [BLOCK | 1, 0x12], [false, true]),
            // 256 KB
            ([on(BLOCK) | 4, 0x12], [0, 0x12], [false, false]),
            // 256 MB, more than the table has pages
            ([on(BLOCK) | 0x1ffc, 0x12], [0, 0], [false, false]),
            // Other addresses with the same places
            ([on(0x3000_0000), 0x12], [0, 0], [true, true]),
        ] {
            let mut context = Context::new();
            let mut cpu = Cpu::new(0);
            cpu.msr = msr::DR;
            cpu.dbat[1] = before;
            context.update_mode(&cpu);
            let places = [BLOCK, NEXT].map(|address| (address >> 12) as usize % PAGES);
            for (place, address) in places.into_iter().zip([BLOCK, NEXT]) {
                context.data[1].pages[place] = page(address);
                context.data[2].pages[place] = page(address);
            }
            // Without translation, nothing depends on it yet.
            (cpu.msr, cpu.dbat[1]) = (msr::IR, after);
            context.update_mode(&cpu);
            for table in &context.data[1..] {
                assert!(
                    places
                        .iter()
                        .all(|place| table.pages[*place].load != NO_PAGE.load)
                );
            }
            cpu.msr = msr::DR;
            context.update_mode(&cpu);
            for table in &context.data[1..] {
                let remaining = places.map(|place| table.pages[place].load != NO_PAGE.load);
                assert_eq!(remaining, kept, "{before:x?} to {after:x?}");
            }
        }
    }

    /// RAM with the page of a device in it, for processors that tell each other
    /// about changes
    struct WithDevice {
        ram: Ram,
        device: Option<u32>,
        notices: Mutex<Notices>,
    }

    impl Bus for WithDevice {
        fn read_u8(&self, address: u32) -> Result<u8, BusError> {
            self.ram.read_u8(address)
        }
        fn read_u16(&self, address: u32) -> Result<u16, BusError> {
            self.ram.read_u16(address)
        }
        fn read_u32(&self, address: u32) -> Result<u32, BusError> {
            self.ram.read_u32(address)
        }
        fn read_u64(&self, address: u32) -> Result<u64, BusError> {
            self.ram.read_u64(address)
        }
        fn write_u8(&self, address: u32, value: u8) -> Result<(), BusError> {
            self.ram.write_u8(address, value)
        }
        fn write_u16(&self, address: u32, value: u16) -> Result<(), BusError> {
            self.ram.write_u16(address, value)
        }
        fn write_u32(&self, address: u32, value: u32) -> Result<(), BusError> {
            self.ram.write_u32(address, value)
        }
        fn write_u64(&self, address: u32, value: u64) -> Result<(), BusError> {
            self.ram.write_u64(address, value)
        }
        fn compare_exchange_u32(
            &self,
            address: u32,
            expected: u32,
            new: u32,
        ) -> Result<bool, BusError> {
            self.ram.compare_exchange_u32(address, expected, new)
        }
        fn direct_page(&self, address: u32, store: bool) -> Option<&[AtomicU64]> {
            let is_device = self.device == Some(address & PAGE);
            (!is_device).then(|| self.ram.direct_page(address, store))?
        }
        fn direct_pages_version(&self) -> u32 {
            self.device.unwrap_or(0)
        }
        fn announce_translation(&self, address: u32) {
            self.notices.lock().unwrap().add_translation(address);
        }
        fn announce_code(&self, physical: u32) {
            self.notices.lock().unwrap().add_code(physical);
        }
    }

    /// One processor changes code and the page table. The other goes on with
    /// what it knows until it obeys.
    #[test]
    fn changes_of_another_processor_take_effect() {
        const CODE: u32 = 0x1000;
        const TABLE: u32 = 0x1_0000;
        // The place of the entry follows from address and segment.
        const VSID: u32 = 0x12_3456;
        const ENTRY: u32 = TABLE + 0x39b * 64;
        const ADDRESS: u32 = 0x3abc_d000;
        const PAGES: [u32; 2] = [0x3000, 0x4000];
        // addi r6, r6, value
        let add = |value: u32| 14 << 26 | 6 << 21 | 6 << 16 | value;
        // lwz r5, 0(r4), then the addition, and back
        let program = [32 << 26 | 5 << 21 | 4 << 16, add(1), 0x4bff_fff8];
        // stw r7, 0(r8), then icbi 0, r8 or tlbie r9
        let store = 36 << 26 | 7 << 21 | 8 << 16;
        let icbi = 31 << 26 | 8 << 11 | 982 << 1;
        let tlbie = 31 << 26 | 9 << 11 | 306 << 1;

        let translators = [false, true].map(|all| Jit::both_kinds().map(|jit| (all, jit)));
        for (all, mut jit) in translators.into_iter().flatten() {
            let bus = WithDevice {
                ram: Ram::new(0x2_0000),
                device: None,
                notices: Mutex::default(),
            };
            for (address, word) in (CODE..).step_by(4).zip(program) {
                bus.write_u32(address, word).unwrap();
            }
            for (value, page) in (100..).zip(PAGES) {
                bus.write_u32(page, value).unwrap();
            }
            let entry = 1 << 31 | VSID << 7 | 0xabcd >> 10;
            bus.write_u32(ENTRY, entry).unwrap();
            bus.write_u32(ENTRY + 4, PAGES[0] | 2).unwrap();

            let mut cpu = Cpu::new(1);
            (cpu.pc, cpu.msr, cpu.sdr1) = (CODE, msr::IR | msr::DR, TABLE);
            (cpu.ibat[0], cpu.dbat[0]) = ([2, 2], [2, 2]);
            cpu.sr[3] = VSID;
            cpu.gpr[4] = ADDRESS;
            let mut round = |obeyed: Option<Notices>| {
                if let Some(notices) = obeyed {
                    cpu.obey(&notices);
                    jit.obey(&notices);
                }
                cpu.gpr[6] = 0;
                let mut left = 300;
                while left != 0 {
                    left -= jit.run(&mut cpu, &bus, left, 0).unwrap();
                    if left != 0 {
                        jit.interpret(&mut cpu, &bus).unwrap();
                        left -= 1;
                    }
                }
                (cpu.gpr[5], cpu.gpr[6])
            };
            let mut other = Cpu::new(0);
            other.msr = 0;
            let mut change = |address, value, instruction| {
                other.gpr[7..10].copy_from_slice(&[value, address, ADDRESS]);
                for instruction in [store, instruction] {
                    let i = Instruction(instruction);
                    assert_eq!(other.run_fetched(i, &bus), Ok(true));
                }
                let mut notices = std::mem::take(&mut *bus.notices.lock().unwrap());
                assert!(!notices.is_empty());
                if all {
                    // More than are kept
                    (0..1000).for_each(|n| notices.add_code(n << 12));
                }
                notices
            };

            assert_eq!(round(None), (100, 100));
            let notices = change(CODE + 4, add(2), icbi);
            assert_eq!(round(None), (100, 100));
            assert_eq!(round(Some(notices)), (100, 200));
            let notices = change(ENTRY + 4, PAGES[1] | 2, tlbie);
            assert_eq!(round(None), (100, 200));
            assert_eq!(round(Some(notices)), (101, 200));
        }
    }

    /// A page that becomes one of a device is not accessed directly any more, not
    /// even with translation off.
    #[test]
    fn a_new_device_is_left_to_the_machine() {
        const CODE: u32 = 0x1000;
        const PAGE: u32 = 0x3000;
        // lwz r5, 0(r4), and back
        let program = [32 << 26 | 5 << 21 | 4 << 16, 0x4bff_fffc];
        for mut jit in Jit::both_kinds() {
            let mut bus = WithDevice {
                ram: Ram::new(0x1_0000),
                device: None,
                notices: Mutex::default(),
            };
            for (address, word) in (CODE..).step_by(4).zip(program) {
                bus.write_u32(address, word).unwrap();
            }
            let mut cpu = Cpu::new(0);
            (cpu.pc, cpu.msr, cpu.gpr[4]) = (CODE, 0, PAGE);
            assert_eq!(jit.run(&mut cpu, &bus, 300, 0), Ok(300));
            assert_eq!(cpu.pc, CODE);
            bus.device = Some(PAGE);
            assert_eq!(jit.run(&mut cpu, &bus, 300, 0), Ok(0));
        }
    }

    /// What takes effect on whole tables, which only exist there
    #[cfg(unix)]
    mod changes {
        use super::*;
        use crate::whole;

        /// Numbers for tests, the same in each run
        struct Random(u32);

        impl Random {
            fn below(&mut self, limit: u32) -> u32 {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 17;
                self.0 ^= self.0 << 5;
                ((u64::from(self.0) * u64::from(limit)) >> 32) as u32
            }
        }

        /// A processor that changes everything that addresses depend on, with whole
        /// tables
        struct Changes {
            bus: WithDevice,
            cpu: Cpu,
            context: Box<Context>,
            random: Random,
        }

        impl Changes {
            const TABLES: [u32; 2] = [0x1_0000, 0x2_0000];
            const RAM: u32 = 0x4_0000;
            const DATA: u32 = 0x3_0000;
            const SEGMENTS: [u32; 4] = [0, 1, 2, 15];
            /// Within a segment. Some have the same class for `tlbie`.
            const PAGES: [u32; 6] = [0, 1, 0x40, 0x1ff, 0x200, 0xffff];
            const HIGH_BATS: u32 = 1 << 23;

            fn new(seed: u32) -> Self {
                let bus = WithDevice {
                    ram: Ram::new(Self::RAM as usize),
                    device: None,
                    notices: Mutex::default(),
                };
                let mut cpu = Cpu::new(0);
                (cpu.msr, cpu.sdr1) = (msr::DR, Self::TABLES[0]);
                let mut context = Context::new();
                context.whole = Some(Box::new(Whole::new().unwrap()));
                context.update_mode(&cpu);
                Self {
                    bus,
                    cpu,
                    context,
                    random: Random(seed),
                }
            }

            fn pick<T: Copy>(&mut self, list: &[T]) -> T {
                list[self.random.below(list.len() as u32) as usize]
            }

            fn address(&mut self) -> u32 {
                self.pick(&Self::SEGMENTS) << 28 | self.pick(&Self::PAGES) << 12
            }

            /// As the machine does it, also while the processor is in user mode
            fn execute(&mut self, instruction: u32, value: u32) {
                let i = Instruction(31 << 26 | 3 << 21 | instruction);
                let msr = std::mem::replace(&mut self.cpu.msr, 0);
                self.cpu.gpr[3] = value;
                self.context.before(&self.cpu, &self.bus, i);
                assert_eq!(self.cpu.run_fetched(i, &self.bus), Ok(true));
                self.cpu.msr = msr;
            }

            fn move_to_spr(&mut self, number: u32, value: u32) {
                let field = (number & 31) << 16 | (number >> 5) << 11;
                self.execute(field | 467 << 1, value);
            }

            /// Writes an entry of a page table, and says so with `tlbie`.
            fn change_page(&mut self) {
                let table = self.pick(&Self::TABLES);
                let (vsid, page) = (self.random.below(3), self.pick(&Self::PAGES));
                let group = table + Self::group(vsid, page);
                let upper = 1 << 31 | vsid << 7 | page >> 10;
                let place = (group..group + 64)
                    .step_by(8)
                    .find(|place| [0, upper].contains(&self.bus.read_u32(*place).unwrap()))
                    .expect("the group is full");
                let to = Self::DATA + (self.random.below(16) << 12);
                // Write-through or not, and the protection
                let bits = self.random.below(2) << 6 | self.random.below(4);
                let upper = if self.random.below(5) == 0 { 0 } else { upper };
                self.bus.write_u32(place, upper).unwrap();
                self.bus.write_u32(place + 4, to | bits).unwrap();
                // Any address of the class will do.
                let address = (page % 64) << 12 | self.random.below(1 << 14) << 18;
                if self.random.below(2) == 0 {
                    self.execute(3 << 11 | 306 << 1, address);
                } else {
                    // Another processor did it.
                    let mut notices = Notices::default();
                    notices.add_translation(address);
                    self.cpu.obey(&notices);
                    self.context.obey(&notices);
                }
            }

            fn change(&mut self) {
                match self.random.below(16) {
                    0..=4 => self.change_page(),
                    5..=7 => {
                        // A few contents, so that spaces come back, with key bits
                        let number = self.pick(&Self::SEGMENTS);
                        let value = self.random.below(3) | self.random.below(4) << 29;
                        self.execute(number << 16 | 210 << 1, value);
                    }
                    8 | 9 => {
                        let number = self.pick(&[536, 538, 568]);
                        let upper = match self.random.below(3) {
                            0 => 0,
                            _ => {
                                let size = self.pick(&[0, 1, 0xf, 0x7ff, 0x400]) << 2;
                                self.address() & 0xfffe_0000 & !(size << 15)
                                    | size
                                    | self.random.below(4)
                            }
                        };
                        self.move_to_spr(number, upper);
                    }
                    10 => {
                        // The block shows the first 128 KB or the next.
                        let number = self.pick(&[537, 539, 569]);
                        let lower = self.random.below(2) << 17 | self.random.below(4);
                        self.move_to_spr(number, lower);
                    }
                    11 if self.random.below(4) == 0 => {
                        let table = self.pick(&Self::TABLES);
                        self.move_to_spr(25, table);
                    }
                    12 if self.random.below(4) == 0 => {
                        self.move_to_spr(1008, self.cpu.hid0 ^ Self::HIGH_BATS);
                    }
                    13 if self.random.below(4) == 0 => {
                        // As `Jit::run` when the version of the direct pages changes
                        let data = Self::DATA + (self.random.below(16) << 12);
                        // Also one that real addresses lead to
                        self.bus.device = Some(self.pick(&[data, 0x1000]));
                        self.context.clear_data();
                    }
                    _ => {
                        let data = self.pick(&[0, msr::DR, msr::DR, msr::DR | msr::PR]);
                        self.cpu.msr = data | self.pick(&[0, msr::IR]);
                    }
                }
            }

            fn group(vsid: u32, page: u32) -> u32 {
                ((vsid ^ page) & 0x3ff) * 64
            }

            /// All that the page tables contain
            fn tables(&self) -> Vec<u32> {
                let mut words = vec![];
                for (table, page) in Self::TABLES
                    .into_iter()
                    .flat_map(|t| Self::PAGES.map(|p| (t, p)))
                {
                    for group in [0, 1, 2].map(|vsid| table + Self::group(vsid, page)) {
                        let group = (group..group + 64).step_by(4);
                        words.extend(group.map(|address| self.bus.read_u32(address).unwrap()));
                    }
                }
                words
            }

            /// Compares each entry with what a processor finds that knows nothing yet.
            /// Returns how many there are.
            fn check(&mut self) -> u32 {
                let mut new = Cpu::new(0);
                (new.msr, new.sr, new.dbat) = (self.cpu.msr, self.cpu.sr, self.cpu.dbat);
                (new.sdr1, new.hid0, new.pvr) = (self.cpu.sdr1, self.cpu.hid0, self.cpu.pvr);
                let whole = self.context.whole.as_ref().unwrap();
                let before = self.tables();
                let mut count = 0;
                for segment in Self::SEGMENTS {
                    for page in Self::PAGES {
                        let address = segment << 28 | page << 12;
                        for (store, part) in [(false, whole::LOAD), (true, whole::STORE)] {
                            let entry = whole.entry(address, part);
                            if entry == 0 {
                                continue;
                            }
                            count += 1;
                            let (physical, zeroing) = new
                                .data_translation(&self.bus, address, store)
                                .expect("the page may not be accessed");
                            let memory = self.bus.direct_page(physical, store).expect("a device");
                            let pointer = entry.wrapping_add(address.into());
                            assert_eq!(pointer, memory.as_ptr() as u64, "{address:x} {store}");
                            let found = whole.entry(address, whole::PHYSICAL) as u32;
                            assert_eq!(found.wrapping_add(address) & PAGE, physical & PAGE);
                            if store {
                                let zero = whole.entry(address, whole::ZERO);
                                assert_eq!(zero, if zeroing { entry } else { 0 });
                            }
                        }
                        if whole.entry(address, whole::STORE) == 0 {
                            assert_eq!(whole.entry(address, whole::ZERO), 0);
                        }
                    }
                }
                // So the bits for "referenced" and "changed" were set already.
                assert_eq!(self.tables(), before);
                count
            }
        }

        /// After each change, no entry may be left that a new processor would not
        /// find.
        #[test]
        fn whole_tables_keep_nothing_old() {
            let (mut kept, mut found) = (0, 0);
            for seed in 1..=40 {
                let mut changes = Changes::new(0x1234_5677_u32.wrapping_mul(seed));
                for _ in 0..2500 {
                    // Several changes may come before the next access.
                    for _ in 0..=changes.random.below(3) {
                        changes.change();
                    }
                    changes.context.update_mode(&changes.cpu);
                    kept += changes.check();
                    for _ in 0..6 {
                        let (address, store) = (changes.address(), changes.random.below(2) == 0);
                        let Changes {
                            context, cpu, bus, ..
                        } = &mut changes;
                        if context.find_page(cpu, bus, address, store) {
                            found += 1;
                        }
                    }
                    changes.check();
                }
            }
            assert!(kept > 100_000 && found > 100_000, "{kept} {found}");
        }
    }

    /// The helper may only do accesses that touch no device, not even with their
    /// last bytes: only the machine knows the time that those take.
    #[test]
    fn accesses_that_end_in_a_device_are_left_to_the_machine() {
        const BORDER: u32 = 0x3000;
        const VALUE: u32 = 0x1122_3344;
        let (lwz, stw) = (32 << 26 | 3 << 21, 36 << 26 | 3 << 21);
        for (instruction, address, device, expected) in [
            (lwz, BORDER - 4, None, Exit::None),
            (stw, BORDER - 4, None, Exit::None),
            (lwz, BORDER - 2, None, Exit::None),
            (stw, BORDER - 2, None, Exit::None),
            (lwz, BORDER - 2, Some(BORDER), Exit::Interpret),
            (stw, BORDER - 2, Some(BORDER), Exit::Interpret),
            (lwz, BORDER, Some(BORDER), Exit::Interpret),
            (stw, BORDER, Some(BORDER), Exit::Interpret),
        ] {
            let bus = WithDevice {
                ram: Ram::new(0x1_0000),
                device,
                notices: Mutex::default(),
            };
            // The bus knows words only at multiples of four.
            for (n, byte) in (address..).zip([0x55, 0x66, 0x77, 0x88]) {
                bus.write_u8(n, byte).unwrap();
            }
            let word = || {
                let bytes = [0, 1, 2, 3].map(|n| bus.read_u8(address + n).unwrap());
                u32::from_be_bytes(bytes)
            };
            let mut cpu = Cpu::new(0);
            cpu.gpr[3] = VALUE;
            let mut context = Context::new();
            context.update_mode(&cpu);
            (context.cpu, context.bus) = (&raw mut cpu, &raw const bus);
            let name = format!("{instruction:x} at {address:x}, {device:x?}");
            let code = memory_helper(&raw mut *context, instruction | address);
            assert_eq!(code, expected as u32, "{name}");
            let result = (cpu.gpr[3], word());
            let after = match expected {
                Exit::None if instruction == lwz => (0x5566_7788, 0x5566_7788),
                Exit::None => (VALUE, VALUE),
                _ => (VALUE, 0x5566_7788),
            };
            assert_eq!(result, after, "{name}");
        }
    }

    /// When the numbers for segments start again, targets with the same numbers
    /// from before must be gone.
    #[test]
    fn segment_numbers_start_again_with_an_empty_table() {
        let mut context = Context::new();
        let mut cpu = Cpu::new(0);
        cpu.msr = msr::IR;
        let code = std::ptr::dangling();
        for value in 1..=8 {
            cpu.sr[2] = value;
            context.update_mode(&cpu);
            context.add_target(0x2000_0000, code);
        }
        let targets = |context: &Context| {
            let keys = context.targets.iter().map(|target| target.key);
            keys.filter(|key| *key != NO_TARGET.key).count()
        };
        assert_eq!(targets(&context), 8);
        for (next, kept) in [(SEGMENT_NUMBERS - 16, 8), (SEGMENT_NUMBERS - 15, 0)] {
            context.next_number = next;
            context.clear_targets();
            assert_eq!(targets(&context), kept);
        }
        // Also if a new value needs the last number
        context.add_target(0x2000_0000, code);
        context.next_number = SEGMENT_NUMBERS;
        cpu.sr[2] = 100;
        context.update_mode(&cpu);
        assert_eq!(targets(&context), 0);
        assert_eq!(context.segment_numbers.len(), 2);
    }

    #[test]
    fn condition_register_fields_become_bytes() {
        let fields = unpack_cr(0x1234_5678);
        assert_eq!(fields, [8, 7, 6, 5, 4, 3, 2, 1]);
        for cr in [0, 0x8421_1248, u32::MAX, 0x1234_5678] {
            assert_eq!(pack_cr(unpack_cr(cr)), cr);
        }
    }
}
