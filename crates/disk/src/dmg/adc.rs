//! Apple Data Compression: bytes as they are, and copies of earlier ones.

/// Fills `data`. None if the packed bytes are damaged or too few.
pub fn unpack(packed: &[u8], data: &mut [u8]) -> Option<()> {
    let mut packed = packed.iter().copied();
    let mut done = 0;
    while done < data.len() {
        let first = usize::from(packed.next()?);
        if first & 0x80 != 0 {
            for place in data.get_mut(done..done + (first & 0x7f) + 1)? {
                *place = packed.next()?;
                done += 1;
            }
            continue;
        }
        let second = usize::from(packed.next()?);
        let (count, distance) = if first & 0x40 != 0 {
            let third = usize::from(packed.next()?);
            ((first & 0x3f) + 4, second << 8 | third)
        } else {
            ((first >> 2) + 3, (first & 3) << 8 | second)
        };
        let from = done.checked_sub(distance + 1)?;
        if count > data.len() - done {
            return None;
        }
        // One by one, as a copy may contain bytes that it has just written.
        for n in 0..count {
            data[done + n] = data[from + n];
        }
        done += count;
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::unpack;

    #[test]
    fn copies_may_overlap() {
        let mut data = [0; 14];
        // Two bytes, three from two before, nine from one before
        let packed = [0x81, b'a', b'b', 0, 1, 0x45, 0, 0];
        assert_eq!(unpack(&packed, &mut data), Some(()));
        assert_eq!(&data, b"ababaaaaaaaaaa");
    }

    #[test]
    fn damage_is_noticed() {
        let mut data = [0; 8];
        // Before the start, past the end, and three that are cut off
        for packed in [
            &[0x80, 1, 0, 1][..],
            &[0x80, 1, 0x7f, 0, 0],
            &[0x87, 1, 2],
            &[0x80, 1, 0x40, 0],
            &[],
        ] {
            assert_eq!(unpack(packed, &mut data), None, "{packed:x?}");
        }
    }
}
