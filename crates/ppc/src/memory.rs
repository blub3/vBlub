//! The processor's view of the system bus, and plain memory behind it.

use crate::reservations::Reservation;
use std::sync::atomic::{
    AtomicU64,
    Ordering::{AcqRel, Acquire, Relaxed, Release},
};

/// Nothing answered at `address`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BusError {
    pub address: u32,
}

/// What processors access by physical address.
///
/// Values are the numbers the guest sees; an implementation that stores bytes
/// keeps them big-endian. Addresses are always aligned to the access size: the
/// processor splits misaligned accesses. Every access is atomic, because
/// processors on several threads share one bus. The guest may rely on their order
/// only where it executes a barrier.
pub trait Bus: Sync {
    fn read_u8(&self, address: u32) -> Result<u8, BusError>;
    fn read_u16(&self, address: u32) -> Result<u16, BusError>;
    fn read_u32(&self, address: u32) -> Result<u32, BusError>;
    fn read_u64(&self, address: u32) -> Result<u64, BusError>;
    fn write_u8(&self, address: u32, value: u8) -> Result<(), BusError>;
    fn write_u16(&self, address: u32, value: u16) -> Result<(), BusError>;
    fn write_u32(&self, address: u32, value: u32) -> Result<(), BusError>;
    fn write_u64(&self, address: u32, value: u64) -> Result<(), BusError>;

    /// Stores `new` if the word still equals `expected`, in one atomic step.
    /// Returns whether it was stored.
    fn compare_exchange_u32(&self, address: u32, expected: u32, new: u32)
    -> Result<bool, BusError>;

    /// What `lwarx` has to remember besides the value, see
    /// [`Counters::version`](crate::Counters::version). It asks before it reads.
    fn reservation_version(&self, _address: u32) -> u64 {
        0
    }

    /// `stwcx.`: stores `new` if the reservation still holds, in one atomic step.
    /// Returns whether it was stored.
    fn store_reserved(&self, held: Reservation, new: u32) -> Result<bool, BusError> {
        self.compare_exchange_u32(held.address, held.value, new)
    }

    /// The 4 KB page around `address`, if it is plain memory that translated
    /// code may read, or also write if `store` is set, without asking the bus.
    /// The bytes are in the order of their addresses.
    fn direct_page(&self, _address: u32, _store: bool) -> Option<&[AtomicU64]> {
        None
    }

    /// Whether `compare_exchange_u32` works in the direct page around `address`
    fn has_reservations(&self, _address: u32) -> bool {
        true
    }

    /// Changes whenever the answers of `direct_page` may have changed.
    fn direct_pages_version(&self) -> u32 {
        0
    }

    /// A processor executed `tlbie` for this effective address. If there are
    /// others, they have to learn it, see [`crate::Notices`].
    fn announce_translation(&self, _address: u32) {}

    /// The same for `icbi`, with the physical address
    fn announce_code(&self, _physical: u32) {}

    /// `tlbsync` or `sync`: waits until all others have learned what this
    /// processor announced, and use nothing older any more.
    fn wait_for_others(&self) {}

    /// Whether another processor waits for this one, so that it should not run
    /// for long before it learns something new
    fn is_called(&self) -> bool {
        false
    }
}

/// Memory from address 0 up.
///
/// Each cell holds eight guest bytes in the order of their addresses.
///
/// Loads acquire and stores release. PowerPC asks for less, but this keeps the
/// compiler from changing the order that `eieio` and `isync` promise, and costs
/// nothing on x86. For a store and a later load, there is `sync`.
pub struct Ram {
    cells: Box<[AtomicU64]>,
}

const PAGE_BYTES: usize = 4096;

/// Position of an access inside its cell, read as a big-endian number.
#[derive(Clone, Copy)]
struct Lane {
    shift: u32,
    mask: u64,
}

impl Lane {
    fn new(address: u32, bytes: u32) -> Self {
        debug_assert!(
            address.is_multiple_of(bytes),
            "misaligned bus access at {address:#x}"
        );
        Self {
            shift: 64 - 8 * (address % 8 + bytes),
            mask: u64::MAX >> (64 - 8 * bytes),
        }
    }

    fn get(self, cell: u64) -> u64 {
        u64::from_be(cell) >> self.shift & self.mask
    }

    fn set(self, cell: u64, value: u64) -> u64 {
        (u64::from_be(cell) & !(self.mask << self.shift) | value << self.shift).to_be()
    }
}

