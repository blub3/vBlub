// Compiled twice: for the host as part of the test, and for PowerPC as part of
// guest/program.rs. Both must give the same results, so nothing here may depend
// on byte order or pointer size.

use core::hint::black_box;
use core::sync::atomic::{AtomicU32, Ordering};

pub const STAGES: u32 = 12;

fn next(seed: &mut u32) -> u32 {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 17;
    *seed ^= *seed << 5;
    *seed
}

fn mix(hash: u32, value: u32) -> u32 {
    (hash ^ value).wrapping_mul(0x0100_0193).rotate_left(5)
}

/// Runs one group of computations and returns a hash of the results.
pub fn stage(number: u32, mut seed: u32) -> u32 {
    let seed = &mut seed;
    let mut hash = number;
    for round in 0..200u32 {
        let (a, b) = (black_box(next(seed)), black_box(next(seed)));
        let small = b >> (a & 31);
        match number {
            0 => {
                hash = mix(hash, a.wrapping_add(b) ^ a.wrapping_sub(small));
                hash = mix(hash, a.wrapping_mul(b));
                hash = mix(hash, a.checked_div(small).unwrap_or(7));
                hash = mix(
                    hash,
                    (a as i32).checked_div(small as i32).unwrap_or(7) as u32,
                );
                hash = mix(
                    hash,
                    (a as i32).checked_rem(b as i32 >> 20).unwrap_or(7) as u32,
                );
                let (sum, carry) = a.overflowing_add(b);
                hash = mix(hash, sum.wrapping_add(u32::from(carry)));
            }
            1 => {
                hash = mix(hash, a << (b & 31) ^ a >> (b & 15));
                hash = mix(hash, ((a as i32) >> (b & 31)) as u32);
                hash = mix(
                    hash,
                    a.rotate_left(b) ^ a.leading_zeros() ^ b.trailing_zeros(),
                );
                hash = mix(hash, a.count_ones() + a.swap_bytes().wrapping_mul(3));
                hash = mix(hash, (a as i8 as i32 * b as i16 as i32) as u32);
                hash = mix(hash, (a & 0x00ff_ff00) | (b & !0x00ff_ff00));
            }
            2 => {
                let wide = u64::from(a) << 32 | u64::from(b);
                let other = u64::from(small) << (a & 40) | 1;
                for value in [
                    wide.wrapping_mul(other),
                    wide / other,
                    wide % other,
                    wide.wrapping_sub(other << 7),
                    wide >> (b & 63),
                    ((wide as i64) >> (a & 63)) as u64,
                    ((wide as i64) / (other as i64 | 1)) as u64,
                ] {
                    hash = mix(mix(hash, value as u32), (value >> 32) as u32);
                }
            }
            3 => {
                // Bytes and misaligned words
                let mut bytes = [0u8; 40];
                for (n, byte) in bytes.iter_mut().enumerate() {
                    *byte = (a >> (n % 25)) as u8 ^ n as u8;
                }
                let bytes = black_box(bytes);
                let at = (b % 33) as usize;
                let word: [u8; 4] = bytes[at..at + 4].try_into().unwrap();
                hash = mix(hash, u32::from_be_bytes(word));
                hash = mix(hash, u32::from_le_bytes(word));
                hash = mix(hash, i16::from_be_bytes([bytes[at], bytes[at + 1]]) as u32);
                hash = bytes.iter().fold(hash, |h, &byte| mix(h, byte.into()));
            }
            4 => {
                let mut list = [0u32; 24];
                list.fill_with(|| next(seed) % 1000);
                sort(&mut list);
                hash = list.iter().fold(hash, |h, &value| mix(h, value));
            }
            5 => {
                // A jump table and calls through pointers
                let functions: [fn(u32, u32) -> u32; 4] =
                    [u32::wrapping_add, u32::min, |a, b| a & !b, |a, b| !(a ^ b)];
                hash = mix(hash, black_box(functions)[(a & 3) as usize](a, b));
                hash = mix(
                    hash,
                    match b % 9 {
                        0 => a >> 3,
                        1 => a.wrapping_mul(9),
                        2 => a ^ round,
                        3 => a.reverse_bits(),
                        4 => a | 0x8000,
                        5 => a.wrapping_neg(),
                        6 => a.saturating_sub(b),
                        7 => a.saturating_add(b),
                        _ => b,
                    },
                );
            }
            6 => hash = mix(hash, ackermann(2, a % 12)),
            7 => {
                // Double precision, with conversions from and to integers
                let (x, y) = (f64::from(a) / 65536.0, f64::from(b as i32) * 0.1);
                for value in [x + y, x - y, x * y, x / (y * y + 1.0), -x, (x * y).abs()] {
                    let bits = value.to_bits();
                    hash = mix(mix(hash, bits as u32), (bits >> 32) as u32);
                    hash = mix(hash, value as i32 as u32);
                    hash = mix(hash, value as u32);
                }
                hash = mix(hash, u32::from(x < y) | u32::from(x * 2.0 >= y * y) << 1);
            }
            8 => {
                // Single precision, down to denormalized numbers
                let x = f32::from_bits(a & 0x3fff_ffff);
                let y = f32::from_bits(b & 0xbfff_ffff);
                for value in [x + y, x - y, x * y, x / (y * y + 1.0), x.max(y)] {
                    hash = mix(hash, value.to_bits());
                    hash = mix(hash, (value * 1e6) as i32 as u32);
                }
                hash = mix(hash, ((f64::from(x) * f64::from(y)) as f32).to_bits());
            }
            9 => {
                let word = AtomicU32::new(a);
                let byte = core::sync::atomic::AtomicU8::new(b as u8);
                hash = mix(hash, word.fetch_add(b, Ordering::SeqCst));
                hash = mix(hash, word.fetch_xor(small, Ordering::AcqRel));
                hash = mix(hash, byte.fetch_sub(a as u8, Ordering::Relaxed).into());
                let result = word.compare_exchange(b, a, Ordering::SeqCst, Ordering::Relaxed);
                hash = mix(hash, u32::from(result.is_ok()));
                hash = mix(
                    hash,
                    word.load(Ordering::Acquire) ^ u32::from(byte.into_inner()),
                );
            }
            // The last two are loops that compilers turn into vector code. Each
            // round computes a lot, so some rounds are enough.
            _ if round >= 40 => break,
            10 => hash = mix(hash, integer_arrays(seed)),
            _ => hash = mix(hash, float_arrays(seed)),
        }
    }
    hash
}

