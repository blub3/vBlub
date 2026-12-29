use crate::des;
use std::{hint::black_box, io};

/// VNC does not use more.
const LENGTH: usize = 8;
/// Without those that look like others
const SIGNS: &[u8; 56] = b"abcdefghijkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";

pub(crate) const CHALLENGE: usize = 16;

/// What a viewer has to know. Only made up ones, because people choose words, and
/// so few letters are only good if nobody can guess any of them.
#[derive(Clone, PartialEq, Eq)]
pub struct Password([u8; LENGTH]);

impl Password {
    /// Makes one up with the random numbers of the system.
    pub fn new() -> io::Result<Self> {
        let mut signs = [0; LENGTH];
        for sign in &mut signs {
            *sign = loop {
                let [byte] = random::<1>()?;
                // Each has the same chance if the last ones, which are too few, are
                // left out.
                let whole = u8::MAX - u8::MAX % SIGNS.len() as u8;
                if byte < whole {
                    break SIGNS[usize::from(byte) % SIGNS.len()];
                }
            };
        }
        Ok(Self(signs))
    }

    /// Reads one that was stored. None if [`Password::new`] cannot have made it
    pub fn parse(text: &str) -> Option<Self> {
        let signs: [u8; LENGTH] = text.as_bytes().try_into().ok()?;
        let is_known = |sign: &u8| SIGNS.contains(sign);
        signs.iter().all(is_known).then_some(Self(signs))
    }

    /// For the person, and to store it. It is not in any message of this crate.
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).expect("only ASCII")
    }

    /// What a viewer with this password says; for tests
    #[doc(hidden)]
    pub fn answer(&self, challenge: &[u8; CHALLENGE]) -> [u8; CHALLENGE] {
        // VNC has the bits of each byte of the key in the opposite order.
        let key = self.0.map(u8::reverse_bits);
        let mut answer = [0; CHALLENGE];
        for (answer, block) in answer.chunks_mut(8).zip(challenge.chunks(8)) {
            let block = block.try_into().expect("8 bytes");
            answer.copy_from_slice(&des::encrypt(key, block));
        }
        answer
    }

    /// Takes as long for every wrong answer as for the right one.
    pub(crate) fn is_right(&self, challenge: &[u8; CHALLENGE], answer: &[u8; CHALLENGE]) -> bool {
        let right = self.answer(challenge);
        let differences = right
            .iter()
            .zip(answer)
            .fold(0, |all, (a, b)| all | (a ^ b));
        black_box(differences) == 0
    }
}

pub(crate) fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|error| io::Error::other(error.to_string()))?;
    Ok(bytes)
}

#[cfg(test)]
pub(crate) fn answer_for_tests(password: &str, challenge: &[u8; CHALLENGE]) -> [u8; CHALLENGE] {
    Password::parse(password).unwrap().answer(challenge)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn made_up_ones_are_different_and_can_be_stored() {
        let all: Vec<_> = (0..100).map(|_| Password::new().unwrap()).collect();
        for (at, own) in all.iter().enumerate() {
            assert!(Password::parse(own.as_str()).as_ref() == Some(own));
            assert!(!all[..at].contains(own));
        }
        // Every sign is used.
        let used = |sign: &u8| all.iter().any(|own| own.0.contains(sign));
        assert!(SIGNS.iter().filter(|sign| used(sign)).count() > 50);
        for wrong in ["", "short", "ninesigns", "with spa", "zero0000", "äbcdefg"] {
            assert!(Password::parse(wrong).is_none(), "{wrong}");
        }
    }

    #[test]
    fn only_the_right_answer_counts() {
        let own = Password::parse("abcdefgh").unwrap();
        let challenge = std::array::from_fn(|at| at as u8);
        let right = own.answer(&challenge);
        // The key is "abcdefgh" with turned bits.
        let key = [0x86, 0x46, 0xc6, 0x26, 0xa6, 0x66, 0xe6, 0x16];
        assert_eq!(right[..8], des::encrypt(key, [0, 1, 2, 3, 4, 5, 6, 7]));
        assert!(own.is_right(&challenge, &right));
        for at in 0..CHALLENGE {
            let mut wrong = right;
            wrong[at] ^= 0x10;
            assert!(!own.is_right(&challenge, &wrong));
        }
        let other = Password::parse("abcdefgi").unwrap();
        assert!(!own.is_right(&challenge, &other.answer(&challenge)));
    }
}
