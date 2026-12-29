//! The first cluster of an image.

use crate::{Access, Error, Result, Storage};
use std::ops::RangeInclusive;

const MAGIC: [u8; 4] = *b"QFI\xfb";
const HEADER_2: usize = 72;
const HEADER_3: usize = 104;

/// Larger clusters are allowed, but other programs cannot use them either.
pub const CLUSTER_BITS_RANGE: RangeInclusive<u32> = 9..=21;
/// The limits that QEMU documents. They keep damaged headers from using up all
/// memory.
pub const MAX_L1_BYTES: u64 = 32 << 20;
pub const MAX_REFCOUNT_TABLE_BYTES: u64 = 8 << 20;
const MAX_NAME: usize = 1023;

// Incompatible features
const DIRTY: u64 = 1 << 0;
const CORRUPT: u64 = 1 << 1;
const EXTERNAL_DATA: u64 = 1 << 2;
const COMPRESSION_TYPE: u64 = 1 << 3;
const EXTENDED_L2: u64 = 1 << 4;

// Header extensions
const END: u32 = 0;
const BASE_FORMAT: u32 = 0xe279_2aca;
const BITMAPS: u32 = 0x2385_2875;

// Places of the fields that change
/// Place of the base's name, then its length (32 bits)
pub const BASE_AT: u64 = 8;
pub const SIZE_AT: u64 = 24;
/// Number of entries, then the place of the table
pub const L1_AT: u64 = 36;
/// Place of the table, then its number of clusters
pub const REFCOUNT_TABLE_AT: u64 = 48;
pub const AUTOCLEAR_AT: u64 = 88;

/// The format of a base image as the image linked to it names it
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BaseFormat {
    Raw,
    Qcow2,
    Other(String),
    /// Guessing it would be a risk: a guest can write a QCOW2 header into its
    /// raw disk.
    Missing,
}

/// Which image this one is linked to
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BaseName {
    /// Usually a path, seen from the folder of the image. Whoever made the
    /// image chose it, so it may lead anywhere.
    pub name: String,
    pub format: BaseFormat,
}

impl BaseName {
    pub fn new(name: impl Into<String>, format: BaseFormat) -> Self {
        Self {
            name: name.into(),
            format,
        }
    }
}

pub struct Header {
    pub version: u32,
    pub cluster_bits: u32,
    pub size: u64,
    pub l1_entries: u32,
    pub l1_offset: u64,
    pub refcount_table_offset: u64,
    pub refcount_table_clusters: u32,
    pub snapshots: u32,
    pub autoclear: u64,
    /// The size of a reference count is 2 to the power of this, in bits.
    pub refcount_order: u32,
    pub base: Option<BaseName>,
    pub has_bitmaps: bool,
}

fn word(bytes: &[u8], at: usize) -> u32 {
    bytes[at..]
        .first_chunk()
        .map_or(0, |b| u32::from_be_bytes(*b))
}

fn long(bytes: &[u8], at: usize) -> u64 {
    bytes[at..]
        .first_chunk()
        .map_or(0, |b| u64::from_be_bytes(*b))
}

impl Header {
    pub fn read(storage: &dyn Storage, access: Access) -> Result<Self> {
        let mut start = [0; HEADER_3];
        storage.read_at(0, &mut start)?;
        if !start.starts_with(&MAGIC) {
            return Err(Error::NotQcow2);
        }
        let version = word(&start, 4);
        if !matches!(version, 2 | 3) {
            return Err(Error::UnknownVersion(version));
        }
        let extended = version == 3;
        if word(&start, 32) != 0 {
            return Err(Error::Unsupported("encryption"));
        }
        let mut header = Self {
            version,
            cluster_bits: word(&start, 20),
            size: long(&start, 24),
            l1_entries: word(&start, 36),
            l1_offset: long(&start, 40),
            refcount_table_offset: long(&start, 48),
            refcount_table_clusters: word(&start, 56),
            snapshots: word(&start, 60),
            autoclear: if extended { long(&start, 88) } else { 0 },
            refcount_order: if extended { word(&start, 96) } else { 4 },
            base: None,
            has_bitmaps: false,
        };
        if extended {
            check_features(long(&start, 72), access)?;
        }
        if !CLUSTER_BITS_RANGE.contains(&header.cluster_bits) {
            return Err(Error::Damaged("size of the clusters"));
        }
        if header.refcount_order > 6 {
            return Err(Error::Damaged("size of the reference counts"));
        }
        // The rest is in the first cluster too, or is not there.
        let length = if extended {
            word(&start, 100) as usize
        } else {
            HEADER_2
        };
        let mut cluster = vec![0; 1 << header.cluster_bits];
        storage.read_at(0, &mut cluster)?;
        let known = if extended { HEADER_3 } else { HEADER_2 };
        if length < known || length > cluster.len() || !length.is_multiple_of(8) {
            return Err(Error::Damaged("length of the header"));
        }
        let name_at = long(&start, 8);
        let name_bytes = word(&start, 16) as usize;
        header.read_extensions(&cluster, length, name_at, name_bytes)?;
        Ok(header)
    }

