//! Writes pictures as PNG files, without compressing them (PNG specification,
//! third edition; RFC 1950 and 1951).

pub fn encode(width: u32, height: u32, pixels: &[[u8; 4]]) -> Vec<u8> {
    let mut lines = Vec::new();
    for line in pixels.chunks(width.max(1) as usize) {
        // No filter
        lines.push(0);
        lines.extend(line.as_flattened());
    }

    let mut data = vec![0x78, 0x01];
    let mut blocks = lines.chunks(0xffff).peekable();
    while let Some(block) = blocks.next() {
        let length = block.len() as u16;
        data.push(u8::from(blocks.peek().is_none()));
        data.extend(length.to_le_bytes());
        data.extend((!length).to_le_bytes());
        data.extend(block);
    }
    data.extend(adler32(&lines).to_be_bytes());

    let mut header = [width.to_be_bytes(), height.to_be_bytes()].concat();
    // 8 bits each for red, green, blue and alpha
    header.extend([8, 6, 0, 0, 0]);
    let mut file = b"\x89PNG\r\n\x1a\n".to_vec();
    for (kind, contents) in [(b"IHDR", &header), (b"IDAT", &data), (b"IEND", &vec![])] {
        file.extend((contents.len() as u32).to_be_bytes());
        let start = file.len();
        file.extend(kind);
        file.extend(contents);
        file.extend(crc32(&file[start..]).to_be_bytes());
    }
    file
}

pub fn adler32(bytes: &[u8]) -> u32 {
    let (a, b) = bytes.iter().fold((1, 0), |(a, b), &byte| {
        let a = (a + u32::from(byte)) % 65_521;
        (a, (b + a) % 65_521)
    });
    b << 16 | a
}

pub fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0, |crc, &byte| {
        (0..8).fold(crc ^ u32::from(byte), |crc, _| {
            crc >> 1 ^ if crc & 1 != 0 { 0xedb8_8320 } else { 0 }
        })
    })
}
