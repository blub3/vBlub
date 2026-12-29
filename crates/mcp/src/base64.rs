//! Base64 of RFC 4648, with padding

const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn encode(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for part in bytes.chunks(3) {
        let byte = |place: usize| u32::from(part.get(place).copied().unwrap_or(0));
        let bits = byte(0) << 16 | byte(1) << 8 | byte(2);
        for digit in 0..4 {
            text.push(if digit <= part.len() {
                char::from(DIGITS[(bits >> (18 - 6 * digit)) as usize & 63])
            } else {
                '='
            });
        }
    }
    text
}

/// The examples of the RFC, and all digits
#[test]
fn bytes_become_text() {
    let expected = [
        "", "Zg==", "Zm8=", "Zm9v", "Zm9vYg==", "Zm9vYmE=", "Zm9vYmFy",
    ];
    for (length, text) in expected.iter().enumerate() {
        assert_eq!(encode(&b"foobar"[..length]), *text);
    }
    let all: Vec<u8> = (0..64u32)
        .collect::<Vec<_>>()
        .chunks(4)
        .flat_map(|d| (d[0] << 18 | d[1] << 12 | d[2] << 6 | d[3]).to_be_bytes()[1..].to_vec())
        .collect();
    assert_eq!(encode(&all).as_bytes(), DIGITS);
}
