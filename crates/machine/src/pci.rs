//! PCI configuration space, as UniNorth gives access to it.
//!
//! The guest writes the register's address to one place and transfers the data
//! at another, both little-endian. Darwin's AppleMacRiscPCI driver shows the
//! layout.

use crate::{board::Access, display, gmac, graphics::AgpTable, usb};
use std::collections::BTreeMap;
use vblub_radeon::device;
use vblub_state::{Reader, State, StateError, Writer};

const APPLE: u16 = 0x106b;
/// The maker's number in QEMU's documentation of its graphics card
const QEMU: u16 = 0x1234;
/// Slot in which each bridge shows its own registers.
const BRIDGE_SLOT: u32 = 11;
const COMMAND: usize = 4;
const PORTS_ENABLED: u8 = 1;
const MEMORY_ENABLED: u8 = 2;
const BASE_ADDRESS: usize = 0x10;
const INTERRUPT_PIN: usize = 0x3d;
/// Bit 0 of a base address: the area consists of I/O ports.
const IS_PORTS: u32 = 1;
const PREFETCHABLE: u32 = 8;
const ROM_ADDRESS: usize = 0x30;
const ROM_ENABLED: u32 = 1;
const CAPABILITIES: usize = 0x34;
/// Bit 4 of the status: there is a list of capabilities.
const HAS_CAPABILITIES: u8 = 0x10;
const POWER_MANAGEMENT: u8 = 1;
const AGP: u8 = 2;
/// Where the Radeon has its AGP capability
const CARD_AGP: usize = 0x58;

// Registers of UniNorth's AGP bridge (Darwin's AppleMacRiscAGP driver)
/// Address of the table, and its size in pages
const AGP_TABLE: usize = 0x8c;
/// The highest four bits are those of the AGP space.
const AGP_START: usize = 0x90;
const AGP_CONTROL: usize = 0x94;
const AGP_TABLE_ENABLED: u32 = 0x100;
/// UniNorth's internal status, which cannot be written
const AGP_BRIDGE_STATUS: usize = 0x98;
const AGP_IDLE: u8 = 1;

/// The configuration registers of one device.
pub struct PciFunction {
    registers: [u8; 256],
    /// Bits the guest can change
    writable: [u8; 256],
    /// Sizes of the areas in PCI memory, one for each base address register
    areas: [u32; 6],
    /// Size of the expansion ROM, 0 if there is none
    rom: u32,
}

impl PciFunction {
    /// `class` holds class, subclass and programming interface.
    fn new(maker: u16, device: u16, class: u32, revision: u8) -> Self {
        let mut function = Self {
            registers: [0; 256],
            writable: [0; 256],
            areas: [0; 6],
            rom: 0,
        };
        function.registers[0..2].copy_from_slice(&maker.to_le_bytes());
        function.registers[2..4].copy_from_slice(&device.to_le_bytes());
        let class = class << 8 | u32::from(revision);
        function.registers[8..12].copy_from_slice(&class.to_le_bytes());
        function.writable[COMMAND..COMMAND + 2].copy_from_slice(&0x0157u16.to_le_bytes());
        function.writable[0x0c] = 0xff; // cache line size
        function.writable[0x0d] = 0xff; // latency timer
        function.writable[0x3c] = 0xff; // interrupt line
        function
    }

    /// KeyLargo's collection of devices, 512 KB of registers.
    pub fn mac_io() -> Self {
        let mut function = Self::new(APPLE, 0x0022, 0xff_0000, 3);
        function.add_area(0, 0x8_0000);
        function
    }

    /// The simple graphics card: picture memory in area 0, registers in 2.
    pub fn display() -> Self {
        let mut function = Self::new(QEMU, 0x1111, 0x03_0000, 2);
        function.add_area(0, display::MEMORY_BYTES);
        function.add_area(2, display::REGISTER_BYTES);
        function
    }

    /// One of KeyLargo's USB controllers
    pub fn usb() -> Self {
        let mut function = Self::new(APPLE, 0x003f, 0x0c_0310, 0);
        function.add_area(0, usb::REGISTER_BYTES);
        function.registers[INTERRUPT_PIN] = 1;
        function
    }

