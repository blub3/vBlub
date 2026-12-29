//! The machine's screen in a file that the machine's process maps into its memory.
//!
//! The file always has the same size. It starts with numbers of 32 bits,
//! little-endian like the pixels:
//!
//! | Offset | Contents |
//! |---|---|
//! | 0 | `vBPi` |
//! | 4 | version of this layout, 1 |
//! | 8 | counter: odd while the machine draws, and different after it |
//! | 12 | format of the pixels, 1: blue, green, red, nothing |
//! | 16 | width in pixels, 0 if the screen is off |
//! | 20 | height |
//! | 24 | bytes from one row to the next |
//! | 28 | offset of the first pixel |
//!
//! Whoever reads compares the counter before and after, and starts again if it
//! changed. There is no lock, because a process could die while it holds it.
//!
//! The machine's process may be under the control of its guest, so nothing that
//! it does to the file may harm the reader. If somebody makes a file shorter,
//! macOS and Linux stop each process that uses the missing part of a mapping.
//! There, the file is read like any other: the system then copies from the same
//! memory that the mapping shows. Windows does not promise that
//! (`CreateFileMapping`: a mapped file and `ReadFile` "are not necessarily
//! coherent"), but refuses to make a mapped file shorter (`SetEndOfFile`), so the
//! reader has a mapping there.

// Memory that another process changes is only accessible with unsafe code. All
// accesses are atomic and stay inside of the mapping.
#![allow(unsafe_code)]

use crate::files::open_plain;
use memmap2::MmapRaw;
use std::{
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
    process,
    sync::atomic::{AtomicU32, Ordering, fence},
};

const MAGIC: u32 = u32::from_le_bytes(*b"vBPi");
const VERSION: u32 = 1;
const FORMAT_BGRX: u32 = 1;
/// Pixels start on a page of their own.
const FIRST_PIXEL: usize = 4096;
/// Bytes for pixels: as many as the graphics card has
const PIXEL_BYTES: usize = 16 << 20;
const FILE_BYTES: usize = FIRST_PIXEL + PIXEL_BYTES;

// Places in the header, in numbers of 32 bits
const COUNTER: usize = 2;
const WIDTH: usize = 4;
const HEIGHT: usize = 5;
const ROW_BYTES: usize = 6;
const PIXELS_AT: usize = 7;

/// How often to look whether the machine has stopped drawing
const ATTEMPTS: u32 = 100;
/// How often to copy a picture that changes meanwhile. The window waits for
/// this, and the machine could do it on purpose.
const COPIES: u32 = 4;

struct Mapping(MmapRaw);

impl Mapping {
    /// The file must be `FILE_BYTES` long. As long as it is mapped, nobody may
    /// make it shorter: this process would be stopped when it uses the rest.
    fn new(file: &File) -> io::Result<Self> {
        if file.metadata()?.len() != FILE_BYTES as u64 {
            return Err(io::Error::other("the shared picture has a wrong size"));
        }
        let mapping = MmapRaw::map_raw(file)?;
        if mapping.len() != FILE_BYTES {
            return Err(io::Error::other("the shared picture changed its size"));
        }
        Ok(Self(mapping))
    }

    fn numbers(&self) -> &[AtomicU32] {
        // SAFETY: the mapping starts at a page, has this length, can be read and
        // written, and lives as long as `self`. The other process and this one
        // only access it with atomic operations.
        unsafe { std::slice::from_raw_parts(self.0.as_mut_ptr().cast(), FILE_BYTES / 4) }
    }
}

/// The side of the machine. The file goes away with this.
pub struct PictureWriter {
    mapping: Mapping,
    path: PathBuf,
}

