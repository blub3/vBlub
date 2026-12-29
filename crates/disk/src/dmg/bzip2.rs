//! Unpacks bzip2 data. Every number in them is checked, and nothing is reserved
//! for more than the largest block that the format has.

/// The first six bytes of a block, and those after the last one
const BLOCK: u64 = 0x3141_5926_5359;
const END: u64 = 0x1772_4538_5090;
/// Symbols that are coded with the same table
const GROUP: usize = 50;
const LONGEST_CODE: usize = 20;

/// Like the usual CRC-32, but the first bit is the highest one.
const CRC: [u32; 256] = {
    let mut table = [0; 256];
    let mut n = 0;
    while n < 256 {
        let mut value = (n as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            value = value << 1 ^ if value >> 31 != 0 { 0x04c1_1db7 } else { 0 };
            bit += 1;
        }
        table[n] = value;
        n += 1;
    }
    table
};

struct Bits<'a> {
    packed: &'a [u8],
    /// Position in bits
    position: usize,
}

impl Bits<'_> {
    /// The next bits, up to 32. Zeros follow the end.
    fn peek(&self, count: usize) -> u32 {
        let rest = self.packed.get(self.position / 8..).unwrap_or(&[]);
        let mut bytes = [0; 8];
        let length = rest.len().min(8);
        bytes[..length].copy_from_slice(&rest[..length]);
        let bits = u64::from_be_bytes(bytes) << (self.position % 8);
        (bits >> 32 >> (32 - count)) as u32
    }

    fn skip(&mut self, count: usize) -> Option<()> {
        self.position += count;
        (self.position <= 8 * self.packed.len()).then_some(())
    }

    fn take(&mut self, count: usize) -> Option<u32> {
        let bits = self.peek(count);
        self.skip(count)?;
        Some(bits)
    }

    fn flag(&mut self) -> Option<bool> {
        Some(self.take(1)? != 0)
    }
}

/// A Huffman code, whose symbols are sorted by the lengths of their codes
struct Code {
    symbols: Vec<u16>,
    /// For each length: the first code that is longer, filled up with zeros at
    /// its end, and what to add to a code to find its symbol
    lengths: [(u32, i32); LONGEST_CODE + 1],
}

impl Code {
    fn read(bits: &mut Bits, count: usize) -> Option<Self> {
        let mut length = bits.take(5)? as usize;
        let mut symbols = Vec::with_capacity(count);
        for symbol in 0..count {
            loop {
                if !(1..=LONGEST_CODE).contains(&length) {
                    return None;
                }
                if !bits.flag()? {
                    break;
                }
                if bits.flag()? {
                    length -= 1;
                } else {
                    length += 1;
                }
            }
            symbols.push((length, symbol as u16));
        }
        symbols.sort_unstable();
        let mut lengths = [(0, 0); LONGEST_CODE + 1];
        let (mut code, mut before) = (0, 0);
        for (length, entry) in lengths.iter_mut().enumerate().skip(1) {
            code *= 2;
            let end = symbols.partition_point(|(other, _)| *other <= length);
            let after = code + (end - before) as u32;
            if after > 1 << length {
                return None;
            }
            *entry = (
                after << (LONGEST_CODE - length),
                before as i32 - code as i32,
            );
            (code, before) = (after, end);
        }
        let symbols = symbols.into_iter().map(|(_, symbol)| symbol).collect();
        Some(Self { symbols, lengths })
    }

    fn next(&self, bits: &mut Bits) -> Option<u16> {
        let code = bits.peek(LONGEST_CODE);
        let length = (1..=LONGEST_CODE).find(|length| code < self.lengths[*length].0)?;
        bits.skip(length)?;
        let index = (code >> (LONGEST_CODE - length)) as i32 + self.lengths[length].1;
        self.symbols.get(usize::try_from(index).ok()?).copied()
    }
}