    /// UniNorth's network card
    pub fn gmac() -> Self {
        let mut function = Self::new(APPLE, 0x0021, 0x02_0000, 1);
        function.add_area(0, gmac::REGISTER_BYTES);
        function.registers[INTERRUPT_PIN] = 1;
        function
    }

    /// A Radeon: its memory in area 0, I/O ports in 1, registers in 2
    pub fn radeon(chip: device::Chip, rom_bytes: u32) -> Self {
        let mut function = Self::new(device::VENDOR, chip.device(), device::CLASS, 0);
        function.add_area(0, device::MEMORY_AREA_BYTES);
        function.registers[BASE_ADDRESS] |= PREFETCHABLE as u8;
        function.add_area(1, device::PORT_AREA_BYTES);
        function.registers[BASE_ADDRESS + 4] |= IS_PORTS as u8;
        function.add_area(2, device::REGISTER_AREA_BYTES);
        function.rom = rom_bytes;
        let rom_bits = !(rom_bytes - 1) | ROM_ENABLED;
        function.writable[ROM_ADDRESS..][..4].copy_from_slice(&rom_bits.to_le_bytes());
        // The maker of the card is that of the chip, as on a real Power Mac G4 with a
        // Radeon 9000. Guess: the device number is, too.
        function.registers.copy_within(0..4, 0x2c);
        function.registers[INTERRUPT_PIN] = 1;
        // Version 2, without interrupts; the lowest bits select the state.
        function.add_capability(0x50, POWER_MANAGEMENT, &[0x02, 0x06]);
        function.writable[0x50 + 4] = 3;
        // Where public listings of such cards show them; version 2
        function.add_capability(CARD_AGP, AGP, &[0x20, 0]);
        function.registers[CARD_AGP + 4..][..4].copy_from_slice(&device::AGP_STATUS.to_le_bytes());
        function.writable[CARD_AGP + 8..][..4].fill(0xff);
        function
    }

    /// Adds what the AGP bus needs to its bridge. The simple graphics card is
    /// not there, and saved machines with it have a bridge without this.
    fn use_agp(&mut self) {
        // AGP 1.0 with rates 1 and 2, as public listings show for UniNorth
        self.add_capability(0x80, AGP, &[0x10, 0, 0x03, 0x02, 0, 0x07]);
        self.writable[0x88..AGP_BRIDGE_STATUS].fill(0xff);
        // Transfers take no time here. Darwin's AppleMacRiscAGP waits for this
        // without an end before it changes something.
        self.registers[AGP_BRIDGE_STATUS] = AGP_IDLE;
    }

    /// Puts a capability at the start of the list.
    fn add_capability(&mut self, at: usize, kind: u8, contents: &[u8]) {
        self.registers[COMMAND + 2] |= HAS_CAPABILITIES;
        let next = self.registers[CAPABILITIES];
        self.registers[at..at + 2].copy_from_slice(&[kind, next]);
        self.registers[at + 2..][..contents.len()].copy_from_slice(contents);
        self.registers[CAPABILITIES] = at as u8;
    }

    fn register(&self, at: usize) -> u32 {
        let bytes = &self.registers[at..at + 4];
        u32::from_le_bytes(bytes.try_into().expect("four bytes"))
    }

    fn add_area(&mut self, area: usize, bytes: u32) {
        self.areas[area] = bytes;
        // The bits below the size read as zero, which tells the size.
        let address_bits = !(bytes - 1);
        self.writable[BASE_ADDRESS + 4 * area..][..4].copy_from_slice(&address_bits.to_le_bytes());
    }

    fn write(&mut self, register: usize, value: u8) {
        let writable = self.writable[register];
        let old = self.registers[register];
        self.registers[register] = old & !writable | value & writable;
    }

    /// Address of an area, whether or not the device is on
    fn base(&self, area: usize) -> u32 {
        self.register(BASE_ADDRESS + 4 * area) & !(self.areas[area].saturating_sub(1))
    }

    fn is_on(&self, bit: u8) -> bool {
        self.registers[COMMAND] & bit != 0
    }

    /// Where an area starts, if the guest switched the device on
    fn area_start(&self, area: usize) -> Option<u32> {
        self.is_on(MEMORY_ENABLED).then(|| self.base(area))
    }

