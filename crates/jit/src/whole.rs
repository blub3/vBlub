//! Tables with a place for every page of an address space, so no page pushes out
//! another, and what is known about an address space stays while the guest runs
//! in others.
//!
//! They reserve 544 MB of addresses for each processor, but only what is written
//! has memory: about 24 MB after a start of Leopard, and never more than 64 MB, or
//! 80 MB with the lists for `tlbie`. Where the system does not allow that, the small
//! tables of `context::DataTable` do the same work.

use std::{io, ops::Range, ptr::NonNull};
use vblub_ppc::{Cpu, msr};

const PAGES: usize = 1 << 20;
/// Address spaces that are kept while the guest runs in others
const SPACES: usize = 8;
/// One for each space and privilege, and one for real addresses
const TABLES: usize = 2 * SPACES + 1;
const REAL: usize = 2 * SPACES;

/// The parts of a table, one after the other. Except for the last one, each has
/// 8 bytes for a page: what to add to an address of the guest, or 0 if the page
/// is missing.
pub const LOAD: i32 = 0;
pub const STORE: i32 = (8 * PAGES) as i32;
/// For `dcbz`: the same as for stores, if it does not raise an exception
pub const ZERO: i32 = (16 * PAGES) as i32;
/// 4 bytes for a page: what to add for the physical address. The result is odd
/// where reservations do not work. Only valid if the page is not missing.
pub const PHYSICAL: i32 = (24 * PAGES) as i32;
const TABLE_BYTES: usize = 32 * PAGES;

/// The pages whose entries share a page of the host, 2 MB
const CHUNK: usize = 512;
const CHUNKS: usize = PAGES / CHUNK;
const CHUNKS_PER_SEGMENT: usize = CHUNKS / 16;
/// More chunks than this never have memory at the same time. Each needs up to
/// four pages of 4 KB, so all of them 64 MB.
const MOST_CHUNKS: usize = 4096;
/// Longest list of one class. All lists together have at most 16 MB.
const MOST_LISTED: usize = 1 << 16;

/// A set of chunks
type Chunks = [u64; CHUNKS / 64];

/// What the pages of a space depend on. The whole segment registers count,
/// because their key bits decide about permission.
#[derive(Clone, Copy, Default)]
struct Space {
    segments: [u32; 16],
    dbat: [[u32; 2]; 8],
    /// `Whole::choices` when it was chosen last
    chosen: u64,
}

/// What is known about a page
#[derive(Clone, Copy)]
pub struct Found {
    /// What to add to an address of the guest
    pub distance: u64,
    /// What to add for the physical one, see `PHYSICAL`
    pub physical: u32,
    pub store: bool,
    /// Whether `dcbz` works there
    pub zeroing: bool,
}

pub struct Whole {
    area: Area,
    spaces: [Space; SPACES],
    space: usize,
    /// The table that applies now
    table: usize,
    choices: u64,
    /// The segment registers may have changed since the space was chosen.
    wants_space: bool,
    /// Chunks with entries
    filled: Box<[Chunks; TABLES]>,
    /// Chunks that may have memory of the host, and how many they are
    present: Box<[Chunks; TABLES]>,
    present_count: usize,
    /// For each class of `tlbie`, the places that may have an entry: table and
    /// page
    classes: Box<[Vec<u32>; 64]>,
}

