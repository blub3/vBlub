//! CRC-32 as in Ethernet, ZIP and PNG (ISO 3309).

/// The first table is for one byte. Each of the others is for a byte that is
/// followed by one more, so that eight bytes can be looked up at once.
const TABLES: [[u32; 256]; 8] = {
    let mut tables = [[0; 256]; 8];
    let mut n = 0;
    while n < 256 {
        let mut value = n as u32;
        let mut bit = 0;
        while bit < 8 {
            let polynomial = if value & 1 != 0 { 0xedb8_8320 } else { 0 };
            value = value >> 1 ^ polynomial;
            bit += 1;
        }
        tables[0][n] = value;
        n += 1;
    }
    let mut n = 256;
    while n < 8 * 256 {
        let shorter = tables[n / 256 - 1][n % 256];
        tables[n / 256][n % 256] = shorter >> 8 ^ tables[0][(shorter & 0xff) as usize];
        n += 1;
    }
    tables
};

/// The checksum at the end of a saved state, for data that are stored next to
/// it
pub fn crc32(data: &[u8]) -> u32 {
    let (blocks, rest) = data.as_chunks::<8>();
    let crc = blocks.iter().fold(u32::MAX, |crc, block| {
        let bytes = (u64::from_le_bytes(*block) ^ u64::from(crc)).to_le_bytes();
        let tables = TABLES.iter().rev().zip(bytes);
        tables.fold(0, |sum, (table, byte)| sum ^ table[usize::from(byte)])
    });
    !rest.iter().fold(crc, |crc, byte| {
        crc >> 8 ^ TABLES[0][usize::from(crc as u8 ^ byte)]
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn known_checksum() {
        // The check value that catalogues of CRCs give for this one
        assert_eq!(super::crc32(b"123456789"), 0xcbf4_3926);
    }
}
