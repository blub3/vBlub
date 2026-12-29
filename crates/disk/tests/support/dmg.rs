//! Makes images in Apple's format. Tests of other crates include this file, too,
//! so it uses the standard library alone.

fn base64(bytes: &[u8]) -> String {
    const LETTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::new();
    for (n, three) in bytes.chunks(3).enumerate() {
        if n % 12 == 0 {
            text += "\n\t\t\t\t";
        }
        let mut all = [0; 4];
        all[1..=three.len()].copy_from_slice(three);
        let bits = u32::from_be_bytes(all);
        for place in 0..4 {
            let letter = LETTERS[(bits >> (18 - 6 * place) & 63) as usize];
            text.push(if place > three.len() {
                '='
            } else {
                letter.into()
            });
        }
    }
    text
}

/// One block: its kind, its first sector and their number, and the place in the
/// file and the length there
pub fn entry(kind: u32, place: [usize; 4]) -> Vec<u8> {
    let mut entry = [kind.to_be_bytes(), [0; 4]].concat();
    entry.extend(
        place
            .iter()
            .flat_map(|number| (*number as u64).to_be_bytes()),
    );
    entry
}

/// The blocks of one partition
pub fn table(first: usize, sectors: usize, entries: &[Vec<u8>], checksum: u32) -> Vec<u8> {
    let mut table = [&b"mish"[..], &1u32.to_be_bytes()].concat();
    for number in [first, sectors, 0] {
        table.extend((number as u64).to_be_bytes());
    }
    table.resize(64, 0);
    table.extend([2u32, 32].map(u32::to_be_bytes).concat());
    table.extend(checksum.to_be_bytes());
    table.resize(200, 0);
    table.extend((entries.len() as u32).to_be_bytes());
    table.extend(entries.concat());
    table
}

/// The file with everything that comes behind the blocks
pub fn finish(file: &[u8], tables: &[Vec<u8>], sectors: usize) -> Vec<u8> {
    let mut text = String::from("<plist><dict><key>resource-fork</key><dict><key>blkx</key>\n");
    text += "<array>";
    for table in tables {
        text += "<dict><key>Data</key><data>";
        text += &base64(table);
        text += "</data><key>Name</key><string>a &lt;data&gt;</string></dict>";
    }
    text += "</array><key>plst</key><array><dict><key>Data</key>";
    text += "<data>AAAA</data></dict></array></dict></dict></plist>";
    let mut trailer = vec![0; 512];
    trailer[..4].copy_from_slice(b"koly");
    for (at, value) in [(4, 4u32), (8, 512), (56, 1), (60, 1)] {
        trailer[at..at + 4].copy_from_slice(&value.to_be_bytes());
    }
    let list = file.len();
    for (at, value) in [(32, list), (216, list), (224, text.len()), (492, sectors)] {
        trailer[at..at + 8].copy_from_slice(&(value as u64).to_be_bytes());
    }
    [file, text.as_bytes(), &trailer].concat()
}

/// A disk with `data` and then sectors that Apple's program would not copy.
/// `checksum` is the CRC-32 of the data.
pub fn small(data: &[u8], empty: usize, checksum: u32) -> Vec<u8> {
    let sectors = data.len() / 512;
    let entries = [
        entry(1, [0, sectors, 0, data.len()]),
        entry(2, [sectors, empty, data.len(), 0]),
        entry(0xffff_ffff, [sectors + empty, 0, data.len(), 0]),
    ];
    let all = sectors + empty;
    finish(data, &[table(0, all, &entries, checksum)], all)
}
