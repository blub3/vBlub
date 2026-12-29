//! A real disk of this computer in the machine. It is only read: what the guest
//! writes goes into a layer over it.
//!
//! The manager opens both files and hands them over before the start. So this
//! process needs no right to open a disk, and does not know which one it is.

mod way;

pub use way::Way;

use crate::{control::Output, room::Room, saved::Image};
use std::{
    fs::File,
    io::{self, BufRead},
    sync::PoisonError,
};
use vblub_control::{
    Answer, ErrorKind, Line, Part, REAL_DISK, Request, RequestMessage, orders::HandedOver,
    parse_request, read_line,
};
use vblub_disk::{Access, BaseFormat, Device, Qcow2, Raw};

/// The last free place, after the disc drive
pub const PLACE: (usize, usize) = (1, 1);

pub struct RealDisk {
    /// Opened only for reading
    device: File,
    /// Takes the changes
    layer: File,
    /// In bytes. The sandbox does not let this process ask for it.
    size: u64,
}

impl RealDisk {
    /// Waits until the manager has handed over both files.
    pub fn receive(
        size: u64,
        input: &mut impl BufRead,
        files: &HandedOver,
        output: &Output,
    ) -> Result<Self, String> {
        let (mut device, mut layer) = (None, None);
        loop {
            let line = match read_line(input) {
                Ok(Line::Complete(line)) => line,
                Ok(Line::TooLong) => return Err("the line is too long".into()),
                Ok(Line::End) => return Err("nobody handed over the real disk".into()),
                Err(error) => return Err(format!("no real disk came: {error}")),
            };
            let RequestMessage { id, request, .. } = match parse_request(&line) {
                Ok(message) => message,
                Err(refusal) => {
                    output.write(&refusal);
                    continue;
                }
            };
            let Request::HandOver { part } = request else {
                let message = "the machine still waits for its real disk";
                output.answer(id, Answer::error(ErrorKind::NotNow, message));
                continue;
            };
            let mut files = files.lock().unwrap_or_else(PoisonError::into_inner);
            let file = files.pop_front();
            let file = file.ok_or("the open file did not come")?;
            match part {
                Part::RealDisk => device = Some(file),
                Part::RealDiskLayer => layer = Some(file),
            }
            output.answer(id, Answer::Done);
            (device, layer) = match (device, layer) {
                (Some(device), Some(layer)) => {
                    return Ok(Self {
                        device,
                        layer,
                        size,
                    });
                }
                others => others,
            };
        }
    }

    /// The disk as the guest sees it, what a saved machine has to find again, and the
    /// way to the disk. `waits` says whether each drive has its own thread, which can
    /// wait for a disk that is pulled out.
    pub fn open(self, waits: bool, room: &Room) -> io::Result<(Qcow2, [Image; 2], Way)> {
        const SECTOR: u32 = 512;
        // The sample is of now, because this computer could change the disk while the
        // machine runs.
        let way = Way::new(self.device.try_clone()?, self.size, waits)?;
        let device = Device::new(way.clone(), self.size, SECTOR)?;
        let layer = self.layer.try_clone()?;
        let layer = room.watch(layer, "the file with what changed on the real disk");
        let layer = Qcow2::open(layer, Access::Write)?;
        let base = layer.base();
        let is_ours =
            base.is_some_and(|base| base.name == REAL_DISK && base.format == BaseFormat::Raw);
        if !is_ours || layer.size() != self.size {
            return Err(io::Error::other("the changes belong to another disk"));
        }
        let disk = layer.with_base(Box::new(Raw::open(device, Access::Read)?))?;
        let image = |place, path: &str, file| Image {
            place,
            path: path.into(),
            file,
            number: None,
            known: None,
            below: None,
        };
        let images = [
            Image {
                known: Some((self.size, way.sample())),
                ..image("real-disk", "the real disk", self.device)
            },
            image(
                "real-disk-layer",
                "what changed on the real disk",
                self.layer,
            ),
        ];
        Ok((disk, images, way))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        env, fs,
        io::{Read, Seek, SeekFrom, Write},
        process,
    };
    use vblub_disk::{BaseName, DEVICE_CLUSTER_BITS};

    const SIZE: u64 = 200 << 10;

    #[test]
    fn the_guest_changes_only_the_layer() {
        let folder = env::temp_dir().join(format!("vblub-real-disk-{}", process::id()));
        fs::create_dir(&folder).unwrap();
        let [disk, layer] = ["disk", "layer"].map(|name| folder.join(name));
        let contents: Vec<_> = (0..SIZE).map(|n| (n % 251) as u8).collect();
        fs::write(&disk, &contents).unwrap();
        let create = |name: &str, format| {
            let name = BaseName::new(name, format);
            let base = Raw::open(File::open(&disk).unwrap(), Access::Read).unwrap();
            let mut options = File::options();
            let options = options.read(true).write(true).create(true).truncate(true);
            let file = options.open(&layer).unwrap();
            let bits = DEVICE_CLUSTER_BITS;
            Qcow2::create_linked(file, &name, Box::new(base), bits)
                .unwrap()
                .flush()
                .unwrap();
        };
        let open = |size| {
            let layer = File::options().read(true).write(true).open(&layer);
            let real_disk = RealDisk {
                device: File::open(&disk).unwrap(),
                layer: layer.unwrap(),
                size,
            };
            real_disk.open(true, &Room::new(true))
        };
        for (name, format) in [("disk", BaseFormat::Raw), (REAL_DISK, BaseFormat::Qcow2)] {
            create(name, format);
            assert!(open(SIZE).is_err());
        }
        create(REAL_DISK, BaseFormat::Raw);
        assert!(open(SIZE - 512).is_err());

        let (mut guest, images, _) = open(SIZE).unwrap();
        guest.seek(SeekFrom::Start(1000)).unwrap();
        guest.write_all(b"changed").unwrap();
        guest.flush().unwrap();
        drop(guest);
        let mut seen = vec![];
        open(SIZE).unwrap().0.read_to_end(&mut seen).unwrap();
        let mut expected = contents.clone();
        expected[1000..1007].copy_from_slice(b"changed");
        assert!(seen == expected);
        assert!(fs::read(&disk).unwrap() == contents);

        // Somebody else changes the disk.
        let known = images[0].known;
        assert_eq!(open(SIZE).unwrap().1[0].known, known);
        let mut contents = contents;
        contents[1024] ^= 1;
        fs::write(&disk, contents).unwrap();
        assert_ne!(open(SIZE).unwrap().1[0].known, known);
        fs::remove_dir_all(folder).unwrap();
    }
}