fn integer_arrays(seed: &mut u32) -> u32 {
    let mut words = [0u32; 32];
    words.fill_with(|| next(seed));
    let words = black_box(words);
    let bytes: [u8; 32] = core::array::from_fn(|n| (words[n] >> 24) as u8);
    let halves: [i16; 32] = core::array::from_fn(|n| words[n] as i16);
    let (bytes, halves) = (black_box(bytes), black_box(halves));

    let mut sums = [0u8; 32];
    let mut products = [0i16; 32];
    let mut mixed = [0u32; 32];
    for n in 0..32 {
        sums[n] = bytes[n].saturating_add(bytes[31 - n]).max(77);
        products[n] = halves[n].wrapping_mul(3).saturating_sub(halves[31 - n]);
        mixed[n] = (words[n] >> (words[31 - n] & 31)) ^ words[n].rotate_left(9);
    }
    let dot = (0..32).fold(0i32, |sum, n| {
        sum.wrapping_add(i32::from(halves[n]) * i32::from(products[n]))
    });
    let total: u32 = black_box(sums).iter().map(|&byte| u32::from(byte)).sum();
    let hash = mix(dot as u32, total);
    let hash = products.iter().fold(hash, |h, &value| mix(h, value as u32));
    mixed.iter().fold(hash, |h, &value| mix(h, value))
}

fn float_arrays(seed: &mut u32) -> u32 {
    // Finite numbers, some of them denormalized
    let mut x = [0f32; 16];
    let mut y = [0f32; 16];
    x.fill_with(|| f32::from_bits(next(seed) & 0xbfff_ffff));
    y.fill_with(|| next(seed) as i32 as f32 / 65536.0);
    let (x, y) = (black_box(x), black_box(y));
    let mut results = [0f32; 16];
    let mut integers = [0i32; 16];
    for n in 0..16 {
        results[n] = (x[n] * y[n] - x[n]) * 0.75 + if x[n] < y[n] { x[n] } else { y[n] };
        integers[n] = (y[n] * 3.0) as i32;
    }
    let hash = results.iter().fold(1, |h, value| mix(h, value.to_bits()));
    integers.iter().fold(hash, |h, &value| mix(h, value as u32))
}

fn sort(list: &mut [u32]) {
    let (Some(&pivot), true) = (list.first(), list.len() > 1) else {
        return;
    };
    let mut boundary = 0;
    for n in 1..list.len() {
        if list[n] < pivot {
            boundary += 1;
            list.swap(n, boundary);
        }
    }
    list.swap(0, boundary);
    let (low, high) = list.split_at_mut(boundary);
    sort(low);
    sort(&mut high[1..]);
}

fn ackermann(m: u32, n: u32) -> u32 {
    match (m, n) {
        (0, _) => n + 1,
        (_, 0) => ackermann(m - 1, 1),
        _ => ackermann(m - 1, ackermann(m, n - 1)),
    }
}

/// Counts up under a spin lock. The load and the store of `counter` are
/// separate, so a broken lock loses counts.
#[allow(dead_code)] // used by the guest only
pub fn locked_count(lock: &AtomicU32, counter: &AtomicU32, rounds: u32) {
    for _ in 0..rounds {
        while lock
            .compare_exchange_weak(0, 1, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {}
        counter.store(counter.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
        lock.store(0, Ordering::Release);
    }
}