impl PictureWriter {
    /// Creates a new file in the folder.
    pub fn new(folder: &Path) -> io::Result<Self> {
        let mut options = OpenOptions::new();
        // Never an existing file, nor one that a link leads to
        options.read(true).write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let id = process::id();
        let mut last_error = None;
        // An earlier process with the same number may have left a file.
        for n in 0..100 {
            let path = folder.join(format!("vblub-{id}-{n}.picture"));
            let file = match options.open(&path) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    last_error = Some(error);
                    continue;
                }
                Err(error) => return Err(error),
            };
            let mapping = file
                .set_len(FILE_BYTES as u64)
                .and_then(|()| Mapping::new(&file));
            let mapping = mapping.inspect_err(|_| _ = fs::remove_file(&path))?;
            let numbers = mapping.numbers();
            for (place, value) in [
                (0, MAGIC),
                (1, VERSION),
                (3, FORMAT_BGRX),
                (PIXELS_AT, FIRST_PIXEL as u32),
            ] {
                numbers[place].store(value.to_le(), Ordering::Release);
            }
            return Ok(Self { mapping, path });
        }
        Err(last_error.unwrap_or_else(|| io::Error::other("no free name")))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Shows a picture with red, green and blue in the lower 24 bits of each
    /// pixel. Without pixels, the screen is off. Pictures that do not fit are
    /// shown as if it were off.
    pub fn show(&mut self, width: usize, pixels: &[u32]) {
        let height = pixels.len().checked_div(width).unwrap_or(0);
        let fits = height > 0 && size_of_val(pixels) <= PIXEL_BYTES;
        let (width, height) = if fits { (width, height) } else { (0, 0) };
        let numbers = self.mapping.numbers();
        let count = u32::from_le(numbers[COUNTER].load(Ordering::Relaxed));
        let set = |place: usize, value: u32, order| numbers[place].store(value.to_le(), order);

        set(COUNTER, count.wrapping_add(1), Ordering::Relaxed);
        // The odd number comes before everything that follows.
        fence(Ordering::Release);
        set(WIDTH, width as u32, Ordering::Relaxed);
        set(HEIGHT, height as u32, Ordering::Relaxed);
        set(ROW_BYTES, 4 * width as u32, Ordering::Relaxed);
        let target = &numbers[FIRST_PIXEL / 4..];
        for (target, pixel) in target.iter().zip(&pixels[..width * height]) {
            target.store(pixel.to_le(), Ordering::Relaxed);
        }
        set(COUNTER, count.wrapping_add(2), Ordering::Release);
    }
}

impl Drop for PictureWriter {
    fn drop(&mut self) {
        // Windows refuses this while the manager still uses the file. It owns
        // the folder and removes that.
        _ = fs::remove_file(&self.path);
    }
}

/// How the reader gets to the bytes of the file
#[cfg(unix)]
struct Source(File);

#[cfg(unix)]
impl Source {
    fn open(path: &Path) -> io::Result<Self> {
        // The path comes from the machine's process.
        let file = open_plain(path, OpenOptions::new().read(true))?;
        if file.metadata()?.len() != FILE_BYTES as u64 {
            return Err(io::Error::other("the shared picture has a wrong size"));
        }
        Ok(Self(file))
    }

    /// Fails if the file has become shorter.
    fn copy(&self, from: usize, to: &mut [u8]) -> io::Result<()> {
        std::os::unix::fs::FileExt::read_exact_at(&self.0, to, from as u64)
    }
}

#[cfg(not(unix))]
struct Source(Mapping);

#[cfg(not(unix))]
impl Source {
    fn open(path: &Path) -> io::Result<Self> {
        let file = open_plain(path, OpenOptions::new().read(true).write(true))?;
        Mapping::new(&file).map(Self)
    }

    /// Both have to be multiples of 4, and inside of the file.
    fn copy(&self, from: usize, to: &mut [u8]) -> io::Result<()> {
        let numbers = &self.0.numbers()[from / 4..][..to.len() / 4];
        for (to, number) in to.as_chunks_mut().0.iter_mut().zip(numbers) {
            *to = number.load(Ordering::Relaxed).to_ne_bytes();
        }
        Ok(())
    }
}

