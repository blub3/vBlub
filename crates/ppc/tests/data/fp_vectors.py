#!/usr/bin/env python3
"""Generates fp_vectors.txt: floating-point results and FPSCR values.

An independent model of the PEM's rules, written with exact fractions instead
of the emulator's bit manipulation. Usage: fp_vectors.py [cases per instruction]

Each line holds: instruction, FPSCR before, frA, frB, frC, frD and FPSCR after,
in hexadecimal. frD starts as 0x4141414141414141, which stays if an enabled
exception keeps the instruction from writing it.

The last lines have the non-IEEE mode set. No source says how it works in
detail: these lines hold the rules that src/interpreter/floating_point.rs lists.
"""
import math
import random
import struct
import sys
from fractions import Fraction

UNTOUCHED = 0x4141414141414141
INF = 0x7FF0000000000000
NAN = 0x7FF8000000000000
SIGN = 1 << 63
# FPSCR bits by the PEM's numbering, bit 0 at the top
BIT = {name: 1 << (31 - n) for name, n in dict(
    FX=0, FEX=1, VX=2, OX=3, UX=4, ZX=5, XX=6, VXSNAN=7, VXISI=8, VXIDI=9, VXZDZ=10,
    VXIMZ=11, FR=13, FI=14, VXCVI=23, VE=24, OE=25, UE=26, ZE=27, XE=28, NI=29).items()}
INVALID = {"VXSNAN", "VXISI", "VXIDI", "VXZDZ", "VXIMZ", "VXCVI"}
FORMATS = {"d": (53, -1022, 1023, 1536), "s": (24, -126, 127, 192)}


def is_nan(x):
    return x & ~SIGN > INF


def is_snan(x):
    return is_nan(x) and not x >> 51 & 1


def is_inf(x):
    return x & ~SIGN == INF


def fraction(x):
    return Fraction(struct.unpack(">d", struct.pack(">Q", x))[0])


def bits(value, negative):
    """Bits of a fraction that is exactly a double."""
    f = float(abs(value))
    assert Fraction(f) == abs(value)
    return struct.unpack(">Q", struct.pack(">d", f))[0] | (SIGN if negative else 0)


def to_int(x, rn):
    return [round, math.trunc, math.ceil, math.floor][rn](x)


def log2_floor(x):
    e = x.numerator.bit_length() - x.denominator.bit_length()
    return e if Fraction(2) ** e <= x else e - 1


class Skip(Exception):
    """The PEM leaves this case undefined."""


def round_to(x, fmt, fpscr):
    """Returns result bits and the set of FPSCR names that apply."""
    precision, emin, emax, wrap = FORMATS[fmt]
    rn, names = fpscr & 3, set()
    e = log2_floor(abs(x))
    tiny = e < emin
    if tiny and fpscr & BIT["UE"]:
        x *= Fraction(2) ** wrap
        e += wrap
        if e < emin:
            raise Skip
    unit = Fraction(2) ** (max(e, emin) - precision + 1)
    n = to_int(x / unit, rn)
    result = n * unit
    if result != x:
        names |= {"FI", "XX"}
        if abs(result) > abs(x):
            names.add("FR")
    if tiny and (result != x or fpscr & BIT["UE"]):
        names.add("UX")
    if abs(result) >= Fraction(2) ** (emax + 1):
        names.add("OX")
        if fpscr & BIT["OE"]:
            result /= Fraction(2) ** wrap
            if abs(result) >= Fraction(2) ** (emax + 1):
                raise Skip
        else:
            names |= {"FI", "XX"}
            to_infinity = rn == 0 or rn == (3 if x < 0 else 2)
            # FR is undefined; the emulator says whether the magnitude grew.
            names -= {"FR"}
            if to_infinity:
                return INF | (SIGN if x < 0 else 0), names | {"FR"}
            result = (2 - Fraction(2) ** (1 - precision)) * Fraction(2) ** emax
    return bits(result, x < 0), names


def add(a, b, fpscr):
    """Sum of (sign, fraction or None for infinity) pairs."""
    (sa, x), (sb, y) = a, b
    if x is None and y is None:
        return a if sa == sb else "VXISI"
    if x is None or y is None:
        return a if x is None else b
    total = x + y
    if total:
        return total < 0, total
    return (sa if sa == sb else fpscr & 3 == 3), total


def pair(x):
    return x >> 63 == 1, None if is_inf(x) else fraction(x)


