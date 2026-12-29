//! Disk images: plain files, images that grow and can be linked to another
//! one, and a layer whose changes are thrown away.
//!
//! All of them are used through [`Read`], [`std::io::Write`] and [`Seek`]. A disk has a
//! fixed size: writing past its end writes nothing. `flush` makes sure that
//! everything reached the host's disk.
//!
//! A snapshot of a machine that is off is a new image that is linked to the
//! old one, which must not change from then on:
//!
//! ```
//! use std::io::{Seek, SeekFrom, Write};
//! use vblub_disk::{Access, BaseFormat, BaseName, CLUSTER_BITS, Memory, Qcow2};
//!
//! let (disk, snapshot) = (Memory::default(), Memory::default());
//! Qcow2::create(disk.clone(), 1 << 30, CLUSTER_BITS)?.write_all(b"old")?;
//!
//! let base = Qcow2::open(disk.clone(), Access::Read)?.without_base()?;
//! let name = BaseName::new("disk.qcow2", BaseFormat::Qcow2);
//! let mut newer = Qcow2::create_linked(snapshot, &name, Box::new(base), CLUSTER_BITS)?;
//! newer.seek(SeekFrom::Start(1))?;
//! newer.write_all(b"new")?;
//! # Ok::<(), vblub_disk::Error>(())
//! ```
//!
//! To get rid of a layer, [`Opened::merge_into`] writes it into its base. If
//! other images need that, [`Qcow2::detach`] copies the base into the layer
//! instead.
//!
//! Images in Apple's format are only read: see [`Dmg::convert`]. So are real disks
//! of this computer: see [`Device`].
//!
//! [`Opened::look`] checks the file of an image, and [`look()`] what is on a disk.
//! [`Qcow2::give_back`] makes a file smaller by what the guest does not use.

mod copy;
mod device;
mod discard;
mod dmg;
mod error;
mod look;
mod position;
mod qcow2;
mod raw;
mod sample;
mod storage;

pub use copy::{Copied, CopyNext, CopyProgress};
pub use device::{DEVICE_CLUSTER_BITS, Device, Sectors, is_gone};
pub use discard::Discard;
pub use dmg::Dmg;
pub use error::Error;
pub use look::{
    Contents, Finding, FindingKind, Report, Tree, Volume, VolumeKind, VolumeState, Weight, look,
};
pub use qcow2::{
    BaseFormat, BaseName, CLUSTER_BITS, Findings, GiveBack, Layer, Opened, Qcow2, Target,
};
pub use raw::Raw;
pub use storage::{Memory, Storage};

use std::io::{Read, Seek, SeekFrom};

type Result<T, E = Error> = std::result::Result<T, E>;

/// What an image is linked to. It is only read.
pub trait Base: Read + Seek + Send {}

impl<T: Read + Seek + Send> Base for T {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
}

fn size_of_base(base: &mut dyn Base) -> std::io::Result<u64> {
    base.seek(SeekFrom::End(0))
}
