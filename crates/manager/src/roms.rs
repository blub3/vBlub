//! Finds the ROMs of the graphics cards that machines can have. The contents
//! decide, not the names.

use crate::Graphics;
use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};
use vblub_control::files;

/// Of the files in the folder that somebody chose. Whoever takes a whole drive
/// does not wait forever.
const MAX_FILES: usize = 20_000;
/// Folders below that one
const MAX_DEPTH: usize = 3;
/// Where a library has its machines
const OF_LIBRARY: [&str; 2] = ["machines", "trash"];
/// As large as `vblub` takes them
const SIZES: std::ops::RangeInclusive<u64> = 2048..=16 << 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CardRom {
    pub path: String,
    pub card: Graphics,
}

/// The card that a ROM belongs to. None if it is not the ROM of a known card, or
/// not one for Macs: that has a program in Open Firmware's language (PCI Local Bus
/// Specification 2.2, section 6.3.1).
pub fn card_of(rom: &Path) -> Option<Graphics> {
    // Links are fine: the person has put them there.
    let mut file = files::open_file(rom, File::options().read(true)).ok()?;
    let size = file.metadata().ok()?.len();
    if !size.is_power_of_two() || !SIZES.contains(&size) {
        return None;
    }
    let mut start = [0; 0x1a];
    file.read_exact(&mut start).ok()?;
    if !start.starts_with(&[0x55, 0xaa]) {
        return None;
    }
    let data = u16::from_le_bytes([start[0x18], start[0x19]]);
    file.seek(SeekFrom::Start(data.into())).ok()?;
    let mut card = [0; 0x15];
    file.read_exact(&mut card).ok()?;
    const OPEN_FIRMWARE: u8 = 1;
    match card.first_chunk()? {
        _ if card[0x14] != OPEN_FIRMWARE => None,
        b"PCIR\x02\x10\x44\x4e" => Some(Graphics::Radeon9700),
        b"PCIR\x02\x10\x66\x49" => Some(Graphics::Radeon9000),
        _ => None,
    }
}

/// Those in a folder and the folders in it. The nearest ones come first.
pub fn find_roms(folder: &Path) -> Vec<CardRom> {
    let mut found = Vec::new();
    let mut folders = vec![folder.to_path_buf()];
    let mut left = MAX_FILES;
    for _ in 0..=MAX_DEPTH {
        let mut below = Vec::new();
        for folder in folders {
            let entries = fs::read_dir(&folder).into_iter().flatten().flatten();
            let mut paths: Vec<PathBuf> = entries.take(left).map(|entry| entry.path()).collect();
            left -= paths.len();
            paths.sort();
            let is_library = folder.join("library.lock").symlink_metadata().is_ok();
            for path in paths {
                // Machines are none of the person's ROMs. One from elsewhere can have links,
                // and on Windows, a look at where they lead can send a password to another
                // computer.
                if is_library && OF_LIBRARY.iter().any(|own| path.ends_with(own)) {
                    continue;
                }
                // Links could lead in a circle, so only those to files count.
                if path.symlink_metadata().is_ok_and(|data| data.is_dir()) {
                    below.push(path);
                } else if let (Some(card), Some(path)) = (card_of(&path), path.to_str()) {
                    let path = path.into();
                    found.push(CardRom { path, card });
                }
            }
        }
        folders = below;
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rom(device: [u8; 2], kind: u8) -> Vec<u8> {
        let mut rom = vec![0; 4096];
        rom[..2].copy_from_slice(&[0x55, 0xaa]);
        rom[0x18] = 0x40;
        rom[0x40..0x46].copy_from_slice(b"PCIR\x02\x10");
        rom[0x46..0x48].copy_from_slice(&device);
        rom[0x54] = kind;
        rom
    }

    #[test]
    fn contents_decide() {
        let folder = std::env::temp_dir().join(format!("vblub-roms-{}", std::process::id()));
        let deep = folder.join("a/b/c");
        fs::create_dir_all(deep.join("d")).unwrap();
        let write = |name: &str, contents: &[u8]| fs::write(folder.join(name), contents).unwrap();
        write("teapot.txt", &rom([0x44, 0x4e], 1));
        write("a/9000", &rom([0x66, 0x49], 1));
        write("a/b/c/last", &rom([0x44, 0x4e], 1));
        write("a/b/c/d/too-deep", &rom([0x44, 0x4e], 1));
        // For a PC, of another card, cut off, and none at all
        write("pc.rom", &rom([0x44, 0x4e], 0));
        write("9800.rom", &rom([0x48, 0x4e], 1));
        write("cut.rom", &rom([0x44, 0x4e], 1)[..3000]);
        write("Radeon 9700.rom", &[0; 4096]);
        let mut wild = rom([0x44, 0x4e], 1);
        wild[0x18..0x1a].copy_from_slice(&[0xff, 0xff]);
        write("wild.rom", &wild);
        // Of a library, only what is not in its machines
        for name in ["machines/mac", "trash/mac", "roms"] {
            fs::create_dir_all(folder.join("vblub").join(name)).unwrap();
        }
        write("vblub/library.lock", b"");
        write("vblub/machines/mac/card", &rom([0x44, 0x4e], 1));
        write("vblub/trash/mac/card", &rom([0x44, 0x4e], 1));
        write("vblub/roms/card", &rom([0x44, 0x4e], 1));
        let expected = [
            ("teapot.txt", Graphics::Radeon9700),
            ("a/9000", Graphics::Radeon9000),
            ("vblub/roms/card", Graphics::Radeon9700),
            ("a/b/c/last", Graphics::Radeon9700),
        ];
        let expected = expected.map(|(name, card)| CardRom {
            path: folder
                .join(name.split('/').collect::<PathBuf>())
                .to_str()
                .unwrap()
                .into(),
            card,
        });
        let found = find_roms(&folder);
        _ = fs::remove_dir_all(&folder);
        assert_eq!(found, expected);
        assert_eq!(find_roms(&folder), []);
    }
}
