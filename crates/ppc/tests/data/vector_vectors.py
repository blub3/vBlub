#!/usr/bin/env python3
"""Generates vector_vectors.txt: results of AltiVec instructions.

An independent model of the AltiVec manual's rules on lists of elements, with
exact fractions for floating point. Usage: vector_vectors.py [cases per
instruction]

Each line holds, separated by "|": the instruction, vA, vB, vC and VSCR before
it, vD, VSCR and cr6 after it, in hexadecimal. The registers are v2, v3 and v4,
and the target v1. cr6 is 5 before the instruction.
"""
import math
import random
import struct
import sys
from fractions import Fraction

NJ, SAT = 0x10000, 1
NAMES = {8: "b", 16: "h", 32: "w"}
state = {}


def split(x, n, signed=False):
    """Elements of n bits, the first one first."""
    raw = x.to_bytes(16, "big")
    step = n // 8
    return [int.from_bytes(raw[k:k + step], "big", signed=signed) for k in range(0, 16, step)]


def join(elements, n):
    return int.from_bytes(b"".join((e % 2**n).to_bytes(n // 8, "big") for e in elements), "big")


def sat(x, n, signed):
    low, high = (-2**(n - 1), 2**(n - 1) - 1) if signed else (0, 2**n - 1)
    r = min(max(x, low), high)
    if r != x:
        state["sat"] = True
    return r


# ---- Floating point -------------------------------------------------------

INF, QUIET, SIGN = 0x7F800000, 0x00400000, 0x80000000


def nan(x):
    return x & 0x7FFFFFFF > INF


def flush(x):
    return x & SIGN if state["nj"] and x & INF == 0 else x


def value(x):
    """Fraction, or a float for infinity."""
    f = struct.unpack(">f", struct.pack(">I", x))[0]
    return f if math.isinf(f) else Fraction(f)


def encode(q, negative_zero=False):
    if isinstance(q, float):
        return INF | (SIGN if q < 0 else 0)
    if q == 0:
        return SIGN if negative_zero else 0
    sign, q = (SIGN if q < 0 else 0), abs(q)
    # The G4 looks for small results before it rounds them (both manuals, p. 7-14).
    if state["nj"] and q < Fraction(2) ** -126:
        return sign
    e = -126
    while q >= Fraction(2) ** (e + 1):
        e += 1
    n = round(q / Fraction(2) ** (e - 23))  # ties to even
    # A carry out of the fraction moves into the exponent by itself.
    r = n if n < 2**23 else (e + 126 << 23) + n
    return sign | min(r, INF)


def pick_nan(*operands):
    return next((x | QUIET for x in operands if nan(x)), None)


def fused(a, c, b):
    r = pick_nan(a, b, c)
    if r is not None:
        return r
    x, y, z = value(a), value(c), value(b)
    if 0 in (x, y) and (isinstance(x, float) or isinstance(y, float)):
        return INF | QUIET
    minus = (a ^ c) >> 31
    if isinstance(x, float) or isinstance(y, float):
        p = -math.inf if minus else math.inf
        return INF | QUIET if isinstance(z, float) and z != p else encode(p)
    if isinstance(z, float):
        return b
    return encode(x * y + z, minus and b >> 31 and x * y == 0 or False)


ONE = 0x3F800000


def negate(x):
    return x if nan(x) else x ^ SIGN


def fsub(a, b):
    b = negate(b)
    return pick_nan(a, b) or fused(a, ONE, b)


def nmsub(a, c, b):
    return negate(fused(a, c, negate(b)))


def extreme(sign):
    def f(a, b):
        r = pick_nan(a, b)
        if r is not None:
            return r
        key = lambda x: (value(x) * sign, -(x >> 31) * sign)
        return max(a, b, key=key)
    return f


def rounding(f):
    def g(x):
        if nan(x):
            return x | QUIET
        q = value(x)
        return x if isinstance(q, float) else encode(Fraction(f(q)), x >> 31)
    return g


def to_int(x, scale, signed):
    if nan(x):
        return 0
    q = value(x)
    if isinstance(q, float):
        return sat(2**80 if q > 0 else -2**80, 32, signed)
    return sat(math.trunc(q * 2**scale), 32, signed)


def bounds(a, b):
    if nan(a) or nan(b):
        return 0xC0000000
    a, b = value(a), value(b)
    return (0 if a <= b else 2**31) | (0 if a >= -b else 2**30)


def ordered(f):
    return lambda a, b: 0 if nan(a) or nan(b) or not f(value(a), value(b)) else -1


# ---- Instructions ---------------------------------------------------------

table = {}  # text -> (kind of operands, function of a, b, c)


def each(n, f, signed=False, kind="int"):
    """Applies f to the elements of all three operands."""
    def g(a, b, c):
        lists = [split(x, n, signed) for x in (a, b, c)]
        if kind == "float":
            lists = [[flush(x) for x in l] for l in lists]
        return join([f(*e) for e in zip(*lists)], n)
    return kind, g


def add(name, operands, entry):
    table[f"{name} {operands}"] = entry


AB = "1,2,3"
for n, l in NAMES.items():
    for signed, u in ((False, "u"), (True, "s")):
        add(f"vadd{u}{l}s", AB, each(n, lambda a, b, c, n=n, s=signed: sat(a + b, n, s), signed))
        add(f"vsub{u}{l}s", AB, each(n, lambda a, b, c, n=n, s=signed: sat(a - b, n, s), signed))
        add(f"vmax{u}{l}", AB, each(n, lambda a, b, c: max(a, b), signed))
        add(f"vmin{u}{l}", AB, each(n, lambda a, b, c: min(a, b), signed))
        add(f"vavg{u}{l}", AB, each(n, lambda a, b, c: math.ceil(Fraction(a + b, 2)), signed))
        for dot in ("", "."):
            add(f"vcmpgt{u}{l}{dot}", AB, each(n, lambda a, b, c: -(a > b), signed))
    add(f"vaddu{l}m", AB, each(n, lambda a, b, c: a + b))
    add(f"vsubu{l}m", AB, each(n, lambda a, b, c: a - b))
    for dot in ("", "."):
        add(f"vcmpequ{l}{dot}", AB, each(n, lambda a, b, c: -(a == b)))
    add(f"vrl{l}", AB, each(n, lambda a, b, c, n=n: (a * 2**(b % n)) + a // 2**(n - b % n)))
    add(f"vsl{l}", AB, each(n, lambda a, b, c, n=n: a * 2**(b % n)))
    add(f"vsr{l}", AB, each(n, lambda a, b, c, n=n: a // 2**(b % n)))
    add(f"vsra{l}", AB, each(n, lambda a, b, c, n=n: a // 2**(b % n), True))

    def merge(low, n=n):
        def g(a, b, c):
            a, b = split(a, n), split(b, n)
            k = len(a) // 2 * low
            return join([x for p in zip(a[k:], b[k:]) for x in p][:len(a)], n)
        return "int", g
    add(f"vmrgh{l}", AB, merge(0))
    add(f"vmrgl{l}", AB, merge(1))
    for k in range(128 // n):
        add(f"vsplt{l}", f"1,3,{k}",
            ("int", lambda a, b, c, k=k, n=n: join([split(b, n)[k]] * (128 // n), n)))
    for k in (-16, -1, 0, 7, 15):
        add(f"vspltis{l}", f"1,{k}", ("int", lambda a, b, c, k=k, n=n: join([k] * (128 // n), n)))

add("vaddcuw", AB, each(32, lambda a, b, c: a + b >> 32))
add("vsubcuw", AB, each(32, lambda a, b, c: int(a >= b)))
add("vand", AB, each(8, lambda a, b, c: a & b))
add("vandc", AB, each(8, lambda a, b, c: a & 255 - b))
add("vor", AB, each(8, lambda a, b, c: a | b))
add("vxor", AB, each(8, lambda a, b, c: a ^ b))
add("vnor", AB, each(8, lambda a, b, c: 255 - (a | b)))
add("vsel", "1,2,3,4", each(8, lambda a, b, c: a & 255 - c | b & c))

for n in (8, 16):
    for signed, u in ((False, "u"), (True, "s")):
        for odd, o in ((0, "e"), (1, "o")):
            def multiply(a, b, c, n=n, s=signed, odd=odd):
                pairs = zip(split(a, n, s)[odd::2], split(b, n, s)[odd::2])
                return join([x * y for x, y in pairs], 2 * n)
            add(f"vmul{o}{u}{NAMES[n]}", AB, ("int", multiply))


def sum_products(n, sa, sb, saturating):
    def g(a, b, c):
        a, b, c = split(a, n, sa), split(b, n, sb), split(c, 32, sa)
        k = 32 // n
        sums = [sum(x * y for x, y in zip(a[k * w:k * w + k], b[k * w:k * w + k])) + c[w]
                for w in range(4)]
        return join([sat(s, 32, sa) if saturating else s for s in sums], 32)
    return "int", g


ABC = "1,2,3,4"
add("vmsumubm", ABC, sum_products(8, False, False, False))
add("vmsummbm", ABC, sum_products(8, True, False, False))
add("vmsumuhm", ABC, sum_products(16, False, False, False))
add("vmsumuhs", ABC, sum_products(16, False, False, True))
add("vmsumshm", ABC, sum_products(16, True, True, False))
add("vmsumshs", ABC, sum_products(16, True, True, True))
add("vmhaddshs", ABC, each(16, lambda a, b, c: sat(a * b // 2**15 + c, 16, True), True))
add("vmhraddshs", ABC, each(16, lambda a, b, c: sat((a * b + 2**14) // 2**15 + c, 16, True), True))
add("vmladduhm", ABC, each(16, lambda a, b, c: a * b + c))


def sum_across(n, signed, words):
    def g(a, b, c):
        a, b, r = split(a, n, signed), split(b, 32, signed), [0] * 4
        for last in range(words - 1, 4, words):
            part = a[(last + 1 - words) * 32 // n:(last + 1) * 32 // n]
            r[last] = sat(sum(part) + b[last], 32, signed)
        return join(r, 32)
    return "int", g


add("vsum4ubs", AB, sum_across(8, False, 1))
add("vsum4sbs", AB, sum_across(8, True, 1))
add("vsum4shs", AB, sum_across(16, True, 1))
add("vsum2sws", AB, sum_across(32, True, 2))
add("vsumsws", AB, sum_across(32, True, 4))


def bytes_of(*vectors):
    return [x for v in vectors for x in split(v, 8)]


add("vperm", ABC, ("int", lambda a, b, c: join([bytes_of(a, b)[k % 32] for k in split(c, 8)], 8)))
for k in (0, 1, 7, 8, 15):
    add("vsldoi", f"1,2,3,{k}", ("int", lambda a, b, c, k=k: join(bytes_of(a, b)[k:k + 16], 8)))
add("vslo", AB, ("int", lambda a, b, c: join((bytes_of(a, 0))[b // 8 % 16:][:16], 8)))
add("vsro", AB, ("int", lambda a, b, c: join((bytes_of(0, a))[16 - b // 8 % 16:][:16], 8)))
add("vsl", AB, ("bits", lambda a, b, c: a * 2**(b % 8) % 2**128))
add("vsr", AB, ("bits", lambda a, b, c: a // 2**(b % 8)))


def pack(n, signed, limit):
    def g(a, b, c):
        both = split(a, 2 * n, signed) + split(b, 2 * n, signed)
        return join([x if limit is None else sat(x, n, limit) for x in both], n)
    return "int", g


for n, l in ((8, "h"), (16, "w")):
    add(f"vpku{l}um", AB, pack(n, False, None))
    add(f"vpku{l}us", AB, pack(n, False, False))
    add(f"vpks{l}us", AB, pack(n, True, False))
    add(f"vpks{l}ss", AB, pack(n, True, True))
    for low, h in ((0, "h"), (1, "l")):
        def unpack(a, b, c, n=n, low=low):
            elements = split(b, n, True)
            k = len(elements) // 2
            return join(elements[k * low:k * low + k], 2 * n)
        add(f"vupk{h}s{NAMES[n]}", "1,3", ("int", unpack))


def pack_pixel(p):
    x, r, g, b = p.to_bytes(4, "big")
    return x % 2 << 15 | r // 8 << 10 | g // 8 << 5 | b // 8


def unpack_pixel(p):
    return int.from_bytes(bytes([p // 2**15 * 255, p // 1024 % 32, p // 32 % 32, p % 32]), "big")


add("vpkpx", AB, ("int", lambda a, b, c: join([pack_pixel(p) for p in split(a, 32) + split(b, 32)], 16)))
add("vupkhpx", "1,3", ("int", lambda a, b, c: join([unpack_pixel(p) for p in split(b, 16)[:4]], 32)))
add("vupklpx", "1,3", ("int", lambda a, b, c: join([unpack_pixel(p) for p in split(b, 16)[4:]], 32)))


def floats(f):
    return each(32, f, kind="float")


add("vaddfp", AB, floats(lambda a, b, c: fused(a, ONE, b)))
add("vsubfp", AB, floats(lambda a, b, c: fsub(a, b)))
add("vmaddfp", "1,2,4,3", floats(lambda a, b, c: fused(a, c, b)))
add("vnmsubfp", "1,2,4,3", floats(lambda a, b, c: nmsub(a, c, b)))
add("vmaxfp", AB, floats(lambda a, b, c: extreme(1)(a, b)))
add("vminfp", AB, floats(lambda a, b, c: extreme(-1)(a, b)))
for name, f in dict(n=round, z=math.trunc, p=math.ceil, m=math.floor).items():
    add(f"vrfi{name}", "1,3", floats(lambda a, b, c, f=rounding(f): f(b)))
for dot in ("", "."):
    add(f"vcmpeqfp{dot}", AB, floats(lambda a, b, c: ordered(lambda x, y: x == y)(a, b)))
    add(f"vcmpgefp{dot}", AB, floats(lambda a, b, c: ordered(lambda x, y: x >= y)(a, b)))
    add(f"vcmpgtfp{dot}", AB, floats(lambda a, b, c: ordered(lambda x, y: x > y)(a, b)))
    add(f"vcmpbfp{dot}", AB, floats(lambda a, b, c: bounds(a, b)))
for k in (0, 5, 31):
    add("vcfux", f"1,3,{k}", each(32, lambda a, b, c, k=k: encode(Fraction(b, 2**k))))
    add("vcfsx", f"1,3,{k}", each(32, lambda a, b, c, k=k: encode(Fraction(b, 2**k)), True))
    add("vctuxs", f"1,3,{k}", floats(lambda a, b, c, k=k: to_int(b, k, False)))
    add("vctsxs", f"1,3,{k}", floats(lambda a, b, c, k=k: to_int(b, k, True)))

# ---- Operands -------------------------------------------------------------

EDGES = {8: [0, 1, 0x7F, 0x80, 0xFF], 16: [0, 1, 0x7FFF, 0x8000, 0xFFFF],
         32: [0, 1, 0x7FFFFFFF, 0x80000000, 0xFFFFFFFF]}
SPECIAL = [0, 1, 0x7FFFFF, 0x800000, ONE, 0x3F000000, 0x3FC00000, 0x40200000, 0x4F000000,
           0x4F800000, 0x4B000001, 0x7F7FFFFF, INF, 0x7F800001, 0x7FC12345]
rng = random.Random(7400)


def integers():
    n = rng.choice((8, 16, 32))
    return join([rng.choice(EDGES[n]) if rng.random() < 0.4 else rng.getrandbits(n)
                 for _ in range(128 // n)], n)


def single():
    choice = rng.random()
    if choice < 0.35:
        return rng.choice(SPECIAL) | rng.getrandbits(1) << 31
    # Numbers of similar size meet more often, and so do denormalized ones.
    exponent = rng.choice((rng.randrange(256), rng.randrange(120, 160), rng.randrange(4)))
    return rng.getrandbits(1) << 31 | exponent << 23 | rng.getrandbits(23)


def operands(kind):
    if kind == "float":
        a, b, c = (join([single() for _ in range(4)], 32) for _ in range(3))
    else:
        a, b, c = integers(), integers(), integers()
    if kind == "bits":  # the count must be the same in all bytes
        b = join([x & 0xF8 | b & 7 for x in split(b, 8)], 8)
    if rng.random() < 0.2:
        b = a  # so that whole comparisons are true
    return a, b, c


def main():
    count = int(sys.argv[1]) if len(sys.argv) > 1 else 8
    for text, (kind, f) in table.items():
        for _ in range(count):
            a, b, c = operands(kind)
            before = rng.choice((0, NJ, NJ | SAT))
            state.update(nj=bool(before & NJ), sat=False)
            r = f(a, b, c)
            after = before | (SAT if state["sat"] else 0)
            cr6 = 5
            if "." in text:
                cr6 = 2 * (r == 0) + 8 * (r == 2**128 - 1 and "bfp" not in text)
            print(f"{text}|{a:x}|{b:x}|{c:x}|{before:x}|{r:x}|{after:x}|{cr6:x}")


def limits():
    """Multiply-adds whose results are at the smallest normalized number."""
    rng = random.Random(7455)
    least = 0x00800000
    for text in ("vmaddfp 1,2,4,3", "vnmsubfp 1,2,4,3"):
        for n in range(60):
            lanes = []
            for _ in range(4):
                product, term = rng.choice((
                    ((least, ONE - rng.randrange(4)), 0),
                    ((least + rng.randrange(3), ONE - rng.randrange(4)), 0),
                    ((0x0C800000, 0x33800000 - rng.randrange(4)), 0),
                    ((rng.randrange(0x20000000), rng.randrange(0x20000000)), least + rng.randrange(2)),
                    ((least, 0x33000000 + rng.randrange(-2, 3)), least + rng.randrange(2)),
                    ((single(), single()), single())))
                lanes.append([x ^ rng.getrandbits(1) << 31 for x in (product[0], term, product[1])])
            a, b, c = (join(list(x), 32) for x in zip(*lanes))
            before = NJ if n % 4 else 0
            state.update(nj=bool(before), sat=False)
            print(f"{text}|{a:x}|{b:x}|{c:x}|{before:x}|{table[text][1](a, b, c):x}|{before:x}|5")


main()
limits()
