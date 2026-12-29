//! Processor state.

use crate::{notices::Notices, reservations::Reservation, tlb::Tlb};
use vblub_state::{Reader, State, StateError, Writer};

/// One processor's registers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cpu {
    /// Address of the next instruction, always a multiple of 4.
    pub pc: u32,
    pub gpr: [u32; 32],
    /// Condition register; field `cr0` is in the top four bits.
    pub cr: u32,
    pub xer: Xer,
    pub lr: u32,
    pub ctr: u32,
    /// Floating-point registers, always in double format.
    pub fpr: [u64; 32],
    /// Floating-point status and control; see [`crate::fpscr`] for its bits.
    pub fpscr: u32,
    /// Vector registers; element 0 is the most significant.
    pub vr: [u128; 32],
    /// Vector status and control: NJ (bit 15) and SAT (bit 31).
    pub vscr: u32,
    pub reservation: Reservation,

    // Supervisor state
    /// Machine state register; see [`crate::msr`] for its bits.
    pub msr: u32,
    /// Where and in which state an exception interrupted the program.
    pub srr0: u32,
    pub srr1: u32,
    /// Address and cause of the last data access exception.
    pub dar: u32,
    pub dsisr: u32,
    pub sprg: [u32; 8],
    /// Segment registers
    pub sr: [u32; 16],
    /// Block translations for instructions and data, upper word first.
    pub ibat: [[u32; 2]; 8],
    pub dbat: [[u32; 2]; 8],
    /// Page table address and size
    pub sdr1: u32,
    pub time_base: u64,
    pub decrementer: u32,
    /// The decrementer passed zero and its interrupt was not taken yet.
    pub decrementer_pending: bool,
    /// The interrupt input. The machine holds it for as long as a device asks.
    pub external_interrupt: bool,
    /// Processor version
    pub pvr: u32,
    /// Processor number
    pub pir: u32,
    /// See [`crate::hid0`] for its bits.
    pub hid0: u32,
    /// Registers that only keep their value, in the order of [`OTHER_SPRS`].
    pub other_sprs: [u32; OTHER_SPRS.len()],
    pub tlb: Tlb,
}

/// Numbers of the 7455's registers that software may write and read back but
/// that have no effect here: caches, breakpoints and performance monitoring.
pub const OTHER_SPRS: [u16; 30] = [
    256, // VRSAVE
    282, // EAR
    944, 945, 946, 951, 952, 953, 954, 955, 956, 957, 958, 959, // performance monitor
    980, 981, 982, // TLBMISS, PTEHI, PTELO
    983, 984,  // L3 cache
    1009, // HID1
    1010, 1011, 1012, 1013, // IABR, ICTRL, LDSTDB, DABR
    1014, 1015, 1016, 1017, 1018, 1019, // MSSCR0, MSSSR0, LDSTCR, L2CR, L3CR, ICTC
];

/// Version of the MPC7455, the processor of the last Power Macs that start both
/// Mac OS 9 and Mac OS X. Mac OS 9 does not know the 7447A that came after it,
/// and then has no place to keep the vector registers of its programs.
pub const PVR_7455: u32 = 0x8001_0303;

/// Version of the MPC7400, the first G4, for systems that are older than the
/// 7455: Mac OS 9.1 does not start on that one, and never rests on a 7450.
///
/// Software sees the version, bit 8 of HID0, which means DOZE, that BATs 4-7
/// are never used, and that `mfspr` reads the time base. Everything else is as
/// on the 7455, although a 7400
/// - has no registers for BATs 4-7, SPRG4-7, the L3 cache and searching the
///   page table by software, and has some that are missing here,
/// - starts with VSCR\[NJ\] set,
/// - estimates some results of `vrefp` and `vrsqrtefp` a little differently.
pub const PVR_7400: u32 = 0x000c_0209;

/// The fixed-point exception register, unpacked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Xer {
    /// Summary overflow: stays set until software clears it.
    pub so: bool,
    pub ov: bool,
    pub ca: bool,
    /// Byte count of `lswx` and `stswx`, 0-127.
    pub count: u8,
}

impl Xer {
    pub const SO: u32 = 1 << 31;
    pub const OV: u32 = 1 << 30;
    pub const CA: u32 = 1 << 29;

    pub fn from_bits(bits: u32) -> Self {
        Self {
            so: bits & Self::SO != 0,
            ov: bits & Self::OV != 0,
            ca: bits & Self::CA != 0,
            count: (bits & 0x7f) as u8,
        }
    }

    pub fn bits(self) -> u32 {
        u32::from(self.so) << 31
            | u32::from(self.ov) << 30
            | u32::from(self.ca) << 29
            | u32::from(self.count)
    }
}

impl Cpu {
    /// Forgets all cached translations. Needed after changing the page table,
    /// `ibat`, `dbat`, `sdr1` or `hid0` from outside while the processor is in
    /// use; its own instructions do this themselves.
    pub fn clear_translations(&self) {
        self.tlb.clear();
    }

    /// Forgets the translations that another processor changed. The interpreter
    /// keeps no code.
    pub fn obey(&self, notices: &Notices) {
        for address in notices.translations() {
            self.tlb.drop_class(address);
        }
    }

    /// Processor `number` as it comes out of a hard reset, about to run the
    /// firmware's reset handler.
    pub fn new(number: u32) -> Self {
        Self {
            pc: 0xfff0_0100,
            msr: crate::msr::IP,
            pvr: PVR_7455,
            pir: number,
            decrementer: u32::MAX,
            ..Self::default()
        }
    }