/// Fills `data`. None if the packed bytes are damaged, or do not have exactly
/// as many.
pub fn unpack(packed: &[u8], data: &mut [u8]) -> Option<()> {
    let mut bits = Bits {
        packed,
        position: 0,
    };
    // "BZh" and the size of the blocks in units of 100000 bytes
    if bits.take(24)? != 0x42_5a68 {
        return None;
    }
    let level = bits.take(8)?.checked_sub(u32::from(b'0'))?;
    if !(1..=9).contains(&level) {
        return None;
    }
    let most = level as usize * 100_000;
    let mut block = Vec::new();
    let (mut done, mut checksums) = (0, 0u32);
    loop {
        let start = u64::from(bits.take(24)?) << 24 | u64::from(bits.take(24)?);
        let checksum = bits.take(32)?;
        match start {
            BLOCK => {}
            END => return (checksum == checksums && done == data.len()).then_some(()),
            _ => return None,
        }
        // An old way to mix the bytes, which no program has used since 1997
        if bits.flag()? {
            return None;
        }
        let first = bits.take(24)? as usize;
        read_block(&mut bits, &mut block, most)?;
        let count = write_block(&mut block, first, &mut data[done..], checksum)?;
        done += count;
        checksums = checksums.rotate_left(1) ^ checksum;
    }
}

/// Reads the sorted bytes of a block.
fn read_block(bits: &mut Bits, block: &mut Vec<u32>, most: usize) -> Option<()> {
    let rows = bits.take(16)?;
    let mut bytes = Vec::with_capacity(256);
    for row in (0..16).filter(|row| rows << row & 0x8000 != 0) {
        let columns = bits.take(16)?;
        bytes.extend(
            (0..16u8)
                .filter(|n| columns << n & 0x8000 != 0)
                .map(|n| row << 4 | n),
        );
    }
    if bytes.is_empty() {
        return None;
    }
    // Two for the digits of runs, one for the end, but none for the newest byte
    let symbols = bytes.len() + 2;
    let end = symbols as u16 - 1;

    let count = bits.take(3)? as usize;
    if !(2..=6).contains(&count) {
        return None;
    }
    let mut recent = [0, 1, 2, 3, 4, 5];
    let mut tables = vec![0; bits.take(15)? as usize];
    for table in &mut tables {
        let mut place = 0;
        while bits.flag()? {
            place += 1;
            if place == count {
                return None;
            }
        }
        recent[..=place].rotate_right(1);
        *table = recent[0];
    }
    let codes: Option<Vec<_>> = (0..count).map(|_| Code::read(bits, symbols)).collect();
    let codes = codes?;

    block.clear();
    // The digits of a run's length are 1 and 2, the lowest first.
    let (mut run, mut digit) = (0, 1);
    for table in tables {
        for _ in 0..GROUP {
            let symbol = codes[table].next(bits)?;
            if symbol < 2 {
                run += digit << symbol;
                digit *= 2;
                // So they cannot become too large either.
                if run > most - block.len() {
                    return None;
                }
                continue;
            }
            block.resize(block.len() + run, u32::from(bytes[0]));
            (run, digit) = (0, 1);
            if symbol == end {
                return Some(());
            }
            if block.len() == most {
                return None;
            }
            bytes[..usize::from(symbol)].rotate_right(1);
            block.push(u32::from(bytes[0]));
        }
    }
    None
}

/// Puts the bytes of a block back in order and unpacks their runs. Returns how
/// many they are.
fn write_block(block: &mut [u32], first: usize, data: &mut [u8], checksum: u32) -> Option<usize> {
    let mut places = [0; 256];
    for entry in block.iter() {
        places[*entry as usize] += 1;
    }
    let mut sum = 0;
    for place in &mut places {
        sum += std::mem::replace(place, sum);
    }
    // Above each byte, the place of the one that follows
    for n in 0..block.len() {
        let place = &mut places[(block[n] & 0xff) as usize];
        block[*place] |= (n as u32) << 8;
        *place += 1;
    }
    let mut entry = *block.get(first)?;
    let (mut done, mut crc) = (0, !0u32);
    let (mut same, mut last) = (0, 0);
    for _ in 0..block.len() {
        entry = block[(entry >> 8) as usize];
        let byte = entry as u8;
        // After four equal bytes comes the number of further ones.
        let count = if same == 4 {
            same = 0;
            usize::from(byte)
        } else {
            same = if same > 0 && byte == last {
                same + 1
            } else {
                1
            };
            last = byte;
            1
        };
        data.get_mut(done..done + count)?.fill(last);
        done += count;
        for _ in 0..count {
            crc = crc << 8 ^ CRC[(crc >> 24) as usize ^ usize::from(last)];
        }
    }
    (!crc == checksum).then_some(done)
}

#[cfg(test)]
mod tests {
    use super::unpack;

