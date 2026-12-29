//! How long the PMU's commands and responses are.
//!
//! The numbers come from the tables in NetBSD's sys/arch/macppc/dev/pmu.c,
//! Copyright (c) 2006 Michael Lorenz. The older pm_direct.c beside it has the same,
//! Copyright (C) 1997 Takashi Hamada. THIRD-PARTY.md contains both licences.

/// Number of bytes, or `V` if a byte with the number comes first
pub type Length = i8;
pub const V: Length = -1;

/// Number of argument bytes of each command.
#[rustfmt::skip]
pub const ARGUMENTS: [Length; 256] = [
    V, V, V, V, V, V, V, V, V, V, V, V, V, V, V, V,
    1, 1, V, V, V, V, V, V, 0, 0, V, V, V, V, V, 0,
    V, 0, 2, 1, 1, V, V, V, 0, V, V, V, V, V, V, V,
    4, 20, V, 3, V, V, V, V, 0, 0, 2, 2, V, V, V, V,
    1, 1, V, V, V, V, V, V, 0, 0, V, V, 1, V, V, V,
    1, 0, 2, 2, V, 1, 3, 1, 0, 1, 0, 0, 0, V, V, V,
    2, V, V, V, V, V, V, V, 0, 0, 0, 0, 0, 0, V, V,
    1, 1, 1, V, V, V, V, V, 0, 0, V, V, V, V, 4, 4,
    4, V, 0, V, V, V, V, V, 0, V, V, V, V, V, V, V,
    1, 2, V, V, V, V, V, V, 0, 0, V, V, V, V, V, V,
    2, 2, 2, 4, V, 0, V, V, 1, 1, 3, 2, V, V, V, V,
    V, V, V, V, V, V, V, V, V, V, V, V, V, V, V, V,
    V, V, V, V, V, V, V, V, V, V, V, V, V, V, V, V,
    0, V, V, V, V, V, V, V, 1, 1, V, V, 0, 0, V, V,
    V, 4, 0, V, V, V, V, V, 3, V, 0, V, 0, V, V, 0,
    V, V, V, V, V, V, V, V, V, V, V, V, V, V, V, V,
];

/// Number of response bytes of each command.
#[rustfmt::skip]
pub const RESPONSE: [Length; 256] = [
    0, 0, 0, 0, 0, 0, 0, 0, V, V, V, V, V, V, V, V,
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, V, V, V, V, V, 0,
    0, 0, 0, 0, 0, 0, 0, 0, V, V, V, V, V, V, V, V,
    0, 0, 0, 0, 0, 0, 0, 0, 4, 20, V, 1, V, V, V, V,
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, V, V, V, V, V, V,
    0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 2, 2, V, V, V, V,
    0, 0, 0, 0, 0, 0, 0, 0, 3, 3, 2, 8, V, V, V, V,
    0, 0, 0, 0, 0, 0, 0, 0, V, V, V, V, V, V, 1, 1,
    0, 0, 0, 0, 0, 0, 0, 0, 5, V, V, V, V, V, V, V,
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, V, V, V, V, V, V,
    0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, V, V, V, V,
    0, 0, 0, 0, 0, 0, 0, 0, V, V, V, V, V, V, V, V,
    0, 0, 0, 0, 0, 0, 0, 0, V, V, V, V, V, V, V, V,
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, V, V, 1, V, V, V,
    0, 0, 1, 0, 0, 0, 0, 0, V, V, 1, V, V, V, V, 0,
    0, 0, 0, 0, 0, 0, 0, 0, V, V, V, V, V, V, V, V,
];