impl Ram {
    /// Zeroed memory of at least `bytes` bytes, rounded up to a multiple of 8.
    pub fn new(bytes: usize) -> Self {
        Self {
            cells: (0..bytes.div_ceil(8)).map(|_| AtomicU64::new(0)).collect(),
        }
    }

    /// Copies `bytes` into memory. If the memory ends before them, everything up
    /// to its end is written.
    ///
    /// Other threads may write to the bytes next to them at the same time.
    pub fn load(&self, mut address: u32, mut bytes: &[u8]) -> Result<(), BusError> {
        while !bytes.is_empty() {
            let cell = self.cell(address)?;
            let place = address as usize % 8;
            let (part, rest) = bytes.split_at(bytes.len().min(8 - place));
            if let Ok(whole) = part.try_into() {
                cell.store(u64::from_ne_bytes(whole), Release);
            } else {
                let mut old = cell.load(Relaxed);
                loop {
                    let mut new = old.to_ne_bytes();
                    new[place..place + part.len()].copy_from_slice(part);
                    let new = u64::from_ne_bytes(new);
                    match cell.compare_exchange_weak(old, new, Release, Relaxed) {
                        Ok(_) => break,
                        Err(now) => old = now,
                    }
                }
            }
            address = address.wrapping_add(part.len() as u32);
            bytes = rest;
        }
        Ok(())
    }

    /// The opposite of [`Ram::load`]. If the memory ends before `bytes` is full,
    /// the rest of it stays as it is.
    pub fn copy_to(&self, mut address: u32, mut bytes: &mut [u8]) -> Result<(), BusError> {
        while !bytes.is_empty() {
            let cell = self.cell(address)?.load(Acquire).to_ne_bytes();
            let place = address as usize % 8;
            let count = bytes.len().min(8 - place);
            let (part, rest) = bytes.split_at_mut(count);
            part.copy_from_slice(&cell[place..place + count]);
            address = address.wrapping_add(count as u32);
            bytes = rest;
        }
        Ok(())
    }

    fn cell(&self, address: u32) -> Result<&AtomicU64, BusError> {
        self.cells
            .get(address as usize / 8)
            .ok_or(BusError { address })
    }

    /// The page around `address`, if all of it exists; see
    /// [`Bus::direct_page`].
    pub fn page(&self, address: u32) -> Option<&[AtomicU64]> {
        const CELLS: usize = PAGE_BYTES / 8;
        let first = address as usize / PAGE_BYTES * CELLS;
        self.cells.get(first..first + CELLS)
    }

    fn read(&self, address: u32, bytes: u32) -> Result<u64, BusError> {
        Ok(Lane::new(address, bytes).get(self.cell(address)?.load(Acquire)))
    }

    fn write(&self, address: u32, bytes: u32, value: u64) -> Result<(), BusError> {
        let lane = Lane::new(address, bytes);
        let cell = self.cell(address)?;
        let mut old = cell.load(Relaxed);
        while let Err(now) = cell.compare_exchange_weak(old, lane.set(old, value), Release, Relaxed)
        {
            old = now;
        }
        Ok(())
    }
}

impl Bus for Ram {
    fn direct_page(&self, address: u32, _store: bool) -> Option<&[AtomicU64]> {
        self.page(address)
    }

    fn read_u8(&self, address: u32) -> Result<u8, BusError> {
        Ok(self.read(address, 1)? as u8)
    }

    fn read_u16(&self, address: u32) -> Result<u16, BusError> {
        Ok(self.read(address, 2)? as u16)
    }

    fn read_u32(&self, address: u32) -> Result<u32, BusError> {
        Ok(self.read(address, 4)? as u32)
    }

    fn read_u64(&self, address: u32) -> Result<u64, BusError> {
        self.read(address, 8)
    }

    fn write_u8(&self, address: u32, value: u8) -> Result<(), BusError> {
        self.write(address, 1, value.into())
    }

    fn write_u16(&self, address: u32, value: u16) -> Result<(), BusError> {
        self.write(address, 2, value.into())
    }

    fn write_u32(&self, address: u32, value: u32) -> Result<(), BusError> {
        self.write(address, 4, value.into())
    }

    fn write_u64(&self, address: u32, value: u64) -> Result<(), BusError> {
        self.write(address, 8, value)
    }