/// The side of the manager
pub struct PictureReader {
    source: Source,
    /// The counter of the last picture that was read
    last: Option<u32>,
    /// A copy of the rows, with what is between them
    rows: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SharedPicture {
    /// 0 if the screen is off
    pub width: usize,
    pub height: usize,
    /// Row by row from the top left; red, green and blue in the lower 24 bits
    pub pixels: Vec<u32>,
}

/// Where a picture goes that is read, for example into the memory of a graphics
/// card
pub trait PictureTarget {
    /// A picture of this size follows, 0 if the screen is off.
    fn begin(&mut self, width: usize, height: usize);

    /// One row after the other from the top; red, green and blue in the lower 24
    /// bits. The others can be anything.
    fn row(&mut self, pixels: impl ExactSizeIterator<Item = u32>);
}

impl PictureTarget for SharedPicture {
    fn begin(&mut self, width: usize, height: usize) {
        self.pixels.clear();
        (self.width, self.height) = (width, height);
    }

    fn row(&mut self, pixels: impl ExactSizeIterator<Item = u32>) {
        self.pixels.extend(pixels);
    }
}

/// Where the pixels are in the file
struct Pixels {
    width: usize,
    height: usize,
    row_bytes: usize,
    first: usize,
}

impl Pixels {
    /// None if the screen is off, or if the numbers make no sense: they come from
    /// another process.
    fn find(header: &Header) -> Option<Self> {
        let [width, height, row_bytes, first] =
            [WIDTH, HEIGHT, ROW_BYTES, PIXELS_AT].map(|place| header[place] as usize);
        let end = row_bytes.checked_mul(height)?.checked_add(first)?;
        let is_there = width > 0
            && height > 0
            && end <= FILE_BYTES
            && width.checked_mul(4)? <= row_bytes
            && row_bytes.is_multiple_of(4)
            && first.is_multiple_of(4);
        is_there.then_some(Self {
            width,
            height,
            row_bytes,
            first,
        })
    }
}

type Header = [u32; 8];

fn read_header(source: &Source) -> io::Result<Header> {
    let mut bytes = [0; size_of::<Header>()];
    source.copy(0, &mut bytes)?;
    let mut header = Header::default();
    for (number, bytes) in header.iter_mut().zip(bytes.as_chunks().0) {
        *number = u32::from_le_bytes(*bytes);
    }
    Ok(header)
}

impl PictureReader {
    pub fn open(path: &Path) -> io::Result<Self> {
        let source = Source::open(path)?;
        let header = read_header(&source)?;
        if [header[0], header[1], header[3]] != [MAGIC, VERSION, FORMAT_BGRX] {
            return Err(io::Error::other("not a shared picture of this version"));
        }
        Ok(Self {
            source,
            last: None,
            rows: vec![],
        })
    }

    /// Gives a new picture to `picture`, which is always complete. Returns false
    /// and leaves `picture` alone if there is no new one, if the machine never
    /// stopped drawing, or if the file has become too short. The next call tries
    /// again.
    pub fn read(&mut self, picture: &mut impl PictureTarget) -> bool {
        self.try_read(picture).unwrap_or(false)
    }