impl Whole {
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            area: Area::new()?,
            spaces: Default::default(),
            space: 0,
            table: REAL,
            choices: 0,
            wants_space: true,
            filled: Box::new([[0; CHUNKS / 64]; TABLES]),
            present: Box::new([[0; CHUNKS / 64]; TABLES]),
            present_count: 0,
            classes: Box::new([const { vec![] }; 64]),
        })
    }

    /// The start of the table that applies now. It stays valid as long as this
    /// object.
    pub fn table(&self) -> *const u8 {
        self.area.at(self.table, 0)
    }

    /// Has to be called whenever a segment register may have changed.
    pub fn change_segments(&mut self) {
        self.wants_space = true;
    }

    /// Chooses the table for this state of the processor.
    pub fn choose(&mut self, cpu: &Cpu) {
        if cpu.msr & msr::DR == 0 {
            self.table = REAL;
            return;
        }
        if self.wants_space {
            self.wants_space = false;
            self.choose_space(&cpu.sr);
        }
        // They may also have changed while other spaces were in use.
        if self.spaces[self.space].dbat != cpu.dbat {
            self.update_blocks(&cpu.dbat);
        }
        self.table = 2 * self.space + usize::from(cpu.msr & msr::PR != 0);
    }

    fn choose_space(&mut self, segments: &[u32; 16]) {
        let spaces = &self.spaces;
        self.choices += 1;
        self.space = (0..SPACES)
            .find(|n| spaces[*n].segments == *segments)
            .or_else(|| (0..SPACES).min_by_key(|n| spaces[*n].chosen))
            .unwrap_or(0);
        self.spaces[self.space].chosen = self.choices;
        for (segment, new) in segments.iter().enumerate() {
            let old = &mut self.spaces[self.space].segments[segment];
            if *old != *new {
                *old = *new;
                let first = segment * CHUNKS_PER_SEGMENT;
                for table in [2 * self.space, 2 * self.space + 1] {
                    self.drop_chunks(table, first, first + CHUNKS_PER_SEGMENT);
                }
            }
        }
    }

    fn update_blocks(&mut self, dbat: &[[u32; 2]; 8]) {
        for (n, new) in dbat.iter().enumerate() {
            let old = std::mem::replace(&mut self.spaces[self.space].dbat[n], *new);
            if old != *new {
                self.drop_block(old[0]);
                self.drop_block(new[0]);
            }
        }
    }

    /// Forgets the pages in the block of a BAT with this upper half, in the
    /// current space.
    fn drop_block(&mut self, upper: u32) {
        // Valid neither for the supervisor nor for users
        if upper & 3 == 0 {
            return;
        }
        // Address bits that the block's size leaves free. The size may be
        // nonsense; then these are not in a row, and all pages between the least
        // and the greatest address go.
        let free = (upper & 0x1ffc) << 15 | 0x1_ffff;
        let first = (upper & !free & 0xffff_f000) as usize >> 12;
        let last = (upper | free) as usize >> 12;
        for table in [2 * self.space, 2 * self.space + 1] {
            for chunk in first / CHUNK..=last / CHUNK {
                let (word, bit) = (chunk / 64, 1 << (chunk % 64));
                if self.filled[table][word] & bit == 0 {
                    continue;
                }
                let start = chunk * CHUNK;
                let pages = first.max(start)..(last + 1).min(start + CHUNK);
                if pages.len() == CHUNK {
                    // Otherwise a guest that changes large blocks all the time
                    // would pay for these pages again and again.
                    self.filled[table][word] &= !bit;
                }
                self.area.clear(table, pages);
            }
        }
    }

    fn drop_page(&mut self, table: usize, page: usize) {
        for part in [LOAD, STORE, ZERO] {
            self.area.write(table, part, page, 0);
        }
    }

    /// Forgets all entries from one chunk up to another.
    fn drop_chunks(&mut self, table: usize, first: usize, end: usize) {
        // Segments and whole tables have whole words.
        for word in first / 64..end / 64 {
            let mut chunks = std::mem::take(&mut self.filled[table][word]);
            while chunks != 0 {
                let chunk = 64 * word + chunks.trailing_zeros() as usize;
                self.area.clear(table, chunk * CHUNK..(chunk + 1) * CHUNK);
                chunks &= chunks - 1;
            }
        }
    }

    /// Forgets what `tlbie` names: all pages of its class, in all spaces.
    pub fn drop_class(&mut self, address: u32) {
        let class = (address >> 12) as usize % 64;
        let mut places = std::mem::take(&mut self.classes[class]);
        for place in places.drain(..) {
            self.drop_page(place as usize / PAGES, place as usize % PAGES);
        }
        // Keeps its memory.
        self.classes[class] = places;
    }

    /// Forgets everything.
    pub fn clear(&mut self) {
        for table in 0..TABLES {
            self.drop_chunks(table, 0, CHUNKS);
        }
        self.classes.iter_mut().for_each(Vec::clear);
    }

    /// Whether the current table has the page of an address.
    pub fn has(&self, address: u32, store: bool) -> bool {
        let part = if store { STORE } else { LOAD };
        self.area.read(self.table, part, address as usize >> 12) != 0
    }

    /// What translated code would find in this part of the current table.
    #[cfg(all(test, unix))]
    pub fn entry(&self, address: u32, part: i32) -> u64 {
        let page = address as usize >> 12;
        if part == PHYSICAL {
            self.area.physical(self.table, page).into()
        } else {
            self.area.read(self.table, part, page)
        }
    }

    /// Counts the memory for the page of an address in the current table. To be
    /// called also after translated code has only looked for it in vain: not every
    /// system reads zeros without giving memory.
    pub fn count(&mut self, address: u32) {
        let chunk = (address >> 12) as usize / CHUNK;
        let (word, bit) = (chunk / 64, 1 << (chunk % 64));
        if self.present[self.table][word] & bit != 0 {
            return;
        }
        if self.present_count == MOST_CHUNKS {
            self.give_back();
        }
        self.present[self.table][word] |= bit;
        self.present_count += 1;
    }

    /// Enters the page of an address into the current table.
    pub fn insert(&mut self, address: u32, found: Found) {
        let page = address as usize >> 12;
        let class = page % 64;
        if self.classes[class].len() == MOST_LISTED {
            self.give_back();
        }
        self.count(address);
        let table = self.table;
        self.filled[table][page / CHUNK / 64] |= 1 << (page / CHUNK % 64);
        let parts = [LOAD, STORE, ZERO].map(|part| self.area.read(table, part, page));
        if parts == [0; 3] {
            // `tlbie` does not concern real addresses.
            if table != REAL {
                self.classes[class].push((table * PAGES + page) as u32);
            }
        } else if self.area.physical(table, page) != found.physical {
            // It leads elsewhere now. A guest that forgot `tlbie` does that.
            self.drop_page(table, page);
        }
        self.area.set_physical(table, page, found.physical);
        let part = if found.store { STORE } else { LOAD };
        self.area.write(table, part, page, found.distance);
        if found.store {
            let zero = if found.zeroing { found.distance } else { 0 };
            self.area.write(table, ZERO, page, zero);
        }
    }

    /// Forgets everything and returns the memory to the system.
    fn give_back(&mut self) {
        self.area.renew();
        *self.filled = [[0; CHUNKS / 64]; TABLES];
        *self.present = [[0; CHUNKS / 64]; TABLES];
        self.present_count = 0;
        self.classes.iter_mut().for_each(Vec::clear);
    }
}