    fn read_extensions(
        &mut self,
        cluster: &[u8],
        start: usize,
        name_at: u64,
        name_bytes: usize,
    ) -> Result<()> {
        let mut end = cluster.len();
        let mut name = None;
        if name_at != 0 {
            let at = usize::try_from(name_at).unwrap_or(usize::MAX);
            let found = cluster.get(at..).and_then(|rest| rest.get(..name_bytes));
            let found = found.filter(|name| (1..=MAX_NAME).contains(&name.len()));
            let found = found.and_then(|name| std::str::from_utf8(name).ok());
            name = Some(found.ok_or(Error::Damaged("name of the linked image"))?);
            end = at;
        }
        let mut format = BaseFormat::Missing;
        let mut at = start;
        // Images without extensions may lack the mark for their end.
        while at + 8 <= end {
            let (kind, length) = (word(cluster, at), word(cluster, at + 4) as usize);
            if kind == END {
                break;
            }
            let data = cluster[..end]
                .get(at + 8..)
                .and_then(|rest| rest.get(..length));
            let data = data.ok_or(Error::Damaged("header extension"))?;
            match kind {
                BASE_FORMAT => {
                    format = match data {
                        b"raw" => BaseFormat::Raw,
                        b"qcow2" => BaseFormat::Qcow2,
                        other => BaseFormat::Other(String::from_utf8_lossy(other).into()),
                    }
                }
                BITMAPS => self.has_bitmaps = true,
                _ => {}
            }
            at += 8 + length.next_multiple_of(8);
        }
        self.base = name.map(|name| BaseName::new(name, format));
        Ok(())
    }

    /// The first cluster of a new image, version 3
    pub fn write(&self) -> Result<Vec<u8>> {
        let mut bytes = MAGIC.to_vec();
        bytes.extend(self.version.to_be_bytes());
        bytes.extend([0; 12]); // Place and length of the base's name
        bytes.extend(self.cluster_bits.to_be_bytes());
        bytes.extend(self.size.to_be_bytes());
        bytes.extend(0u32.to_be_bytes()); // No encryption
        bytes.extend(self.l1_entries.to_be_bytes());
        bytes.extend(self.l1_offset.to_be_bytes());
        bytes.extend(self.refcount_table_offset.to_be_bytes());
        bytes.extend(self.refcount_table_clusters.to_be_bytes());
        bytes.extend([0; 12]); // Snapshots
        bytes.extend([0; 24]); // Features
        bytes.extend(self.refcount_order.to_be_bytes());
        bytes.extend((HEADER_3 as u32).to_be_bytes());
        debug_assert_eq!(bytes.len(), HEADER_3);
        if let Some(BaseName { name, format }) = &self.base {
            let format = match format {
                BaseFormat::Raw => "raw",
                BaseFormat::Qcow2 => "qcow2",
                BaseFormat::Other(_) | BaseFormat::Missing => {
                    return Err(Error::Unsupported("a base image of another format"));
                }
            };
            bytes.extend(BASE_FORMAT.to_be_bytes());
            bytes.extend((format.len() as u32).to_be_bytes());
            bytes.extend(format.bytes());
            bytes.resize(bytes.len().next_multiple_of(8), 0);
            bytes.extend([0; 8]); // The end of the extensions
            let at = bytes.len() as u64;
            bytes[8..16].copy_from_slice(&at.to_be_bytes());
            bytes[16..20].copy_from_slice(&(name.len() as u32).to_be_bytes());
            bytes.extend(name.bytes());
            let fits = bytes.len() <= 1 << self.cluster_bits;
            if !(1..=MAX_NAME).contains(&name.len()) || !fits {
                return Err(Error::BadBaseName);
            }
        }
        bytes.resize(1 << self.cluster_bits, 0);
        Ok(bytes)
    }
}

fn check_features(bits: u64, access: Access) -> Result<()> {
    if bits & EXTERNAL_DATA != 0 {
        return Err(Error::Unsupported("an external data file"));
    }
    if bits & COMPRESSION_TYPE != 0 {
        return Err(Error::Unsupported("another kind of compression"));
    }
    if bits & EXTENDED_L2 != 0 {
        return Err(Error::Unsupported("extended L2 entries"));
    }
    let unknown = bits & !(DIRTY | CORRUPT);
    if unknown != 0 {
        return Err(Error::UnknownFeatures(unknown));
    }
    if bits & CORRUPT != 0 && access == Access::Write {
        return Err(Error::Damaged("another program marked it so"));
    }
    if bits & DIRTY != 0 && access == Access::Write {
        return Err(Error::Unclean);
    }
    Ok(())
}