    fn try_read(&mut self, picture: &mut impl PictureTarget) -> io::Result<bool> {
        let mut copies = 0;
        for _ in 0..ATTEMPTS {
            let header = read_header(&self.source)?;
            // What is copied later was also read later.
            fence(Ordering::Acquire);
            let count = header[COUNTER];
            if self.last == Some(count) {
                return Ok(false);
            }
            if !count.is_multiple_of(2) {
                std::thread::yield_now();
                continue;
            }
            let pixels = Pixels::find(&header);
            if let Some(pixels) = &pixels {
                if copies == COPIES {
                    return Ok(false);
                }
                copies += 1;
                self.rows.resize(pixels.row_bytes * pixels.height, 0);
                self.source.copy(pixels.first, &mut self.rows)?;
            }
            // Why the same counter means that no pixel is from another picture:
            // the machine makes it odd before the first pixel changes, and even
            // after the last one. If the copy has a newer pixel, the odd number
            // was there before the pixel was read, so this second look finds it or
            // a later one. If it had an older pixel, the first look could not have
            // found the even number that came after the newer one.
            //
            // For this, both sides need their order. The machine has a fence after
            // the odd number, and releases the even one. Here, the system copies,
            // on this thread and before the call returns; it is one call after the
            // other, and the fences keep the processor from reading ahead.
            fence(Ordering::Acquire);
            if read_header(&self.source)?[COUNTER] != count {
                continue;
            }
            self.last = Some(count);
            let Some(pixels) = pixels else {
                picture.begin(0, 0);
                return Ok(true);
            };
            picture.begin(pixels.width, pixels.height);
            for row in self.rows.chunks_exact(pixels.row_bytes) {
                let row = row.as_chunks().0[..pixels.width].iter();
                picture.row(row.map(|bytes| u32::from_le_bytes(*bytes)));
            }
            return Ok(true);
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        env,
        sync::atomic::{AtomicBool, AtomicU32},
    };

    /// A folder that goes away with this
    struct Folder(PathBuf);

    impl Folder {
        fn new() -> Self {
            static COUNT: AtomicU32 = AtomicU32::new(0);
            let count = COUNT.fetch_add(1, Ordering::Relaxed);
            let name = format!("vblub-picture-test-{}-{count}", process::id());
            let path = env::temp_dir().join(name);
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn pictures_reach_the_other_side() {
        let folder = Folder::new();
        let mut writer = PictureWriter::new(&folder.0).unwrap();
        let mut reader = PictureReader::open(writer.path()).unwrap();
        let mut picture = SharedPicture::default();
        assert!(reader.read(&mut picture));
        assert_eq!(picture, SharedPicture::default());
        assert!(!reader.read(&mut picture));

        writer.show(3, &[1, 2, 3, 4, 5, 0xff_ffff]);
        assert!(reader.read(&mut picture) && !reader.read(&mut picture));
        assert_eq!((picture.width, picture.height), (3, 2));
        assert_eq!(picture.pixels, [1, 2, 3, 4, 5, 0xff_ffff]);
        // The largest one that the Radeon's monitor offers
        let large: Vec<_> = (0..1920 * 1200).collect();
        writer.show(1920, &large);
        assert!(reader.read(&mut picture));
        assert_eq!((picture.width, picture.height), (1920, 1200));
        assert!(picture.pixels == large);
        // Off, and too large
        for (width, pixels) in [(0, vec![]), (1, vec![0; PIXEL_BYTES / 4 + 1])] {
            writer.show(3, &[1; 6]);
            writer.show(width, &pixels);
            assert!(reader.read(&mut picture));
            assert_eq!(picture, SharedPicture::default());
        }

        // Two at once have different files, which go away.
        let other = PictureWriter::new(&folder.0).unwrap();
        assert_ne!(other.path(), writer.path());
        drop((other, writer, reader));
        assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 0);
    }

    /// The machine never stops drawing until the reader has seen enough.
    #[test]
    fn readers_never_see_a_mixture() {
        // Small ones often change during a copy, large ones always.
        for (rows, wanted) in [(100, 500), (700, 50)] {
            let folder = Folder::new();
            let mut writer = PictureWriter::new(&folder.0).unwrap();
            let mut reader = PictureReader::open(writer.path()).unwrap();
            let finished = AtomicBool::new(false);
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    let mut pixels = vec![];
                    for n in 1.. {
                        if finished.load(Ordering::Relaxed) {
                            break;
                        }
                        let width = n as usize % 600 + 1;
                        pixels.clear();
                        pixels.resize(width * rows, n);
                        writer.show(width, &pixels);
                        // Without any rest, a quiet computer never gets to read one.
                        let rest = match rows {
                            100 if n % 8 == 0 => 100,
                            100 => continue,
                            _ => n as u64 % 2000,
                        };
                        std::thread::sleep(std::time::Duration::from_micros(rest));
                    }
                });
                let mut picture = SharedPicture::default();
                let (mut last, mut seen) = (0, 0);
                while seen < wanted {
                    if !reader.read(&mut picture) || picture.width == 0 {
                        // Whatever was there is still complete.
                        assert!(picture.pixels.iter().all(|pixel| *pixel == last));
                        continue;
                    }
                    let n = picture.pixels[0];
                    let is_good = n > last
                        && (picture.width, picture.height) == (n as usize % 600 + 1, rows)
                        && picture.pixels.iter().all(|pixel| *pixel == n);
                    if !is_good {
                        finished.store(true, Ordering::Relaxed);
                        panic!("{n} after {last}, or a mixture");
                    }
                    (last, seen) = (n, seen + 1);
                }
                finished.store(true, Ordering::Relaxed);
            });
        }
    }

    /// Whatever the machine's process does to the file, the last picture stays.
    #[test]
    #[cfg(unix)]
    fn shorter_files_do_no_harm() {
        let folder = Folder::new();
        let mut writer = PictureWriter::new(&folder.0).unwrap();
        let mut reader = PictureReader::open(writer.path()).unwrap();
        let mut picture = SharedPicture::default();
        writer.show(3, &[1; 6]);
        assert!(reader.read(&mut picture));
        let before = picture.clone();
        writer.show(3, &[2; 6]);

        // From here on, the writer must not touch its mapping.
        let file = OpenOptions::new().write(true).open(writer.path()).unwrap();
        for bytes in [FIRST_PIXEL + 23, FIRST_PIXEL, 32, 31, 8, 0] {
            file.set_len(bytes as u64).unwrap();
            assert!(!reader.read(&mut picture), "{bytes}");
            assert_eq!(picture, before);
            assert!(PictureReader::open(writer.path()).is_err());
        }
        // Longer again, but empty
        file.set_len(FILE_BYTES as u64).unwrap();
        assert!(reader.read(&mut picture));
        assert_eq!(picture, SharedPicture::default());
    }

    #[test]
    #[cfg(unix)]
    fn only_files_are_opened() {
        let folder = Folder::new();
        let pipe = folder.0.join("pipe");
        let result = process::Command::new("mkfifo").arg(&pipe).status();
        assert!(result.unwrap().success());
        assert!(PictureReader::open(&pipe).is_err());
        assert!(PictureReader::open(&folder.0).is_err());
    }

    #[test]
    fn made_up_headers_do_no_harm() {
        let folder = Folder::new();
        let writer = PictureWriter::new(&folder.0).unwrap();
        let numbers = writer.mapping.numbers();
        let mut picture = SharedPicture::default();
        let values = [0, 1, 4, 4096, FILE_BYTES as u32, 1 << 31, u32::MAX];
        for width in values {
            for height in values {
                for row in values {
                    for first in values {
                        for (place, value) in [
                            (WIDTH, width),
                            (HEIGHT, height),
                            (ROW_BYTES, row),
                            (PIXELS_AT, first),
                        ] {
                            numbers[place].store(value, Ordering::Relaxed);
                        }
                        let mut reader = PictureReader::open(writer.path()).unwrap();
                        assert!(reader.read(&mut picture));
                        assert_eq!(picture.pixels.len(), picture.width * picture.height);
                    }
                }
            }
        }
        // It never gets even.
        numbers[COUNTER].store(1, Ordering::Relaxed);
        let mut reader = PictureReader::open(writer.path()).unwrap();
        let before = picture.clone();
        assert!(!reader.read(&mut picture));
        assert_eq!(picture, before);

        let path = folder.0.join("other");
        fs::write(&path, "short").unwrap();
        assert!(PictureReader::open(&path).is_err());
        fs::write(&path, vec![0; FILE_BYTES]).unwrap();
        assert!(PictureReader::open(&path).is_err());
    }
}
