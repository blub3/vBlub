//! The property list and its tables of blocks

use super::{LARGEST_BLOCK, SECTOR, u32_at, u64_at};
use crate::{Error, Result};

const HEADER: usize = 204;
const ENTRY: usize = 40;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Zero,
    Raw,
    Adc,
    Zlib,
    Bzip2,
}

/// Contents of the disk. What Apple's program did not copy, because nothing uses
/// it, is left out.
#[derive(Clone, Copy, Debug)]
pub struct Block {
    /// Position on the disk, in bytes
    pub start: u64,
    pub end: u64,
    pub kind: Kind,
    /// Position in the file, and length there. Zeros need nothing.
    pub offset: u64,
    pub packed: u64,
}

/// A part of the disk, usually a partition
#[derive(Clone, Copy, Debug)]
pub struct Table {
    /// Position on the disk, in bytes
    pub start: u64,
    pub end: u64,
    /// CRC-32 of its blocks, if the table has one
    pub checksum: Option<u32>,
}

/// Reads all tables. `data` is where the contents begin in the file, which has
/// `file` bytes. Everything that it returns is inside of the file and the disk.
pub fn read(text: &[u8], data: u64, file: u64, sectors: u64) -> Result<(Vec<Table>, Vec<Block>)> {
    let (mut tables, mut blocks) = (Vec::new(), Vec::new());
    let list = between(text, b"<key>blkx</key>", b"</array>");
    let (mut rest, _) = list.ok_or(Error::Damaged("no list of blocks"))?;
    // Texts cannot contain this, because `<` is written as `&lt;` there.
    while let Some((coded, after)) = between(rest, b"<data>", b"</data>") {
        let bytes = decode(coded).ok_or(Error::Damaged("list of blocks"))?;
        let table = read_table(&bytes, data, file, sectors, &mut blocks)?;
        tables.push(table);
        rest = after;
    }
    if tables.is_empty() {
        return Err(Error::Damaged("no list of blocks"));
    }
    tables.sort_unstable_by_key(|table| table.start);
    blocks.sort_unstable_by_key(|block| block.start);
    if !tables.is_sorted_by(|a, b| a.end <= b.start)
        || !blocks.is_sorted_by(|a, b| a.end <= b.start)
    {
        return Err(Error::Damaged("overlapping blocks"));
    }
    Ok((tables, blocks))
}

fn read_table(
    bytes: &[u8],
    data: u64,
    file: u64,
    sectors: u64,
    blocks: &mut Vec<Block>,
) -> Result<Table> {
    let short = || Error::Damaged("table of blocks");
    if !bytes.starts_with(b"mish") {
        return Err(short());
    }
    if u32_at(bytes, 4) != Some(1) {
        return Err(Error::Unsupported("an unknown kind of table"));
    }
    let field = |at| u64_at(bytes, at).ok_or_else(short);
    let (first, count, base) = (field(8)?, field(16)?, field(24)?);
    // In bytes, from sectors that start at `first`, inside of `limit`
    let place = |first: u64, start: u64, count: u64, limit: u64| {
        let start = first.checked_add(start)?;
        let end = start.checked_add(count).filter(|end| *end <= limit)?;
        // The size of the disk is limited.
        Some((start * SECTOR, end * SECTOR))
    };
    let (start, end) = place(0, first, count, sectors).ok_or_else(short)?;
    const CRC32: (Option<u32>, Option<u32>) = (Some(2), Some(32));
    let has_checksum = (u32_at(bytes, 64), u32_at(bytes, 68)) == CRC32;
    let entries = u32_at(bytes, 200).ok_or_else(short)? as usize;
    let list = bytes
        .get(HEADER..)
        .ok_or_else(short)?
        .as_chunks::<ENTRY>()
        .0;
    if list.len() < entries {
        return Err(short());
    }
    for entry in &list[..entries] {
        let kind = match u32_at(entry, 0).ok_or_else(short)? {
            0 => Some(Kind::Zero),
            // Not copied
            2 => None,
            1 => Some(Kind::Raw),
            0x8000_0004 => Some(Kind::Adc),
            0x8000_0005 => Some(Kind::Zlib),
            0x8000_0006 => Some(Kind::Bzip2),
            0x8000_0007 => return Err(Error::Unsupported("compression with LZFSE")),
            0x8000_0008 => return Err(Error::Unsupported("compression with LZMA")),
            // A comment, and the end
            0x7fff_fffe | 0xffff_ffff => continue,
            _ => return Err(Error::Unsupported("an unknown compression")),
        };
        let field = |at| u64_at(entry, at).ok_or_else(short);
        let (sector, count, offset, packed) = (field(8)?, field(16)?, field(24)?, field(32)?);
        let place = place(first, sector, count, end / SECTOR);
        let (start, end) = place.ok_or(Error::Damaged("block behind the end"))?;
        let Some(kind) = kind.filter(|_| count != 0) else {
            continue;
        };
        if kind == Kind::Zero {
            blocks.push(Block {
                start,
                end,
                kind,
                offset: 0,
                packed: 0,
            });
            continue;
        }
        let offset = data
            .checked_add(base)
            .and_then(|sum| sum.checked_add(offset));
        let is_inside = |offset: &u64| offset.checked_add(packed).is_some_and(|end| end <= file);
        let offset = offset.filter(is_inside);
        let offset = offset.ok_or(Error::Damaged("the file is too short"))?;
        let size = end - start;
        let fits = match kind {
            Kind::Raw => packed == size,
            // What does not become smaller is not compressed.
            _ => size <= LARGEST_BLOCK && packed <= 2 * LARGEST_BLOCK,
        };
        if !fits {
            return Err(Error::Damaged("size of a block"));
        }
        blocks.push(Block {
            start,
            end,
            kind,
            offset,
            packed,
        });
    }
    Ok(Table {
        start,
        end,
        checksum: u32_at(bytes, 72).filter(|_| has_checksum),
    })
}

/// What is between two marks, and what follows them
fn between<'a>(text: &'a [u8], before: &[u8], after: &[u8]) -> Option<(&'a [u8], &'a [u8])> {
    let find = |text: &[u8], mark: &[u8]| text.windows(mark.len()).position(|part| part == mark);
    let text = &text[find(text, before)? + before.len()..];
    let end = find(text, after)?;
    Some((&text[..end], &text[end + after.len()..]))
}

/// Base64
fn decode(text: &[u8]) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(text.len() / 4 * 3);
    let (mut bits, mut count) = (0u32, 0);
    for letter in text.iter().filter(|letter| !letter.is_ascii_whitespace()) {
        let value = match letter {
            b'A'..=b'Z' => letter - b'A',
            b'a'..=b'z' => letter - b'a' + 26,
            b'0'..=b'9' => letter - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        bits = bits << 6 | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            bytes.push((bits >> count) as u8);
        }
    }
    Some(bytes)
}
