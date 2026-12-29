use super::{
    Halt, Look,
    bytes::{half, word},
    finding::FindingKind,
};
use std::ops::Range;

/// More entries can only be in a damaged map.
const MAX_ENTRIES: u32 = 256;

pub struct Partition {
    pub name: String,
    pub place: Range<u64>,
    /// Whether the map says that it is HFS or HFS Plus, or there is no map
    pub is_apple: bool,
}

pub struct Partitions {
    pub volumes: Vec<Partition>,
    /// Bytes in the others that are in use
    pub system: u64,
}

/// Text of a fixed length that ends early at a zero
pub fn text(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|byte| *byte == 0);
    let bytes = &bytes[..end.unwrap_or(bytes.len())];
    let letter = |byte: &u8| {
        if byte.is_ascii_graphic() || *byte == b' ' {
            char::from(*byte)
        } else {
            char::REPLACEMENT_CHARACTER
        }
    };
    bytes.iter().map(letter).collect()
}

pub fn read(look: &mut Look) -> Result<Partitions, Halt> {
    let mut found = Partitions {
        volumes: vec![],
        system: 0,
    };
    let mut first = [0; 512];
    look.read(0, &mut first)?;
    let stated = u64::from(half(&first, 2));
    let mut unit = None;
    // CDs can have a map for their own blocks, or one for blocks of 512.
    for bytes in [512, stated] {
        let mut start = [0; 2];
        if (512..=4096).contains(&bytes) && unit.is_none() {
            look.read(bytes, &mut start)?;
            unit = (start == *b"PM").then_some(bytes);
        }
    }
    let Some(unit) = unit else {
        if first.starts_with(b"ER") {
            look.found(FindingKind::MapEntry, 512);
        }
        found.volumes.push(Partition {
            name: String::new(),
            place: 0..look.size,
            is_apple: true,
        });
        return Ok(found);
    };

    let mut entries = 1;
    let mut places: Vec<(Range<u64>, bool)> = vec![];
    let mut n = 1;
    while n <= entries {
        let at = u64::from(n) * unit;
        let mut entry = [0; 512];
        look.read(at, &mut entry)?;
        if n == 1 {
            entries = word(&entry, 4);
        }
        if !entry.starts_with(b"PM") || !(1..=MAX_ENTRIES).contains(&entries) {
            look.found(FindingKind::MapEntry, at);
            break;
        }
        n += 1;
        let start = u64::from(word(&entry, 8)) * unit;
        let place = start..start + u64::from(word(&entry, 12)) * unit;
        let kind = text(&entry[48..80]);
        if place.is_empty() || kind == "Apple_Free" {
            continue;
        }
        if place.end > look.size {
            look.found(FindingKind::PartitionBeyondEnd, at);
            continue;
        }
        let is_system = kind == "Apple_partition_map"
            || kind == "Apple_Patches"
            || kind == "Apple_Boot"
            || kind.starts_with("Apple_Driver")
            || kind.starts_with("Apple_FWDriver");
        // Drivers on Apple's CDs overlap each other.
        let overlaps = |(other, is_other_system): &(Range<u64>, bool)| {
            let both = place.start < other.end && other.start < place.end;
            both && !(is_system && *is_other_system)
        };
        if places.iter().any(overlaps) {
            look.found(FindingKind::PartitionsOverlap, at);
        }
        places.push((place.clone(), is_system));
        if is_system {
            found.system += place.end - place.start;
        } else {
            found.volumes.push(Partition {
                name: text(&entry[16..48]),
                place,
                is_apple: matches!(kind.as_str(), "Apple_HFS" | "Apple_HFSX"),
            });
        }
    }
    Ok(found)
}
