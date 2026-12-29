//! What the tests of every part need. Not for use in the emulator itself.

use crate::{CHECKSUM_BYTES, FORMAT, MAGIC, State, crc32, restore, save};

/// Up to this place every byte is altered, after it only some.
const THOROUGH_BYTES: usize = 2000;

/// Restores the state of `from` into `to`, and checks that `to` then saves the
/// same. The caller still has to check that both behave the same.
///
/// # Panics
/// If this fails.
pub fn transfer<T: State + ?Sized>(from: &T, to: &mut T) {
    let saved = save(from);
    if let Err(error) = restore(to, &saved) {
        panic!("the state cannot be restored: {error}");
    }
    assert!(save(to) == saved, "the restored part saves something else");
}

/// Damages the state of `part` in many ways and restores it into what `fresh`
/// makes. All that is missing something must be refused. Altered values with a
/// correct checksum may be accepted, but then `exercise` must not panic.
///
/// # Panics
/// If damaged data are accepted that should not be.
pub fn damage<T: State>(part: &T, mut fresh: impl FnMut() -> T, mut exercise: impl FnMut(&mut T)) {
    let saved = save(part);
    let end = saved.len() - CHECKSUM_BYTES;
    let step = (end / THOROUGH_BYTES) | 1;
    let places = || (0..end).filter(|at| *at < THOROUGH_BYTES || at % step == 0);

    for length in places() {
        let short = &saved[..length];
        assert!(restore(&mut fresh(), short).is_err(), "{length} bytes");
        if length >= MAGIC.len() + size_of_val(&FORMAT) {
            let short = with_checksum(short);
            assert!(restore(&mut fresh(), &short).is_err(), "{length} bytes");
        }
    }
    let mut long = saved[..end].to_vec();
    long.push(0);
    assert!(restore(&mut fresh(), &with_checksum(&long)).is_err());

    for at in places() {
        for change in [0x01, 0x80, 0xff] {
            let mut altered = saved.clone();
            altered[at] ^= change;
            assert!(restore(&mut fresh(), &altered).is_err(), "byte {at}");
            let mut part = fresh();
            if restore(&mut part, &with_checksum(&altered[..end])).is_ok() {
                exercise(&mut part);
            }
        }
    }
}

fn with_checksum(data: &[u8]) -> Vec<u8> {
    let mut data = data.to_vec();
    data.extend(crc32(&data).to_le_bytes());
    data
}
