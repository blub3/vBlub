//! Numbers and bits as Apple's formats have them: the highest byte and the
//! highest bit first

/// Two bytes at `at`, which must be there
pub fn half(bytes: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([bytes[at], bytes[at + 1]])
}

/// Four bytes at `at`, which must be there
pub fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from(half(bytes, at)) << 16 | u32::from(half(bytes, at + 2))
}

/// Eight bytes at `at`, which must be there
pub fn long(bytes: &[u8], at: usize) -> u64 {
    u64::from(word(bytes, at)) << 32 | u64::from(word(bytes, at + 4))
}

/// One bit for each block or node
pub struct Bits {
    words: Vec<u64>,
    count: u64,
}

impl Bits {
    pub fn new(count: u64) -> Self {
        Self {
            words: vec![0; count.div_ceil(64) as usize],
            count,
        }
    }

    /// Bits as they are on the disk. Missing ones are 0.
    pub fn from_disk(bytes: &[u8], count: u64) -> Self {
        let mut bits = Self::new(count);
        for (word, bytes) in bits.words.iter_mut().zip(bytes.chunks(8)) {
            let mut all = [0; 8];
            all[..bytes.len()].copy_from_slice(bytes);
            *word = u64::from_be_bytes(all);
        }
        let rest = count % 64;
        if rest != 0
            && let Some(last) = bits.words.last_mut()
        {
            *last &= !(u64::MAX >> rest);
        }
        bits
    }

    pub fn get(&self, n: u64) -> bool {
        n < self.count && self.words[(n / 64) as usize] << (n % 64) >> 63 != 0
    }

    pub fn set(&mut self, n: u64) {
        self.words[(n / 64) as usize] |= 1 << (63 - n % 64);
    }

    /// How many are set
    pub fn count(&self) -> u64 {
        let ones = self.words.iter().map(|word| u64::from(word.count_ones()));
        ones.sum()
    }

    /// Calls `action` with the first and the number of each row of bits for
    /// which `is_wanted` says yes. It gets 64 bits of both at once.
    pub fn runs(
        &self,
        other: &Self,
        is_wanted: impl Fn(u64, u64) -> u64,
        mut action: impl FnMut(u64, u64),
    ) {
        let mut start = None;
        for (n, (one, two)) in (0..).zip(self.words.iter().zip(&other.words)) {
            let wanted = is_wanted(*one, *two);
            let same = if start.is_some() { u64::MAX } else { 0 };
            if wanted == same {
                continue;
            }
            for bit in 0..64 {
                let number = n * 64 + bit;
                let is_set = wanted << bit >> 63 != 0 && number < self.count;
                match start {
                    None if is_set => start = Some(number),
                    Some(first) if !is_set => {
                        action(first, number - first);
                        start = None;
                    }
                    _ => {}
                }
            }
        }
        if let Some(first) = start {
            action(first, self.count - first);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_of_bits_are_found_whole() {
        let mut bytes = vec![0; 25];
        bytes[7] = 0x01; // 63
        bytes[8..24].fill(0xff); // 64 to 191
        bytes[24] = 0xa0; // 192 and 194
        let bits = Bits::from_disk(&bytes, 195);
        assert_eq!(bits.count(), 131);
        assert!(bits.get(63) && !bits.get(62) && !bits.get(500));

        let none = Bits::new(195);
        let mut runs = vec![];
        bits.runs(&none, |a, _| a, |first, count| runs.push((first, count)));
        assert_eq!(runs, [(63, 130), (194, 1)]);
        runs.clear();
        bits.runs(&none, |a, _| !a, |first, count| runs.push((first, count)));
        assert_eq!(runs, [(0, 63), (193, 1)]);

        // Bits behind the end do not count.
        assert_eq!(Bits::from_disk(&[0xff; 3], 10).count(), 10);
    }
}
