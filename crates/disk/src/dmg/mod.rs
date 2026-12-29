//! Apple's disk images, whose blocks can be compressed. They are only read.
//!
//! At the end of the file is a trailer, which tells where a property list is.
//! That contains tables of blocks, usually one for each partition. All numbers
//! are big-endian, and sizes are in sectors of 512 bytes.

mod adc;
mod bzip2;
mod table;

use crate::{Error, Result, Storage, position::implement_io};
use miniz_oxide::inflate::core::{DecompressorOxide, decompress, inflate_flags};
use std::io;
use table::{Block, Kind, Table};

const SECTOR: u64 = 512;
const TRAILER: usize = 512;
/// More than any disk of a Mac of that time could have: its partition map
/// counts sectors with 32 bits.
const MOST_SECTORS: u64 = 1 << 32;
/// Real images have some 60 bytes for each block of 256 KB or more.
const LONGEST_LIST: u64 = 1 << 26;
/// Of a compressed block, unpacked. Apple's program makes them 1 MB or less.
const LARGEST_BLOCK: u64 = 1 << 24;

/// How much `convert` reads at once, and the unit in which it leaves out zeros
const STEP: usize = 1 << 20;
const PIECE: usize = 1 << 16;

/// An image in Apple's format UDIF, usually called `.dmg`: uncompressed, or
/// compressed with zlib, bzip2 or ADC
pub struct Dmg {
    storage: Box<dyn Storage>,
    size: u64,
    /// Sorted, and none overlaps another. What is between them is empty.
    blocks: Vec<Block>,
    tables: Vec<Table>,
    /// The block that was unpacked last, and its contents
    unpacked: Option<usize>,
    data: Vec<u8>,
    position: u64,
}

fn number<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..)?.first_chunk().copied()
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    number(bytes, at).map(u32::from_be_bytes)
}

fn u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    number(bytes, at).map(u64::from_be_bytes)
}

impl Dmg {
    /// Whether a file is an image in one of Apple's own formats, also in those
    /// that [`open`](Self::open) refuses. Without this, they look like raw
    /// images with strange contents.
    pub fn is_one(storage: &impl Storage) -> Result<bool> {
        let (start, end) = ends(storage)?;
        let own = ["koly", "encrcdsa", "sprs"];
        Ok(own.iter().any(|own| start.starts_with(own.as_bytes()))
            || end.starts_with(b"koly")
            || end.ends_with(b"cdsaencr"))
    }

