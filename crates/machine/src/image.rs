//! Loading the firmware file.

use crate::board::{Board, ROM_BASE, ROM_BYTES};
use std::{error::Error, fmt};
use vblub_ppc::BusError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageError {
    /// An ELF file, but not for a 32-bit PowerPC, or damaged.
    InvalidElf,
    /// A part of the file belongs where the machine has no memory.
    DoesNotFit { address: u32 },
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::InvalidElf => write!(f, "not a valid ELF file for a 32-bit PowerPC"),
            Self::DoesNotFit { address } => {
                write!(
                    f,
                    "part of the file does not fit into memory at {address:#010x}"
                )
            }
        }
    }
}

impl Error for ImageError {}

impl From<BusError> for ImageError {
    fn from(error: BusError) -> Self {
        Self::DoesNotFit {
            address: error.address,
        }
    }
}

fn field<const N: usize>(file: &[u8], at: usize) -> Result<[u8; N], ImageError> {
    file.get(at..)
        .and_then(|rest| rest.first_chunk())
        .copied()
        .ok_or(ImageError::InvalidElf)
}

fn half(file: &[u8], at: usize) -> Result<usize, ImageError> {
    Ok(u16::from_be_bytes(field(file, at)?).into())
}

fn word(file: &[u8], at: usize) -> Result<u32, ImageError> {
    Ok(u32::from_be_bytes(field(file, at)?))
}

/// Loads an ELF file's segments, or a plain file to the start of the ROM.
pub fn load_firmware(board: &Board, file: &[u8]) -> Result<(), ImageError> {
    if !file.starts_with(b"\x7fELF") {
        if file.len() > ROM_BYTES as usize {
            return Err(ImageError::DoesNotFit { address: ROM_BASE });
        }
        return Ok(board.load(ROM_BASE, file)?);
    }
    const POWERPC: usize = 20;
    // 32 bits, big-endian
    if field(file, 4)? != [1, 2] || half(file, 18)? != POWERPC {
        return Err(ImageError::InvalidElf);
    }
    let table = word(file, 28)? as usize;
    let (size, count) = (half(file, 42)?, half(file, 44)?);
    for n in 0..count {
        let header = table.checked_add(n * size).ok_or(ImageError::InvalidElf)?;
        const LOAD: u32 = 1;
        if word(file, header)? != LOAD {
            continue;
        }
        let offset = word(file, header + 4)? as usize;
        let address = word(file, header + 12)?; // physical
        let bytes = word(file, header + 16)?;
        if address.checked_add(bytes.saturating_sub(1)).is_none() {
            return Err(ImageError::DoesNotFit { address });
        }
        let data = file
            .get(offset..)
            .and_then(|rest| rest.get(..bytes as usize))
            .ok_or(ImageError::InvalidElf)?;
        board.load(address, data)?;
    }
    Ok(())
}
