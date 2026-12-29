//! How processors and devices save their state and get it back.
//!
//! Every part implements [`State`]. It writes one section with a name and a
//! version, and in it each field with an explicit type:
//!
//! ```
//! use vblub_state::{Reader, State, StateError, Writer};
//!
//! #[derive(Default)]
//! struct Timer {
//!     count: u16,
//!     queue: Vec<u8>,
//!     /// Worked out from `count`
//!     cache: Option<u32>,
//! }
//!
//! impl State for Timer {
//!     fn save(&self, to: &mut Writer) {
//!         // Without `..`, so that a new field cannot be forgotten
//!         let Self { count, queue, cache: _ } = self;
//!         to.section("timer", 1, |to| {
//!             to.u16(*count);
//!             to.bytes(queue);
//!         });
//!     }
//!
//!     fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
//!         from.section("timer", 1, |from, _version| {
//!             *self = Self {
//!                 count: from.u16()?,
//!                 queue: from.bytes(64)?,
//!                 cache: None,
//!             };
//!             Ok(())
//!         })
//!     }
//! }
//!
//! let timer = Timer { count: 7, ..Timer::default() };
//! let saved = vblub_state::save(&timer);
//! let mut other = Timer::default();
//! vblub_state::restore(&mut other, &saved)?;
//! assert_eq!(other.count, 7);
//! # Ok::<(), StateError>(())
//! ```
//!
//! Whoever changes what a section contains raises its version, and `restore`
//! then tells by the version what to expect.
//!
//! The format, with all numbers little-endian: `vBlub\0\0\0`, the version of the
//! format (16 bits), sections, and the CRC-32 of everything before it. A
//! section is the length of its name (8 bits), the name, its version (16 bits),
//! the length of its contents (64 bits) and the contents, which may be
//! sections again.
//!
//! Everything is held in memory at once. That suits devices; the guest's RAM
//! is better stored next to it.

mod crc;
mod error;
mod reader;
pub mod testing;
mod writer;

pub use crc::crc32;
pub use error::{Problem, StateError};
pub use reader::Reader;
pub use writer::Writer;

const MAGIC: [u8; 8] = *b"vBlub\0\0\0";
/// Version of the format itself, not of what the parts write
const FORMAT: u16 = 1;
const CHECKSUM_BYTES: usize = 4;

/// A part of the machine whose state can be saved
pub trait State {
    /// Writes one section.
    fn save(&self, to: &mut Writer);

    /// Reads what `save` wrote, into a part that was set up in the same way:
    /// the same RAM size, the same drives. Afterwards both behave the same.
    ///
    /// Data can be damaged or made up, so this must neither panic nor accept
    /// values that lead to a panic later. After an error, the part may be
    /// restored in part only and must not be used.
    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError>;
}

/// The state of `part` as the contents of a file
pub fn save(part: &(impl State + ?Sized)) -> Vec<u8> {
    let mut writer = Writer::new();
    part.save(&mut writer);
    writer.finish()
}

/// The opposite of [`save`]
pub fn restore(part: &mut (impl State + ?Sized), data: &[u8]) -> Result<(), StateError> {
    let mut reader = Reader::new(data)?;
    part.restore(&mut reader)?;
    reader.finish()
}