    pub(crate) fn is_7400(&self) -> bool {
        self.pvr >> 16 == PVR_7400 >> 16
    }

    /// Whether BATs 4-7 count, too, if HID0 has this value. The bit for them
    /// is DOZE on a 7400.
    pub fn uses_high_bats(&self, hid0: u32) -> bool {
        !self.is_7400() && hid0 & crate::hid0::HIGH_BAT_EN != 0
    }

    /// Condition register field `field` (0-7) as LT, GT, EQ, SO.
    pub fn cr_field(&self, field: u32) -> u32 {
        self.cr >> (28 - 4 * field) & 0xf
    }

    pub(crate) fn set_cr_field(&mut self, field: u32, value: u32) {
        let shift = 28 - 4 * field;
        self.cr = self.cr & !(0xf << shift) | value << shift;
    }

    /// Condition register bit `bit` (0-31).
    pub(crate) fn cr_bit(&self, bit: u32) -> bool {
        self.cr << bit >> 31 != 0
    }

    pub(crate) fn set_cr_bit(&mut self, bit: u32, value: bool) {
        let shift = 31 - bit;
        self.cr = self.cr & !(1 << shift) | u32::from(value) << shift;
    }

    /// Stores the result of a comparison in a condition register field.
    pub(crate) fn set_ordering(&mut self, field: u32, ordering: std::cmp::Ordering) {
        let bits = match ordering {
            std::cmp::Ordering::Less => 8,
            std::cmp::Ordering::Greater => 4,
            std::cmp::Ordering::Equal => 2,
        };
        self.set_cr_field(field, bits | u32::from(self.xer.so));
    }

    /// Sets `cr0` from a result, as instructions with the record bit do.
    pub(crate) fn record(&mut self, result: u32) {
        self.set_ordering(0, (result as i32).cmp(&0));
    }
}

fn blocks(from: &mut Reader) -> Result<[[u32; 2]; 8], StateError> {
    let mut blocks = [[0; 2]; 8];
    for block in &mut blocks {
        *block = from.u32s()?;
    }
    Ok(blocks)
}

/// Napping needs no field of its own: it follows from `msr` and `hid0`.
impl State for Cpu {
    /// Also empties the TLB. It is not saved, and without it the restored
    /// processor walks the page table again, which can set the referenced bit
    /// of an entry. This way, both processors do that.
    fn save(&self, to: &mut Writer) {
        let Self {
            pc,
            gpr,
            cr,
            xer,
            lr,
            ctr,
            fpr,
            fpscr,
            vr,
            vscr,
            reservation,
            msr,
            srr0,
            srr1,
            dar,
            dsisr,
            sprg,
            sr,
            ibat,
            dbat,
            sdr1,
            time_base,
            decrementer,
            decrementer_pending,
            external_interrupt,
            pvr,
            pir,
            hid0,
            other_sprs,
            tlb,
        } = self;
        tlb.clear();
        to.section("cpu", 1, |to| {
            to.u32(*pc);
            to.u32s(gpr);
            to.u32(*cr);
            to.u32(xer.bits());
            to.u32(*lr);
            to.u32(*ctr);
            to.u64s(fpr);
            to.u32(*fpscr);
            to.u128s(vr);
            to.u32(*vscr);
            let held = Some(*reservation).filter(|held| *held != Reservation::NONE);
            to.option(held, |to, held| {
                // Who runs processors at the same time ends their reservations
                // before saving them, so there is no version.
                debug_assert_eq!(held.version, 0);
                to.u32(held.address);
                to.u32(held.value);
            });
            to.u32(*msr);
            to.u32(*srr0);
            to.u32(*srr1);
            to.u32(*dar);
            to.u32(*dsisr);
            to.u32s(sprg);
            to.u32s(sr);
            ibat.iter().for_each(|block| to.u32s(block));
            dbat.iter().for_each(|block| to.u32s(block));
            to.u32(*sdr1);
            to.u64(*time_base);
            to.u32(*decrementer);
            to.bool(*decrementer_pending);
            to.bool(*external_interrupt);
            to.u32(*pvr);
            to.u32(*pir);
            to.u32(*hid0);
            to.u32s(other_sprs);
        });
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        from.section("cpu", 1, |from, _| {
            let pc = from.u32()?;
            from.check(pc.is_multiple_of(4), "address of the next instruction")?;
            *self = Self {
                pc,
                gpr: from.u32s()?,
                cr: from.u32()?,
                xer: Xer::from_bits(from.u32()?),
                lr: from.u32()?,
                ctr: from.u32()?,
                fpr: from.u64s()?,
                fpscr: from.u32()?,
                vr: from.u128s()?,
                vscr: from.u32()?,
                reservation: from
                    .option(|from| {
                        Ok(Reservation {
                            address: from.u32()?,
                            value: from.u32()?,
                            version: 0,
                        })
                    })?
                    .unwrap_or(Reservation::NONE),
                msr: from.u32()?,
                srr0: from.u32()?,
                srr1: from.u32()?,
                dar: from.u32()?,
                dsisr: from.u32()?,
                sprg: from.u32s()?,
                sr: from.u32s()?,
                ibat: blocks(from)?,
                dbat: blocks(from)?,
                sdr1: from.u32()?,
                time_base: from.u64()?,
                decrementer: from.u32()?,
                decrementer_pending: from.bool()?,
                external_interrupt: from.bool()?,
                pvr: from.u32()?,
                pir: from.u32()?,
                hid0: from.u32()?,
                other_sprs: from.u32s()?,
                tlb: Tlb::default(),
            };
            Ok(())
        })
    }
}
