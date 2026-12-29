//! Writes what the guest plays to a WAV file.

use std::{
    fs::File,
    io::{self, Seek, SeekFrom, Write},
};
use vblub_machine::Speaker;

/// Frames per second in the file, whatever the guest uses: a file has only one
/// rate.
const RATE: u32 = 44100;
const FRAME_BYTES: u32 = 4;
const HEADER_BYTES: u32 = 44;
/// Sizes in the file have 32 bits, and count some bytes of the header.
const MAX_FRAMES: u32 = (u32::MAX - HEADER_BYTES) / FRAME_BYTES;

/// Frames follow each other without the pauses in which the guest plays nothing.
pub struct WavFile<F: Write + Seek + Send = File> {
    /// None after an error
    file: Option<F>,
    /// For messages
    path: String,
    frames: u32,
    /// How far the next frame of the file is behind the guest's last one, in
    /// parts of 1 / (`RATE` * the guest's rate) seconds
    behind: u32,
    /// How many frames the header knows
    announced: u32,
}

impl WavFile {
    /// Fails if the file exists: it could be anything.
    pub fn create(path: &str) -> Result<Self, String> {
        File::create_new(path)
            .and_then(|file| Self::new(file, path))
            .map_err(|error| format!("cannot write {path}: {error}"))
    }
}

impl<F: Write + Seek + Send> WavFile<F> {
    fn new(mut file: F, path: &str) -> io::Result<Self> {
        file.write_all(&header(0))?;
        Ok(Self {
            file: Some(file),
            path: path.into(),
            frames: 0,
            behind: 0,
            announced: 0,
        })
    }

    fn write(&mut self, frames: &[[i16; 2]], rate: u32) -> io::Result<()> {
        let Some(file) = &mut self.file else {
            return Ok(());
        };
        let mut bytes = vec![];
        for frame in frames {
            // Each frame is there until the next.
            self.behind += RATE;
            while self.behind >= rate {
                self.behind -= rate;
                bytes.extend(frame.map(i16::to_le_bytes).as_flattened());
            }
        }
        self.frames += bytes.len() as u32 / FRAME_BYTES;
        if self.frames > MAX_FRAMES {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        file.write_all(&bytes)?;
        // The program can end at any time, and then the file should be usable.
        if self.frames - self.announced >= RATE / 4 {
            self.announce()?;
        }
        Ok(())
    }

    /// Brings the sizes in the header up to date.
    fn announce(&mut self) -> io::Result<()> {
        if let Some(file) = &mut self.file {
            file.seek(SeekFrom::Start(0))?;
            file.write_all(&header(self.frames))?;
            file.seek(SeekFrom::End(0))?;
            file.flush()?;
            self.announced = self.frames;
        }
        Ok(())
    }
}

fn header(frames: u32) -> [u8; HEADER_BYTES as usize] {
    let bytes = frames * FRAME_BYTES;
    let mut header = [0; HEADER_BYTES as usize];
    let parts: [&[u8]; 13] = [
        b"RIFF",
        &(HEADER_BYTES - 8 + bytes).to_le_bytes(),
        b"WAVE",
        b"fmt ",
        &16u32.to_le_bytes(),
        // Plain samples
        &1u16.to_le_bytes(),
        // Channels
        &2u16.to_le_bytes(),
        &RATE.to_le_bytes(),
        &(RATE * FRAME_BYTES).to_le_bytes(),
        &(FRAME_BYTES as u16).to_le_bytes(),
        // Bits per sample
        &16u16.to_le_bytes(),
        b"data",
        &bytes.to_le_bytes(),
    ];
    header.copy_from_slice(&parts.concat());
    header
}

impl<F: Write + Seek + Send> Speaker for WavFile<F> {
    /// The machine runs on without the file if that fails.
    fn play(&mut self, frames: &[[i16; 2]], rate: u32) {
        if let Err(error) = self.write(frames, rate) {
            eprintln!("[cannot write more sound to {}: {error}]", self.path);
            self.file = None;
        }
    }
}

impl<F: Write + Seek + Send> Drop for WavFile<F> {
    fn drop(&mut self) {
        // Nobody could do anything about an error now.
        _ = self.announce();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Cursor,
        sync::{Arc, Mutex},
    };

    /// Contents that stay after the file is dropped. Full at some size
    #[derive(Clone)]
    struct Disk(Arc<Mutex<Cursor<Vec<u8>>>>, u64);

    impl Disk {
        fn new(size: u64) -> Self {
            Self(Arc::default(), size)
        }

        fn number(&self, at: usize) -> u32 {
            let file = self.0.lock().unwrap();
            u32::from_le_bytes(*file.get_ref()[at..].first_chunk().unwrap())
        }

        fn samples(&self) -> Vec<[i16; 2]> {
            let file = self.0.lock().unwrap();
            let (frames, rest) = file.get_ref()[44..].as_chunks::<4>();
            assert!(rest.is_empty());
            let frames = frames.iter();
            let frame =
                |&[a, b, c, d]: &[u8; 4]| [i16::from_le_bytes([a, b]), i16::from_le_bytes([c, d])];
            frames.map(frame).collect()
        }
    }

    impl Write for Disk {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            let mut file = self.0.lock().unwrap();
            if file.position() + data.len() as u64 > self.1 {
                return Err(io::ErrorKind::StorageFull.into());
            }
            file.write(data)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Seek for Disk {
        fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
            self.0.lock().unwrap().seek(to)
        }
    }

    #[test]
    fn sound_is_written() {
        let disk = Disk::new(1000);
        let mut file = WavFile::new(disk.clone(), "test").unwrap();
        file.play(&[[1, -1], [2, -2]], RATE);
        file.play(&[[3, -3], [4, -4]], RATE / 2);
        drop(file);
        let expected = [1, 2, 3, 3, 4, 4].map(|n| [n, -n]);
        assert_eq!(disk.samples(), expected);
        assert_eq!([4, 24, 40].map(|at| disk.number(at)), [36 + 24, RATE, 24]);
    }

    #[test]
    fn other_rates_keep_their_speed() {
        for rate in [29400, 17640, 14700, 11025, 8820, 7350] {
            let disk = Disk::new(1 << 20);
            let mut file = WavFile::new(disk.clone(), "test").unwrap();
            for _ in 0..rate {
                file.play(&[[0; 2]], rate);
            }
            assert_eq!(disk.samples().len(), RATE as usize, "{rate}");
            // The header may be a quarter of a second behind until the end.
            assert!(disk.number(40) >= RATE * 3);
            drop(file);
            assert_eq!(disk.number(40), RATE * 4);
        }
    }

    #[test]
    fn full_disks_end_the_file() {
        let disk = Disk::new(44 + 8);
        let mut file = WavFile::new(disk.clone(), "test").unwrap();
        for n in 1..5 {
            file.play(&[[n; 2]], RATE);
        }
        assert_eq!(disk.samples(), [[1; 2], [2; 2]]);
    }
}