    /// Offset of a port in an area with ports
    fn port_offset(&self, area: usize, port: u32) -> Option<u32> {
        let offset = port.checked_sub(self.base(area))?;
        (self.is_on(PORTS_ENABLED) && offset < self.areas[area]).then_some(offset)
    }

    /// Offset of `address` in the expansion ROM, if it is on and there
    fn rom_offset(&self, address: u32) -> Option<u32> {
        let base = self.register(ROM_ADDRESS);
        let on = base & ROM_ENABLED != 0 && self.is_on(MEMORY_ENABLED);
        let offset = address.checked_sub(base & !ROM_ENABLED)?;
        (on && offset < self.rom).then_some(offset)
    }

    /// Offset of `address` in an area of the device's memory, if it is there.
    fn memory_offset(&self, area: usize, address: u32) -> Option<u32> {
        let offset = address.checked_sub(self.area_start(area)?)?;
        (offset < self.areas[area]).then_some(offset)
    }
}

/// One of UniNorth's three buses.
pub struct HostBridge {
    address: u32,
    /// By slot
    functions: BTreeMap<u32, PciFunction>,
}

impl HostBridge {
    pub fn new(device: u16) -> Self {
        let mut bridge = PciFunction::new(APPLE, device, 0x06_0000, 0);
        // Address and mode selection: kept for the guest, without effect
        bridge.writable[0x48..0x54].fill(0xff);
        Self {
            address: 0,
            functions: BTreeMap::from([(BRIDGE_SLOT, bridge)]),
        }
    }

    pub fn insert(&mut self, slot: u32, function: PciFunction) {
        self.functions.insert(slot, function);
    }

    /// Makes this the bridge of a bus with an AGP slot.
    pub fn use_agp(&mut self) {
        if let Some(bridge) = self.functions.get_mut(&BRIDGE_SLOT) {
            bridge.use_agp();
        }
    }

    /// The table for the AGP space, if the guest switched it on
    pub fn agp_table(&self) -> Option<AgpTable> {
        let bridge = self.functions.get(&BRIDGE_SLOT)?;
        let table = bridge.register(AGP_TABLE);
        // A page of the table has 1024 entries.
        (bridge.register(AGP_CONTROL) & AGP_TABLE_ENABLED != 0).then(|| AgpTable {
            start: bridge.register(AGP_START) & 0xf000_0000,
            entries: table & !0xfff,
            pages: (table & 0xfff) * 1024,
        })
    }

    /// What the guest wrote as the command of the card's AGP capability
    pub fn card_agp_command(&self, slot: u32) -> Option<u32> {
        Some(self.functions.get(&slot)?.register(CARD_AGP + 8))
    }

    pub fn base(&self, slot: u32, area: usize) -> Option<u32> {
        Some(self.functions.get(&slot)?.base(area))
    }

    pub fn port_offset(&self, slot: u32, area: usize, port: u32) -> Option<u32> {
        self.functions.get(&slot)?.port_offset(area, port)
    }

    pub fn rom_offset(&self, slot: u32, address: u32) -> Option<u32> {
        self.functions.get(&slot)?.rom_offset(address)
    }

    pub fn area_start(&self, slot: u32, area: usize) -> Option<u32> {
        self.functions.get(&slot)?.area_start(area)
    }

    pub fn memory_offset(&self, slot: u32, area: usize, address: u32) -> Option<u32> {
        self.functions.get(&slot)?.memory_offset(area, address)
    }

    /// The register that selects what `access_data` transfers. Drivers read it
    /// back to be sure that it arrived.
    pub fn access_address(&mut self, offset: u32, access: Access) {
        let mut bytes = self.address.to_le_bytes();
        for (n, byte) in (offset as usize..4).zip(ByteAccess::split(access)) {
            byte.apply(&mut bytes[n]);
        }
        self.address = u32::from_le_bytes(bytes);
    }

    /// The slot on this bus that the address means. There are two formats.
    fn selected_slot(&self) -> Option<u32> {
        const FUNCTION: u32 = 0x700;
        // OpenBIOS uses that of PCs: bit 31, bus, slot, function. This hides
        // slot 31 from the other format, so nothing may be there.
        if self.address >> 31 != 0 {
            let bus = self.address >> 16 & 0x7fff;
            return (bus == 0 && self.address & FUNCTION == 0).then_some(self.address >> 11 & 31);
        }
        // Mac OS uses Apple's: one bit for each slot from 11 up. With bit 0
        // set the cycle is for a bus behind a bridge.
        let slot = self.address & 0xffff_f800;
        (self.address & (FUNCTION | 1) == 0 && slot.is_power_of_two())
            .then(|| slot.trailing_zeros())
    }