/// The memory of all tables. The system provides it, with zeros, when it is first
/// written.
struct Area(NonNull<u8>);

#[cfg(unix)]
const AREA_BYTES: usize = TABLES * TABLE_BYTES;

// SAFETY: the area belongs to this object alone.
unsafe impl Send for Area {}

/// How many bytes of addresses this process may have, and how many that it can
/// write. Usually there is no limit, which is the greatest number.
#[cfg(unix)]
fn limits() -> [libc::rlim_t; 2] {
    [libc::RLIMIT_AS, libc::RLIMIT_DATA].map(|kind| {
        let mut limit = libc::rlimit {
            rlim_cur: libc::RLIM_INFINITY,
            rlim_max: libc::RLIM_INFINITY,
        };
        // SAFETY: only writes to `limit`. If it fails, no limit is known.
        unsafe { libc::getrlimit(kind, &raw mut limit) };
        limit.rlim_cur
    })
}

/// Whether the tables of several processors leave most of the addresses for the
/// rest of the program, which cannot do without them.
#[cfg(unix)]
fn leaves_room(limit: libc::rlim_t) -> bool {
    limit / 8 >= AREA_BYTES as libc::rlim_t
}

impl Area {
    #[cfg(unix)]
    fn new() -> io::Result<Self> {
        if !limits().into_iter().all(leaves_room) {
            return Err(io::ErrorKind::OutOfMemory.into());
        }
        let start = Self::map(std::ptr::null_mut(), AREA_BYTES, 0)?;
        NonNull::new(start.cast())
            .map(Self)
            .ok_or_else(|| io::ErrorKind::OutOfMemory.into())
    }

