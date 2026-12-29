"""Icons for the programs, made of the PNG files in the folder "assets"."""

import struct
import zlib
from pathlib import Path

ASSETS = Path(__file__).resolve().parent.parent / "assets"


def picture(size):
    """The logo, or a simpler drawing for the smallest size, where nothing of it would be left"""
    name = "icon" if size == 16 else "logo"
    return (ASSETS / f"{name}-{size}.png").read_bytes()


def pixels(file):
    """The bytes of a PNG file with RGBA and 8 bits, as all of these are"""
    place, packed = 8, b""
    while place < len(file):
        length, kind = struct.unpack_from(">I4s", file, place)
        data = file[place + 8:place + 8 + length]
        place += length + 12
        if kind == b"IHDR":
            width, _, *rest = struct.unpack(">IIBBBBB", data)
            assert rest == [8, 6, 0, 0, 0]
        elif kind == b"IDAT":
            packed += data
    packed = zlib.decompress(packed)
    size = 4 * width
    above, result = bytes(size), b""
    for start in range(0, len(packed), size + 1):
        kind, line = packed[start], bytearray(packed[start + 1:start + 1 + size])
        for x in range(size):
            left, corner = (line[x - 4], above[x - 4]) if x >= 4 else (0, 0)
            up = above[x]
            near = min([left, up, corner], key=lambda value: abs(left + up - corner - value))
            line[x] = (line[x] + [0, left, up, (left + up) // 2, near][kind]) % 256
        above = line
        result += line
    return result


def macos():
    """An ICNS file. Those for twice the resolution have types of their own."""
    parts = []
    # macOS shows noise for PNG files in the types for 16 and 32 pixels. These older
    # ones have the colours one after the other, and then the transparency.
    for size, colours, mask in [(16, b"is32", b"s8mk"), (32, b"il32", b"l8mk")]:
        data = pixels(picture(size))
        packed = b""
        for colour in range(3):
            plane = data[colour::4]
            # Each part begins with its length, less one.
            packed += b"".join(b"\x7f" + plane[at:at + 128] for at in range(0, len(plane), 128))
        parts += [(colours, packed), (mask, data[3::4])]
    parts += [
        (kind, picture(size)) for kind, size in [
            (b"ic11", 32), (b"ic12", 64), (b"ic07", 128), (b"ic13", 256), (b"ic08", 256), (b"ic14", 512), (b"ic09", 512),
        ]
    ]
    file = b"".join(kind + struct.pack(">I", len(data) + 8) + data for kind, data in parts)
    return b"icns" + struct.pack(">I", len(file) + 8) + file


def windows():
    """A compiled resource file (.res) with one icon. The linker takes it, so that
    this needs no resource compiler."""
    ICON, GROUP = 3, 14
    ENGLISH = 0x409

    def resource(kind, number, data, language=ENGLISH):
        header = struct.pack("<IIHHHHIHHII", len(data), 32, 0xFFFF, kind, 0xFFFF, number, 0, 0, language, 0, 0)
        return header + data + bytes(-len(data) % 4)

    sizes = [16, 32, 48, 64, 256]
    # An empty one shows that this is the format of 32 bits.
    file = resource(0, 0, b"", 0)
    group = struct.pack("<HHH", 0, 1, len(sizes))
    for number, size in enumerate(sizes, 1):
        data = picture(size)
        file += resource(ICON, number, data)
        # 0 stands for 256.
        group += struct.pack("<BBBBHHIH", size % 256, size % 256, 0, 0, 1, 32, len(data), number)
    return file + resource(GROUP, 1, group)


def linux():
    """Files for the menu, by their names. The window has the same name."""
    name = "io.github.blub3.vblub"
    entry = f"""[Desktop Entry]
Type=Application
Name=vBlub
Comment=Emulator for Power Macs with a G4
Exec=vblub-app
Icon={name}
StartupWMClass={name}
Categories=System;Emulator;
"""
    return {f"menu/{name}.desktop": entry.encode(), f"menu/{name}.png": picture(256)}