    /// What Python's module `bz2` makes of some data: a byte, text, runs of many
    /// lengths, noise with all bytes, and more than one block
    fn examples() -> Vec<(Vec<u8>, Vec<u8>)> {
        let runs = (0..60).flat_map(|n| vec![n as u8 % 3; n * 7 % 600]);
        let runs = runs.collect();
        let mut value = 1u32;
        let noise = std::iter::repeat_with(|| {
            value = value.wrapping_mul(1_103_515_245).wrapping_add(12345) & 0x7fff_ffff;
            (value >> 16) as u8
        });
        let noise = noise.take(200).collect();
        let packed = |text: &str| {
            let digits = text.as_bytes().chunks(2);
            let bytes = digits.map(|two| str::from_utf8(two).unwrap());
            bytes
                .map(|two| u8::from_str_radix(two, 16).unwrap())
                .collect()
        };
        [
            (
                b"x".to_vec(),
                "\
                425a6839314159265359774bb01400000000800040200021184682ee48a70a120ee9760280",
            ),
            (
                b"She sells sea shells. ".repeat(40),
                "\
                425a6839314159265359d08a2e44000077938040010800224408002000508604052a13d13427\
                84c1304d89f09c13a2702684e89b13813c0982afc5dc914e142434228b9100",
            ),
            (
                runs,
                "\
                425a68313141592653592f0a0da8000036fffff8912244891224489122448912244891224489\
                120408102040810204081020482000841a6aa00001a0190d1a0f48c9a627a9e86a09549ffaaa\
                00000000000000346da380e63acbc7a157b97eb2acba77718151e80102384204298e63b4bc5f\
                3d4a8c47e4eb652d83bc314932dc40020c509f46332194ce5659453535f5fe651f7f43084040\
                58884b111111111111111111111555555010103f8bb9229c2848178506d400",
            ),
            (
                noise,
                "\
                425a6831314159265359d52cc0810000507ffff322a99fe220b9bfa9eb1fedd7ca756d23c3ea\
                66f35d320bdb961a7dfd110b18b000bb6480340c2019309900d32698418693468641a6464d19\
                311806a34c4c0329a69b534da6a7a665438130264d34c4c98434c9a604c10c09a626230991b4\
                034468c04c9800990368351a61c8f534c4c9a62683131193023434c004c13464c09a6130d000\
                83d4c68004c980988141d17b754538f4839c45339860afe032ff1f0eca30c007ce70bfb3bdfd\
                11f882ec0a12f034fcfd5fdc59be9e106fd637a80f94cabf158ff6ffc5fd0b518becb908fa3a\
                f55f9c2c186a02f3fac818c3e2c3c1d56140137bc05658ffa94a3336bc79020446e3dae0ac2f\
                0c79b7a8230daa4668388740861e76ffa7cc33e85a757a6b0cec686a422925bdbd75d67120e2\
                b856b402ca2bd6dc12370c37b6edf100024b4606eeb7c136fef04d00758bb9229c28486a9660\
                4080",
            ),
            (
                b"ab".repeat(130_000),
                "\
                425a6831314159265359f14b8b270061a30100300020003080291942505aa1282e6282b24ca6\
                b2037dbcf800c3460200600040006100523542505942505cc50564994d66c7c03dc000ea8404\
                00c0008000c2013518aa4918aa491c5dc914e14241de8e7c5c",
            ),
        ]
        .map(|(data, text)| (data, packed(text)))
        .into()
    }

    #[test]
    fn examples_are_unpacked() {
        for (expected, packed) in examples() {
            let mut data = vec![0; expected.len()];
            assert_eq!(unpack(&packed, &mut data), Some(()));
            assert!(data == expected);
            // One byte too many or too few
            data.push(0);
            assert_eq!(unpack(&packed, &mut data), None);
            data.truncate(expected.len() - 1);
            assert_eq!(unpack(&packed, &mut data), None);
        }
    }

    /// The checksums find all damage that the decoder does not. Some bits change
    /// nothing, such as those of codes that are never used.
    #[test]
    fn damage_is_noticed() {
        for (expected, packed) in examples() {
            let mut data = vec![0; expected.len()];
            for length in 0..packed.len() {
                assert_eq!(unpack(&packed[..length], &mut data), None);
            }
            // The last example takes longer.
            let step = if expected.len() > 100_000 { 7 } else { 1 };
            for bit in (0..8 * packed.len()).step_by(step) {
                let mut damaged = packed.clone();
                damaged[bit / 8] ^= 1 << (bit % 8);
                if unpack(&damaged, &mut data).is_some() {
                    assert!(data == expected, "bit {bit}");
                }
            }
        }
    }
}