    /// Reserves the area. Memory only comes to what is written.
    #[cfg(unix)]
    fn map(start: *mut libc::c_void, bytes: usize, flags: i32) -> io::Result<*mut libc::c_void> {
        #[cfg(target_os = "macos")]
        const FLAGS: i32 = libc::MAP_PRIVATE | libc::MAP_ANON;
        #[cfg(not(target_os = "macos"))]
        const FLAGS: i32 = libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_NORESERVE;
        let access = libc::PROT_READ | libc::PROT_WRITE;
        // SAFETY: a new mapping at an address that the system chooses, or, with
        // `MAP_FIXED`, one in the place of an area that only the caller uses
        let start = unsafe { libc::mmap(start, bytes, access, FLAGS | flags, -1, 0) };
        if start == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        // Huge pages would give 2 MB to each chunk, and `MOST_CHUNKS` would be no
        // limit.
        #[cfg(target_os = "linux")]
        // SAFETY: the area that was just mapped
        if unsafe { libc::madvise(start, bytes, libc::MADV_NOHUGEPAGE) } != 0 {
            let error = io::Error::last_os_error();
            // A kernel without huge pages does not know this advice.
            if error.raw_os_error() != Some(libc::EINVAL) {
                // SAFETY: as in `drop`
                unsafe { libc::munmap(start, bytes) };
                return Err(error);
            }
        }
        Ok(start)
    }

    /// Windows counts reserved memory that can be written as if it were used, for
    /// all machines together. So the small tables stay there.
    #[cfg(not(unix))]
    fn new() -> io::Result<Self> {
        Err(io::ErrorKind::Unsupported.into())
    }

    /// Returns all memory to the system. Afterwards, the area contains zeros.
    fn renew(&mut self) {
        // A new mapping in the same place does this on all systems. On macOS,
        // `MADV_DONTNEED` keeps the contents.
        #[cfg(unix)]
        if let Err(error) = Self::map(self.0.as_ptr().cast(), AREA_BYTES, libc::MAP_FIXED) {
            // Nobody knows what is there now, and somebody else may get the
            // addresses. So this is like any other lack of memory.
            eprintln!("cannot renew the tables of the translator: {error}");
            std::process::abort();
        }
    }

    fn at(&self, table: usize, offset: usize) -> *mut u8 {
        assert!(table < TABLES && offset < TABLE_BYTES);
        // SAFETY: inside of the area
        unsafe { self.0.as_ptr().add(table * TABLE_BYTES + offset) }
    }

    fn place(&self, table: usize, part: i32, page: usize) -> *mut u64 {
        assert!(page < PAGES);
        self.at(table, part as usize + 8 * page).cast()
    }

    fn read(&self, table: usize, part: i32, page: usize) -> u64 {
        // SAFETY: `place` returns an aligned address inside. Translated code of
        // the same thread only reads there.
        unsafe { self.place(table, part, page).read() }
    }

    fn write(&mut self, table: usize, part: i32, page: usize, value: u64) {
        // SAFETY: as in `read`
        unsafe { self.place(table, part, page).write(value) }
    }

    fn physical_place(&self, table: usize, page: usize) -> *mut u32 {
        assert!(page < PAGES);
        self.at(table, PHYSICAL as usize + 4 * page).cast()
    }

    fn physical(&self, table: usize, page: usize) -> u32 {
        // SAFETY: as in `read`
        unsafe { self.physical_place(table, page).read() }
    }

    fn set_physical(&mut self, table: usize, page: usize, value: u32) {
        // SAFETY: as in `read`
        unsafe { self.physical_place(table, page).write(value) }
    }