    pub fn access_data(&mut self, offset: u32, access: Access) {
        let slot = self.selected_slot();
        let mut function = slot.and_then(|slot| self.functions.get_mut(&slot));
        let first = (self.address & 0xfc | offset & 3) as usize;
        for (register, byte) in (first..).zip(ByteAccess::split(access)) {
            match (byte, &mut function) {
                (ByteAccess::Read(data), Some(function)) => {
                    *data = function.registers.get(register).copied().unwrap_or(0xff);
                }
                // Nobody answers.
                (ByteAccess::Read(data), None) => *data = 0xff,
                (ByteAccess::Write(value), Some(function)) if register < 256 => {
                    function.write(register, value);
                }
                (ByteAccess::Write(_), _) => {}
            }
        }
    }
}

/// One byte of an access
enum ByteAccess<'a> {
    Read(&'a mut u8),
    Write(u8),
}

impl<'a> ByteAccess<'a> {
    fn split(access: Access<'a>) -> Box<dyn Iterator<Item = Self> + 'a> {
        match access {
            Access::Read(data) => Box::new(data.iter_mut().map(Self::Read)),
            Access::Write(data) => Box::new(data.iter().copied().map(Self::Write)),
        }
    }

    fn apply(self, stored: &mut u8) {
        match self {
            Self::Read(data) => *data = *stored,
            Self::Write(value) => *stored = value,
        }
    }
}

impl State for PciFunction {
    fn save(&self, to: &mut Writer) {
        // What the guest can write is fixed for each kind of device.
        let Self {
            registers,
            writable: _,
            areas,
            // The base address shows it.
            rom: _,
        } = self;
        to.section("pci-function", 1, |to| {
            to.u8s(registers);
            to.u32s(areas);
        });
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        from.section("pci-function", 1, |from, _| {
            let registers: [u8; 256] = from.u8s()?;
            let mut all = registers.iter().zip(&self.registers).zip(&self.writable);
            let same = all.all(|((new, old), writable)| (new ^ old) & !writable == 0);
            from.check_same(same, "kind of a PCI device")?;
            let areas = from.u32s()?;
            from.check_same(areas == self.areas, "size of a PCI device")?;
            self.registers = registers;
            Ok(())
        })
    }
}

impl State for HostBridge {
    fn save(&self, to: &mut Writer) {
        let Self { address, functions } = self;
        to.section("pci-bus", 1, |to| {
            to.u32(*address);
            to.count(functions.len());
            for (slot, function) in functions {
                to.u32(*slot);
                function.save(to);
            }
        });
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        from.section("pci-bus", 1, |from, _| {
            self.address = from.u32()?;
            let count = from.count(usize::MAX)?;
            from.check_same(count == self.functions.len(), "number of PCI devices")?;
            for (slot, function) in &mut self.functions {
                let saved = from.u32()?;
                from.check_same(saved == *slot, "slot of a PCI device")?;
                function.restore(from)?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vblub_state::{Problem, testing};

    fn read<const N: usize>(bridge: &mut HostBridge, address: u32, offset: u32) -> [u8; N] {
        bridge.access_address(0, Access::Write(&address.to_le_bytes()));
        let mut data = [0; N];
        bridge.access_data(offset, Access::Read(&mut data));
        data
    }

    fn write(bridge: &mut HostBridge, address: u32, value: u32) {
        bridge.access_address(0, Access::Write(&address.to_le_bytes()));
        bridge.access_data(address & 4, Access::Write(&value.to_le_bytes()));
    }

    fn slots() -> HostBridge {
        let mut bridge = HostBridge::new(0x1f);
        bridge.insert(23, PciFunction::mac_io());
        bridge
    }

    #[test]
    fn devices_are_found_by_slot() {
        let mut bridge = slots();
        assert_eq!(read(&mut bridge, 1 << 11, 0), [0x6b, 0x10, 0x1f, 0]);
        assert_eq!(read(&mut bridge, 1 << 23, 0), [0x6b, 0x10, 0x22, 0]);
        // A single byte, and the upper half of the data port
        assert_eq!(read(&mut bridge, 1 << 23, 2), [0x22]);
        assert_eq!(read(&mut bridge, 1 << 23 | 8, 3), [0xff]);
        assert_eq!(read(&mut bridge, 1 << 23 | 0xc, 4), [0; 4]);
        // The same in the format of PCs
        let pc = 1 << 31 | 23 << 11;
        assert_eq!(read(&mut bridge, pc, 0), [0x6b, 0x10, 0x22, 0]);
        for address in [1 << 31, pc | 0x100, pc | 1 << 16, pc - (1 << 11)] {
            assert_eq!(read(&mut bridge, address, 0), [0xff; 4], "{address:#x}");
        }
        // Empty slot, other function, other bus, no or several slots
        for address in [1 << 12, 1 << 23 | 0x100, 1 << 23 | 1, 0, 3 << 23] {
            assert_eq!(read(&mut bridge, address, 0), [0xff; 4], "{address:#x}");
        }
        let mut address = [0; 4];
        bridge.access_address(0, Access::Read(&mut address));
        assert_eq!(u32::from_le_bytes(address), 3 << 23);
    }

    #[test]
    fn base_address_tells_its_size_and_moves_the_device() {
        let mut bridge = slots();
        let base = 1 << 23 | 0x10;
        write(&mut bridge, base, u32::MAX);
        assert_eq!(read(&mut bridge, base, 0), 0xfff8_0000u32.to_le_bytes());
        write(&mut bridge, base, 0x8010_0000);
        assert_eq!(bridge.memory_offset(23, 0, 0x8010_0004), None);
        write(&mut bridge, 1 << 23 | 4, 2);
        assert_eq!(bridge.memory_offset(23, 0, 0x8010_0004), Some(4));
        assert_eq!(bridge.memory_offset(23, 0, 0x8017_ffff), Some(0x7_ffff));
        assert_eq!(bridge.memory_offset(23, 0, 0x8018_0000), None);
        assert_eq!(bridge.memory_offset(23, 0, 0x800f_ffff), None);
        // The identification cannot be changed.
        write(&mut bridge, 1 << 23, 0);
        assert_eq!(read(&mut bridge, 1 << 23, 0), [0x6b, 0x10, 0x22, 0]);
    }

    /// KeyLargo has a place, and its address is selected.
    fn example() -> HostBridge {
        let mut bridge = slots();
        write(&mut bridge, 1 << 23 | 4, 2);
        write(&mut bridge, 1 << 23 | 0x10, 0x8010_0000);
        bridge
    }

    #[test]
    fn restored_devices_are_where_they_were() {
        let mut copy = slots();
        testing::transfer(&example(), &mut copy);
        assert_eq!(copy.memory_offset(23, 0, 0x8010_0004), Some(4));
        // The access to the data goes on where the original stopped.
        let mut data = [0; 4];
        copy.access_data(0, Access::Read(&mut data));
        assert_eq!(data, 0x8010_0000u32.to_le_bytes());
        // It still knows which bits can change.
        write(&mut copy, 1 << 23 | 0x10, u32::MAX);
        assert_eq!(copy.area_start(23, 0), Some(0xfff8_0000));
    }

    #[test]
    fn other_devices_are_refused() {
        let saved = vblub_state::save(&example());
        let with = |slot, function| {
            let mut bridge = HostBridge::new(0x1f);
            bridge.insert(slot, function);
            bridge
        };
        for mut other in [
            HostBridge::new(0x1f),
            with(22, PciFunction::mac_io()),
            with(23, PciFunction::usb()),
        ] {
            let error = vblub_state::restore(&mut other, &saved).unwrap_err();
            assert!(matches!(error.problem, Problem::Mismatch(_)), "{error}");
        }
    }

    #[test]
    fn damaged_state_is_harmless() {
        testing::damage(&example(), slots, |bridge| {
            bridge.memory_offset(23, 0, 0x8010_0004);
            bridge.access_data(3, Access::Read(&mut [0; 4]));
        });
    }
}
