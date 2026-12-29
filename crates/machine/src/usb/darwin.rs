//! Which mouse driver of Mac OS X runs, as far as the pointer has to know it.
//!
//! The drivers disagree about absolute pointers, and never tell the device who they
//! are. No description of a pointer means the same to all of them. But the kernel
//! has its version as a text in RAM.

use crate::dbdma::Memory;

/// How a system understands an absolute pointer
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MouseDriver {
    /// The outer 7.5 % of the range, on each side, are beyond the screen: late
    /// versions of Mac OS X 10.4, and 10.5. Unknown systems get the same.
    #[default]
    WithEdges,
    /// The screen takes the whole range.
    Whole,
    /// So it does in 10.2 and 10.3, which also take the pointer for a pen. Without a
    /// word about it, that is one far from the screen, whose buttons do not count.
    WholeForPens,
}

/// The first versions of Darwin with these drivers, the newest one first.
///
/// 8.0 (Mac OS X 10.4.0) and 9.0 (10.5.0) are certain. The drivers between began to
/// leave out the edges after IOHIDFamily-172.8, of September 2005, and not later than
/// 185.11, of August 2006. That it was 8.8 (10.4.8) follows only from these dates.
const DRIVERS: [([u32; 2], MouseDriver); 3] = [
    ([8, 8], MouseDriver::WithEdges),
    ([8, 0], MouseDriver::Whole),
    ([6, 0], MouseDriver::WholeForPens),
];
/// Mac OS X that runs on a Power Mac G4
const VERSIONS: std::ops::RangeInclusive<u32> = 6..=9;

/// What the kernel says about itself begins with this and its version.
const NAME: &[u8] = b"Darwin Kernel Version ";
/// How far to look for the running kernel, which lies at the start of RAM. The
/// lowest text is its own: each kernel overwrites the one that ran before a restart,
/// because it goes to the same place, and files and pages with such texts are higher.
const KERNEL_BYTES: u32 = 16 << 20;
const PIECE: usize = 64 << 10;
/// Enough for the name, two numbers and what separates them
const TEXT: usize = NAME.len() + 8;

/// Looks for the kernel that is about to use the pointer.
pub fn mouse_driver(memory: &Memory) -> MouseDriver {
    let mut bytes = vec![0; PIECE + TEXT];
    for start in (0..KERNEL_BYTES.min(memory.bytes)).step_by(PIECE) {
        // The pieces overlap, so that no text is between them.
        let length = bytes.len().min((memory.bytes - start) as usize);
        let bytes = &mut bytes[..length];
        if memory.read(start, bytes).is_none() {
            break;
        }
        if let Some(version) = find_version(bytes) {
            let mut drivers = DRIVERS.iter();
            let driver = drivers.find(|(first, _)| version >= *first);
            return driver.map_or_else(MouseDriver::default, |(_, driver)| *driver);
        }
    }
    MouseDriver::default()
}

/// Most groups of bytes have not even the first letter, which is quick to see.
fn find_version(bytes: &[u8]) -> Option<[u32; 2]> {
    const GROUP: usize = 32;
    let starts = &bytes[..bytes.len().saturating_sub(TEXT - 1)];
    let groups = starts.chunks(GROUP).enumerate();
    let mut groups = groups.filter(|(_, group)| {
        let found = group.iter().map(|byte| u8::from(*byte == NAME[0]));
        found.fold(0, |all, one| all | one) != 0
    });
    groups.find_map(|(n, group)| {
        let bytes = &bytes[n * GROUP..][..group.len() + TEXT - 1];
        bytes.windows(TEXT).find_map(version)
    })
}

/// The first two numbers, if they make sense
fn version(text: &[u8]) -> Option<[u32; 2]> {
    let text = text.strip_prefix(NAME)?;
    let mut parts = text.split(|byte| !byte.is_ascii_digit());
    let mut number = || str::from_utf8(parts.next()?).ok()?.parse().ok();
    let numbers = [number()?, number()?];
    // Otherwise the second one could go on beyond the end.
    parts.next()?;
    VERSIONS.contains(&numbers[0]).then_some(numbers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vblub_ppc::Ram;

    const BYTES: u32 = 256 << 10;

    fn driver_with(texts: &[(u32, &str)]) -> MouseDriver {
        let ram = Ram::new(BYTES as usize);
        for (address, text) in texts {
            ram.load(*address, text.as_bytes()).unwrap();
        }
        mouse_driver(&Memory {
            ram: &ram,
            bytes: BYTES,
        })
    }

    #[test]
    fn versions_are_told_apart() {
        use MouseDriver::*;
        for (version, expected) in [
            ("6.0: Sat", WholeForPens),
            ("6.8: Wed", WholeForPens),
            ("7.9.0: Wed", WholeForPens),
            ("8.0.0: Sat", Whole),
            ("8.7.0: Fri", Whole),
            ("8.8.0: Fri", WithEdges),
            ("8.11.0: Wed", WithEdges),
            ("9.0.0: Tue", WithEdges),
        ] {
            let text = format!("Darwin Kernel Version {version}      ");
            // Also over the end of a piece, and at the end of RAM
            for address in [0, 0xfff0, 0x1_0001, BYTES - text.len() as u32] {
                let found = driver_with(&[(address, &text)]);
                assert_eq!(found, expected, "{text} at {address:#x}");
            }
        }
        assert_eq!(driver_with(&[]), WithEdges);
    }

    /// Older kernels in files and memory are above the one that runs. What is no
    /// version does not end the search.
    #[test]
    fn the_lowest_version_counts() {
        const OTHER: &str = "Darwin Kernel Version 9.0.0: Tue";
        for nonsense in [
            "%d.%d.%d ",
            "?",
            "9",
            "8.",
            "42.1.0: ",
            "0.0.0: ",
            "99999999999",
        ] {
            let nonsense = format!("Darwin Kernel Version {nonsense}");
            let mut texts = vec![
                (5, nonsense.as_str()),
                (0x300, "Darwin Kernel Version 8.0.0: Sat"),
                (0x500, OTHER),
                (0x2_0000, OTHER),
            ];
            assert_eq!(driver_with(&texts), MouseDriver::Whole, "{nonsense}");
            texts.truncate(1);
            assert_eq!(driver_with(&texts), MouseDriver::WithEdges, "{nonsense}");
        }
    }
}