def compute(name, a, b, c, fpscr):
    """Exact result as a pair, NaN bits, or names of exceptions."""
    operands = {"fadd": (a, b), "fsub": (a, b), "fdiv": (a, b), "fmul": (a, c),
                "frsp": (b,)}.get(name, (a, b, c))
    nans = [x for x in operands if is_nan(x)]
    if nans:
        if name.startswith(("fm", "fn")) and len(operands) == 3:
            if not is_nan(a) and not is_nan(c) and (is_inf(a) or is_inf(c)) and 0 in (a << 1 & (1 << 64) - 1, c << 1 & (1 << 64) - 1):
                raise Skip
        nan = nans[0] | 1 << 51
        if name == "frsp":
            nan &= ~0x1FFFFFFF
        return nan, {"VXSNAN"} if any(map(is_snan, nans)) else set()
    if name == "frsp":
        return pair(b), set()
    if name in ("fadd", "fsub"):
        result = add(pair(a), pair(b ^ (SIGN if name == "fsub" else 0)), fpscr)
        return (NAN, {result}) if isinstance(result, str) else (result, set())
    if name == "fdiv":
        (sa, x), (sb, y) = pair(a), pair(b)
        sign = sa != sb
        if x is None:
            return (NAN, {"VXIDI"}) if y is None else ((sign, None), set())
        if y is None:
            return (sign, Fraction(0)), set()
        if y == 0:
            return (NAN, {"VXZDZ"}) if x == 0 else ((sign, None), {"ZX"})
        return (sign, x / y), set()
    (sa, x), (sc, z) = pair(a), pair(c)
    sign = sa != sc
    if x is None or z is None:
        if x == 0 or z == 0:
            return NAN, {"VXIMZ"}
        product = sign, None
    else:
        product = sign, x * z
    if name == "fmul":
        return product, set()
    result = add(product, pair(b ^ (SIGN if "sub" in name else 0)), fpscr)
    return (NAN, {result}) if isinstance(result, str) else (result, set())


def is_denormal(x, fmt):
    return not is_nan(x) and not is_inf(x) and 0 < abs(fraction(x)) < Fraction(2) ** FORMATS[fmt][1]


def class_of(x, fmt):
    if is_nan(x):
        return 0b10001
    negative = x >> 63
    if is_inf(x):
        return 0b01001 if negative else 0b00101
    value = abs(fraction(x))
    if value == 0:
        return 0b10010 if negative else 0b00010
    if value < Fraction(2) ** FORMATS[fmt][1]:
        return 0b11000 if negative else 0b10100
    return 0b01000 if negative else 0b00100


def update(fpscr, names, fprf):
    """FPSCR after an instruction. fprf None: the result was not written."""
    raised = 0
    for name in names - {"FR", "FI"}:
        raised |= BIT[name]
    if raised & ~fpscr:
        fpscr |= BIT["FX"]
    fpscr = (fpscr | raised) & ~(BIT["FR"] | BIT["FI"] | BIT["VX"] | BIT["FEX"])
    if fprf is not None:
        fpscr = fpscr & ~(0x1F << 12) | fprf << 12
        fpscr |= sum(BIT[name] for name in names & {"FR", "FI"})
    if any(fpscr & BIT[name] for name in INVALID):
        fpscr |= BIT["VX"]
    if any(fpscr & BIT[x] and fpscr & BIT[e]
           for x, e in (("VX", "VE"), ("OX", "OE"), ("UX", "UE"), ("ZX", "ZE"), ("XX", "XE"))):
        fpscr |= BIT["FEX"]
    return fpscr


def execute(instruction, fpscr, a, b, c):
    if instruction.startswith("fctiw"):
        old_class = fpscr >> 12 & 0x1F
        names, limit = set(), None
        if is_nan(b):
            limit, names = -(1 << 31), {"VXCVI"} | ({"VXSNAN"} if is_snan(b) else set())
        else:
            top = -(1 << 31) if b >> 63 else (1 << 31) - 1
            if is_inf(b):
                limit = top
            else:
                x = fraction(b)
                n = to_int(x, 1 if instruction == "fctiwz" else fpscr & 3)
                if -(1 << 31) <= n < 1 << 31:
                    if n != x:
                        names |= {"XX", "FI"} | ({"FR"} if abs(n) > abs(x) else set())
                else:
                    limit = top
            if limit is not None:
                names = {"VXCVI"}
        if limit is not None:
            if fpscr & BIT["VE"]:
                return UNTOUCHED, update(fpscr, names, None)
            n = limit
        return 0xFFF80000 << 32 | n & 0xFFFFFFFF, update(fpscr, names, old_class)

    single = instruction.endswith("s") or instruction == "frsp"
    fmt = "s" if single else "d"
    name = instruction[:-1] if instruction.endswith("s") else instruction
    value, names = compute(name, a, b, c, fpscr)
    if names & INVALID and fpscr & BIT["VE"] or "ZX" in names and fpscr & BIT["ZE"]:
        return UNTOUCHED, update(fpscr, names, None)
    if isinstance(value, tuple):
        sign, x = value
        if x is None:
            value = INF | (SIGN if sign else 0)
        elif x == 0:
            value = SIGN if sign else 0
        else:
            value, more = round_to(x, fmt, fpscr)
            names = names | more
        if name.startswith("fnm"):
            value ^= SIGN
        if fpscr & BIT["NI"] and is_denormal(value, fmt):
            value &= SIGN
    return value, update(fpscr, names, class_of(value, fmt))