    /// Makes these pages missing.
    fn clear(&mut self, table: usize, pages: Range<usize>) {
        assert!(pages.start < pages.end && pages.end <= PAGES);
        for part in [LOAD, STORE, ZERO] {
            let first = self.place(table, part, pages.start);
            // SAFETY: a part has an entry for each of the pages.
            unsafe { first.write_bytes(0, pages.len()) }
        }
    }
}

impl Drop for Area {
    fn drop(&mut self) {
        // SAFETY: `new` mapped this area, and no code that uses it runs any more.
        #[cfg(unix)]
        unsafe {
            libc::munmap(self.0.as_ptr().cast(), AREA_BYTES)
        };
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    const FOUND: Found = Found {
        distance: 0x1234_5000,
        physical: 0,
        store: false,
        zeroing: true,
    };

    fn user(segments: [u32; 16]) -> Cpu {
        let mut cpu = Cpu::new(0);
        (cpu.msr, cpu.sr) = (msr::DR | msr::PR, segments);
        cpu
    }

    fn choose(whole: &mut Whole, cpu: &Cpu) {
        whole.change_segments();
        whole.choose(cpu);
    }

    /// Bytes of the tables that have memory now
    #[cfg(target_os = "linux")]
    fn memory(whole: &Whole) -> usize {
        // SAFETY: only asks for a number
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
        let mut resident = vec![0; AREA_BYTES / page];
        let start = whole.area.0.as_ptr().cast();
        // SAFETY: the list has a byte for each page of the area.
        let result = unsafe { libc::mincore(start, AREA_BYTES, resident.as_mut_ptr()) };
        assert_eq!(result, 0);
        page * resident.iter().filter(|state| **state & 1 != 0).count()
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn memory_goes_back_to_the_system() {
        const LIMIT: usize = 64 << 20;
        let mut whole = Whole::new().unwrap();
        let mut most = 0;
        for round in 0..3 {
            // The first space comes back in each round.
            for space in 0..3 {
                choose(&mut whole, &user([space; 16]));
                for chunk in 0..CHUNKS as u32 {
                    let store = chunk % 2 == 0;
                    whole.insert(chunk << 21, Found { store, ..FOUND });
                }
                most = most.max(memory(&whole));
            }
            assert!((LIMIT / 2..=LIMIT).contains(&most), "{round}: {most}");
        }
        whole.give_back();
        assert_eq!(memory(&whole), 0);
    }

    #[test]
    fn a_reservation_may_fail() {
        assert!([0, 1 << 32].into_iter().all(|limit| !leaves_room(limit)));
        assert!([1 << 33, libc::RLIM_INFINITY].into_iter().all(leaves_room));
        // More than a process can have
        assert!(Area::map(std::ptr::null_mut(), 1 << 60, 0).is_err());
    }

    /// However many pages of however many spaces a guest uses, the memory for the
    /// tables has a limit, and what was given back is empty.
    #[test]
    fn memory_has_a_limit() {
        let mut whole = Whole::new().unwrap();
        let mut given_back = 0;
        for space in 0..4 {
            choose(&mut whole, &user([space; 16]));
            // One page in each 2 MB, and never the same class twice in a row
            for chunk in 0..CHUNKS as u32 {
                let before = whole.present_count;
                whole.insert(chunk << 21 | (chunk % 64) << 12, FOUND);
                assert!(whole.present_count <= MOST_CHUNKS);
                if whole.present_count < before {
                    given_back += 1;
                }
            }
        }
        assert_eq!(given_back, 1);
        let present = whole.present.iter().flatten().map(|word| word.count_ones());
        assert_eq!(present.sum::<u32>() as usize, whole.present_count);
        // The first space is one of those that were given back.
        choose(&mut whole, &user([0; 16]));
        for chunk in 0..CHUNKS as u32 {
            assert!(!whole.has(chunk << 21 | (chunk % 64) << 12, false));
        }
    }

    /// Whoever changes large blocks again and again pays only once for what was
    /// there. What is beside a smaller block stays, and is not forgotten either.
    #[test]
    fn blocks_leave_nothing_to_do_twice() {
        let mut whole = Whole::new().unwrap();
        let mut cpu = user([0; 16]);
        choose(&mut whole, &cpu);
        for chunk in 0..CHUNKS as u32 / 16 {
            whole.insert(1 << 28 | chunk << 21, FOUND);
        }
        whole.insert(0x2000_0000, FOUND);
        let filled = |whole: &Whole| {
            let words = whole.filled[whole.table].iter();
            words.map(|word| word.count_ones()).sum::<u32>() as usize
        };
        assert_eq!(filled(&whole), CHUNKS / 16 + 1);
        // 256 MB, and 128 KB that has only a part of a chunk
        cpu.dbat[0] = [0x1000_1fff, 0];
        cpu.dbat[1] = [0x2002_0003, 0];
        whole.choose(&cpu);
        assert_eq!(filled(&whole), 1);
        assert!(!whole.has(0x1000_0000, false) && whole.has(0x2000_0000, false));
        cpu.sr[2] = 1;
        choose(&mut whole, &cpu);
        cpu.sr[2] = 0;
        choose(&mut whole, &cpu);
        assert_eq!(whole.spaces[whole.space].segments, cpu.sr);
        assert!(whole.has(0x2000_0000, false));
        cpu.dbat[1] = [0x2000_0003, 0];
        whole.choose(&cpu);
        assert!(!whole.has(0x2000_0000, false));
    }

    /// Looking for pages in vain counts, too.
    #[test]
    fn misses_have_a_limit() {
        let mut whole = Whole::new().unwrap();
        for space in 0..5 {
            choose(&mut whole, &user([space; 16]));
            for chunk in 0..CHUNKS as u32 {
                whole.count(chunk << 21);
                whole.count(chunk << 21 | 0x1000);
                let expected = (space as usize * CHUNKS + chunk as usize) % MOST_CHUNKS + 1;
                assert_eq!(whole.present_count, expected);
            }
        }
    }

    /// A page that comes and goes without `tlbie` does not make the list for its
    /// class grow without end.
    #[test]
    fn lists_have_a_limit() {
        let mut whole = Whole::new().unwrap();
        let mut cpu = user([0; 16]);
        for n in 0..3 * MOST_LISTED {
            cpu.dbat[0] = [(n as u32 % 2) << 28 | 1, 0];
            whole.choose(&cpu);
            whole.insert(0x1000_5000, FOUND);
            assert!(whole.classes[5].len() <= MOST_LISTED);
            assert!(whole.has(0x1000_5000, false));
        }
        whole.drop_class(0x7000_5000);
        assert!(!whole.has(0x1000_5000, false));
    }

    /// The parts of a table do not overlap, not even at both ends.
    #[test]
    fn the_first_and_the_last_page_have_their_own_places() {
        let mut whole = Whole::new().unwrap();
        let mut real = Cpu::new(0);
        real.msr = 0;
        let spaces: Vec<_> = (0..SPACES as u32).map(|n| user([n; 16])).collect();
        let states = || spaces.iter().chain([&real]);
        let pages = [0, 0xffff_f000];
        for (n, cpu) in (1..).zip(states()) {
            choose(&mut whole, cpu);
            for page in pages {
                assert!(!whole.has(page, false) && !whole.has(page, true));
                let found = Found {
                    distance: n << 32 | u64::from(page),
                    physical: n as u32,
                    ..FOUND
                };
                whole.insert(page, found);
                assert!(whole.has(page, false) && !whole.has(page, true));
                assert_eq!(whole.entry(page, ZERO), 0);
                whole.insert(
                    page,
                    Found {
                        distance: found.distance + 1,
                        store: true,
                        ..found
                    },
                );
            }
        }
        for (n, cpu) in (1..).zip(states()) {
            choose(&mut whole, cpu);
            for page in pages {
                let distance = n << 32 | u64::from(page);
                let entries = [LOAD, STORE, ZERO, PHYSICAL].map(|part| whole.entry(page, part));
                assert_eq!(entries, [distance, distance + 1, distance + 1, n]);
            }
        }
    }
}