    pub fn open(storage: impl Storage + 'static) -> Result<Self> {
        let (start, end) = ends(&storage)?;
        if start.starts_with(b"encrcdsa") || end.ends_with(b"cdsaencr") {
            return Err(Error::Unsupported("encryption"));
        }
        if start.starts_with(b"sprs") {
            return Err(Error::Unsupported("Apple's format for growing images"));
        }
        if !end.starts_with(b"koly") {
            if start.starts_with(b"koly") {
                return Err(Error::Unsupported("an old order of its parts"));
            }
            return Err(Error::NotDmg);
        }
        let short = Error::Damaged("trailer");
        let fields = (|| {
            let [version, length] = [4, 8].map(|at| u32_at(&end, at));
            let numbers = [24, 216, 224, 492].map(|at| u64_at(&end, at));
            let segments = u32_at(&end, 60)?;
            let [data, list, list_length, sectors] = numbers;
            Some((
                [version?, length?, segments],
                [data?, list?, list_length?, sectors?],
            ))
        })();
        let ([version, length, segments], [data, list, list_length, sectors]) =
            fields.ok_or(short)?;
        if (version, length) != (4, TRAILER as u32) {
            return Err(Error::Unsupported("an unknown version of Apple's format"));
        }
        if segments > 1 {
            return Err(Error::Unsupported("several files"));
        }
        if list_length == 0 {
            return Err(Error::Unsupported("an old kind of table"));
        }
        if sectors > MOST_SECTORS {
            return Err(Error::TooLarge);
        }
        let file = storage.size()?;
        let is_inside = list.checked_add(list_length).is_some_and(|end| end <= file);
        if !is_inside || list_length > LONGEST_LIST {
            return Err(Error::Damaged("place of the list of blocks"));
        }
        let mut text = vec![0; list_length as usize];
        storage.read_at(list, &mut text)?;
        let (tables, blocks) = table::read(&text, data, file, sectors)?;
        Ok(Self {
            storage: Box::new(storage),
            size: sectors * SECTOR,
            blocks,
            tables,
            unpacked: None,
            data: Vec::new(),
            position: 0,
        })
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    /// The bytes that a raw image needs at most if it has holes where this one
    /// says that the disk is empty
    pub fn used(&self) -> u64 {
        let blocks = self.blocks.iter().filter(|block| block.kind != Kind::Zero);
        blocks.map(|block| block.end - block.start).sum()
    }

    /// Writes the contents of the disk into an empty file, which becomes a raw
    /// image with holes where the disk is empty. Compares the checksums that the
    /// image has. `go_on` gets how many bytes are done and how many there are,
    /// and returns false to cancel. Then the result is false. In that case and
    /// after an error, what exists should be deleted.
    pub fn convert(
        &mut self,
        target: &dyn Storage,
        go_on: &mut dyn FnMut(u64, u64) -> bool,
    ) -> Result<bool> {
        if target.size()? != 0 {
            return Err(Error::NotEmpty);
        }
        target.set_size(self.size)?;
        let mut data = vec![0; STEP];
        let mut checks = Checks::default();
        let mut done = 0;
        while go_on(done, self.size) {
            if done == self.size {
                checks.finish(&self.tables, self.size)?;
                target.sync()?;
                return Ok(true);
            }
            let count = (self.size - done).min(STEP as u64) as usize;
            self.read_at(done, &mut data[..count])?;
            checks.add(&self.tables, &self.blocks, done, &data[..count])?;
            for piece in data[..count].chunks(PIECE) {
                if piece.iter().any(|byte| *byte != 0) {
                    target.write_at(done, piece)?;
                }
                done += piece.len() as u64;
            }
        }
        Ok(false)
    }

    fn read_at(&mut self, mut position: u64, mut data: &mut [u8]) -> io::Result<()> {
        // The first block that ends behind the position
        let mut index = self.blocks.partition_point(|block| block.end <= position);
        while !data.is_empty() {
            let block = self.blocks.get(index);
            let left = |end: u64| (end - position).min(data.len() as u64) as usize;
            let count = match block {
                None => data.len(),
                Some(block) if position < block.start => left(block.start),
                Some(block) => left(block.end),
            };
            let (now, rest) = data.split_at_mut(count);
            match block.filter(|block| position >= block.start) {
                None => now.fill(0),
                Some(&Block {
                    start,
                    end,
                    kind,
                    offset,
                    ..
                }) => {
                    let place = position - start;
                    match kind {
                        Kind::Zero => now.fill(0),
                        Kind::Raw => self.storage.read_at(offset + place, now)?,
                        _ => {
                            self.unpack(index)?;
                            now.copy_from_slice(&self.data[place as usize..][..count]);
                        }
                    }
                    if position + count as u64 == end {
                        index += 1;
                    }
                }
            }
            position += count as u64;
            data = rest;
        }
        Ok(())
    }

    fn unpack(&mut self, index: usize) -> Result<()> {
        if self.unpacked == Some(index) {
            return Ok(());
        }
        self.unpacked = None;
        let block = &self.blocks[index];
        // Both were limited when the tables were read.
        let mut packed = vec![0; block.packed as usize];
        self.storage.read_at(block.offset, &mut packed)?;
        self.data.resize((block.end - block.start) as usize, 0);
        let result = match block.kind {
            Kind::Zlib => unpack_zlib(&packed, &mut self.data),
            Kind::Bzip2 => bzip2::unpack(&packed, &mut self.data),
            Kind::Adc => adc::unpack(&packed, &mut self.data),
            Kind::Zero | Kind::Raw => unreachable!("they are not compressed"),
        };
        result.ok_or(Error::Damaged("compressed block"))?;
        self.unpacked = Some(index);
        Ok(())
    }

    fn write_at(&mut self, _: u64, _: &[u8]) -> io::Result<()> {
        Err(Error::ReadOnly.into())
    }

    fn sync(&mut self) -> io::Result<()> {
        Ok(())
    }
}

implement_io!(Dmg);

/// The first eight bytes of a file and its last 512
fn ends(storage: &impl Storage) -> Result<([u8; 8], [u8; TRAILER])> {
    let (mut start, mut end) = ([0; 8], [0; TRAILER]);
    storage.read_at(0, &mut start)?;
    if let Some(place) = storage.size()?.checked_sub(TRAILER as u64) {
        storage.read_at(place, &mut end)?;
    }
    Ok((start, end))
}

fn unpack_zlib(packed: &[u8], data: &mut [u8]) -> Option<()> {
    use miniz_oxide::inflate::TINFLStatus::Done;
    let flags = inflate_flags::TINFL_FLAG_PARSE_ZLIB_HEADER
        | inflate_flags::TINFL_FLAG_COMPUTE_ADLER32
        | inflate_flags::TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF;
    let (status, _, count) = decompress(&mut DecompressorOxide::new(), packed, data, 0, flags);
    (status == Done && count == data.len()).then_some(())
}

/// Compares the blocks with the checksums of their tables, while the disk is
/// read from the start to the end. What is between blocks does not count.
#[derive(Default)]
struct Checks {
    /// The first ones that are not finished
    table: usize,
    block: usize,
    hasher: crc32fast::Hasher,
}

impl Checks {
    fn add(&mut self, tables: &[Table], blocks: &[Block], start: u64, data: &[u8]) -> Result<()> {
        let end = start + data.len() as u64;
        while let Some(block) = blocks.get(self.block)
            && block.start < end
        {
            self.finish(tables, block.start)?;
            let from = block.start.max(start);
            let to = block.end.min(end);
            self.hasher
                .update(&data[(from - start) as usize..(to - start) as usize]);
            if block.end > end {
                break;
            }
            self.block += 1;
        }
        Ok(())
    }

    /// Finishes the tables that end before a position.
    fn finish(&mut self, tables: &[Table], position: u64) -> Result<()> {
        while let Some(table) = tables.get(self.table)
            && table.end <= position
        {
            let found = std::mem::take(&mut self.hasher).finalize();
            if table.checksum.is_some_and(|checksum| checksum != found) {
                return Err(Error::Damaged("wrong checksum"));
            }
            self.table += 1;
        }
        Ok(())
    }
}
