// Shared by guest/kernel.rs and the host test.

pub const WRITTEN_PAGES: u32 = 20;
pub const READ_PAGES: u32 = 5;
/// Value of `Report::status` when the program ended as planned.
pub const FINISHED: u32 = 0x600d;

/// What the kernel counted. Only 32-bit fields, so that the host can read it
/// word by word.
#[repr(C)]
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub status: u32,
    pub result: u32,
    pub data_faults: u32,
    pub fetch_faults: u32,
    pub pages: u32,
    pub mapped: u32,
    pub upgrades: u32,
    pub privileged: u32,
    pub traps: u32,
    pub float_unavailable: u32,
    pub ticks: u32,
}