    fn compare_exchange_u32(
        &self,
        address: u32,
        expected: u32,
        new: u32,
    ) -> Result<bool, BusError> {
        let lane = Lane::new(address, 4);
        let cell = self.cell(address)?;
        let mut old = cell.load(Relaxed);
        while lane.get(old) == u64::from(expected) {
            match cell.compare_exchange_weak(old, lane.set(old, new.into()), AcqRel, Relaxed) {
                Ok(_) => return Ok(true),
                // The other half of the cell may have changed: look again.
                Err(now) => old = now,
            }
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_is_big_endian() {
        let ram = Ram::new(16);
        ram.write_u32(4, 0x1122_3344).unwrap();
        assert_eq!(ram.read_u8(4), Ok(0x11));
        assert_eq!(ram.read_u16(6), Ok(0x3344));
        ram.write_u8(5, 0xaa).unwrap();
        ram.write_u16(6, 0xbbcc).unwrap();
        assert_eq!(ram.read_u32(4), Ok(0x11aa_bbcc));
        assert_eq!((ram.read_u32(0), ram.read_u32(8)), (Ok(0), Ok(0)));
    }

    #[test]
    fn pages_hold_bytes_in_order() {
        let ram = Ram::new(2 * PAGE_BYTES + 8);
        ram.write_u32(0x1008, 0x1122_3344).unwrap();
        let page = ram.page(0x1fff).unwrap();
        assert_eq!(page.len(), 512);
        assert_eq!(
            page[1].load(Relaxed).to_ne_bytes()[..4],
            [0x11, 0x22, 0x33, 0x44]
        );
        assert!(ram.page(0x2000).is_none());
    }

    #[test]
    fn compare_exchange_checks_only_its_own_word() {
        let ram = Ram::new(8);
        ram.write_u32(0, 7).unwrap();
        ram.write_u32(4, 9).unwrap();
        assert_eq!(ram.compare_exchange_u32(4, 7, 1), Ok(false));
        assert_eq!(ram.compare_exchange_u32(4, 9, 1), Ok(true));
        assert_eq!((ram.read_u32(0), ram.read_u32(4)), (Ok(7), Ok(1)));
    }

    #[test]
    fn access_past_the_end_is_an_error() {
        let ram = Ram::new(8);
        assert_eq!(ram.read_u32(8), Err(BusError { address: 8 }));
        assert_eq!(ram.write_u8(8, 0), Err(BusError { address: 8 }));
    }

    /// Compares copying with single bytes, for all positions in a cell, around
    /// the end of the memory, and outside of it.
    #[test]
    fn copies_equal_single_bytes() {
        const BYTES: u32 = 48;
        for address in (0..BYTES + 10).chain([u32::MAX - 8, u32::MAX]) {
            for length in 0..34 {
                let data: Vec<u8> = (0..length).map(|n| 0x80 + n).collect();
                let [ram, model] = [(); 2].map(|()| {
                    let ram = Ram::new(BYTES as usize);
                    for address in 0..BYTES {
                        ram.write_u8(address, address as u8 + 1).unwrap();
                    }
                    ram
                });

                let (mut copy, mut expected) = (data.clone(), data.clone());
                let addresses = || (0..length).map(|n| address.wrapping_add(n.into()));
                let result = addresses().zip(&mut expected).try_for_each(|(a, byte)| {
                    *byte = model.read_u8(a)?;
                    Ok(())
                });
                assert_eq!(ram.copy_to(address, &mut copy), result);
                assert_eq!(copy, expected, "from {address:#x}, {length} bytes");

                let result = addresses()
                    .zip(&data)
                    .try_for_each(|(a, byte)| model.write_u8(a, *byte));
                assert_eq!(ram.load(address, &data), result);
                let contents = |ram: &Ram| [0, 8, 16, 24, 32, 40].map(|a| ram.read_u64(a).unwrap());
                let (contents, expected) = (contents(&ram), contents(&model));
                assert_eq!(contents, expected, "to {address:#x}, {length} bytes");
            }
        }
    }

    /// Two threads write to different bytes of the same cells.
    #[test]
    fn copies_keep_what_others_write_next_to_them() {
        let ram = Ram::new(24);
        // The first thread's part ends and begins inside of cells.
        let write_and_check = |address: u32, length: usize| {
            for n in 0..200_000_u32 {
                let data = vec![n as u8; length];
                ram.load(address, &data).unwrap();
                let mut now = vec![0; length];
                ram.copy_to(address, &mut now).unwrap();
                assert_eq!(now, data, "at {address}");
            }
        };
        std::thread::scope(|scope| {
            scope.spawn(|| write_and_check(3, 16));
            scope.spawn(|| write_and_check(0, 3));
            write_and_check(19, 5);
        });
    }
}