def as_single(x):
    """The operand cut down to something single format can hold."""
    if is_nan(x) or is_inf(x) or x << 1 & (1 << 64) - 1 == 0:
        return x & ~0x1FFFFFFF if not is_nan(x) else x & ~0x1FFFFFFF | 1 << 29
    try:
        return round_to(fraction(x), "s", 1)[0]
    except Skip:
        return 0


def operand(rng, single, near=None):
    kind = rng.random()
    sign = rng.getrandbits(1) << 63
    # Fractions with long runs of zeros or ones reach the rounding edges.
    pattern = rng.choice([0, (1 << 52) - 1, 1, 1 << 51, 1 << 29, 1 << 28, rng.getrandbits(52),
                          rng.getrandbits(52), rng.getrandbits(23) << 29, rng.getrandbits(52)])
    if near is not None and kind < 0.4:
        x = near ^ sign ^ rng.choice([0, 1, 2, 1 << 29, 1 << 52, rng.getrandbits(8)])
    elif kind < 0.1:
        x = sign | rng.choice([0, INF, NAN, INF | 1 << 40, NAN | 0x123 << 32, 0x3FF0000000000000])
    else:
        exponents = [1023 + rng.randint(-60, 60), 1023 + rng.randint(-3, 3)]
        if single:
            exponents += [1023 + rng.randint(-150, -120), 1023 + rng.randint(120, 127)]
        else:
            exponents += [rng.randint(0, 60), rng.randint(1980, 2046), 1023 + rng.randint(-540, -480),
                          1023 + rng.randint(500, 530), 1023 + rng.randint(-150, 130)]
        x = sign | rng.choice(exponents) << 52 | pattern
    return as_single(x) if single else x


def main():
    count = int(sys.argv[1]) if len(sys.argv) > 1 else 100
    rng = random.Random(7447)
    base = ["fadd", "fsub", "fmul", "fdiv", "fmadd", "fmsub", "fnmadd", "fnmsub"]
    for instruction in [n + s for n in base for s in ("", "s")] + ["frsp", "fctiw", "fctiwz"]:
        done = 0
        while done < count:
            single = instruction.endswith("s")
            a = operand(rng, single)
            c = operand(rng, single)
            b = operand(rng, single, a)
            if instruction.startswith("fctiw") and rng.random() < 0.7:
                near = rng.choice([1 << 31, 1 << 31, (1 << 31) - 1, 5, 6, 1, 0])
                x = near + rng.choice([-1, -0.5, -0.25, 0, 0.25, 0.5, 1])
                b = struct.unpack(">Q", struct.pack(">d", x * rng.choice([1, -1])))[0]
            fpscr = rng.getrandbits(2)
            if rng.random() < 0.3:
                fpscr |= rng.getrandbits(5) << 3
            if rng.random() < 0.3:
                sticky = rng.choice(["XX", "OX", "UX", "ZX", "VXSNAN"])
                fpscr = update(fpscr | rng.getrandbits(5) << 12, {sticky}, None)
            try:
                result, after = execute(instruction, fpscr, a, b, c)
            except Skip:
                continue
            print(f"{instruction} {fpscr:08x} {a:016x} {b:016x} {c:016x} {result:016x} {after:08x}")
            done += 1


def small_operand(rng, single):
    """A number near the smallest normalized one, or near its square root."""
    limit = -126 if single else -1022
    exponent = rng.choice([limit, limit, limit // 2, 0]) + rng.randint(-4, 2)
    pattern = rng.choice([0, (1 << 52) - 1, 1 << 29, 1 << 28, rng.getrandbits(52), rng.getrandbits(23) << 29])
    if exponent < -1022:
        x = (1 << 52 | pattern) >> -1022 - exponent
    else:
        x = exponent + 1023 << 52 | pattern
    x |= rng.getrandbits(1) << 63
    return as_single(x) if single else x


def non_ieee():
    """Cases with FPSCR[NI], of which two thirds have a denormalized result in
    the IEEE mode, unless the exception for underflow is enabled."""
    rng = random.Random(7455)
    base = ["fadd", "fsub", "fmul", "fdiv", "fmadd", "fmsub", "fnmadd", "fnmsub"]
    for instruction in [n + s for n in base for s in ("", "s")] + ["frsp"]:
        single = instruction.endswith("s") or instruction == "frsp"
        done = 0
        while done < 60:
            a, b, c = (small_operand(rng, single and instruction != "frsp") for _ in range(3))
            if instruction == "frsp":
                b = rng.randint(1023 - 152, 1023 - 124) << 52 | b & (SIGN | (1 << 52) - 1)
            fpscr = BIT["NI"] | rng.getrandbits(2)
            if done % 6 == 5:
                fpscr |= rng.getrandbits(5) << 3
            try:
                ieee, _ = execute(instruction, fpscr & ~BIT["NI"], a, b, c)
                result, after = execute(instruction, fpscr, a, b, c)
            except Skip:
                continue
            if done % 3 and not fpscr & BIT["UE"] and not is_denormal(ieee, "s" if single else "d"):
                continue
            print(f"{instruction} {fpscr:08x} {a:016x} {b:016x} {c:016x} {result:016x} {after:08x}")
            done += 1


main()
non_ieee()
