//! Nobody may open a disk here, not even one made of a file. So the disk is an image,
//! and what the kernel would say of it is made up.

use super::*;
use crate::{
    Library,
    real_disks::{
        Computer, DiskEvent, Guard, OpenDisk, Patience, RealDiskState, Unusable, Wake, Watching,
        linux::{list_in, places_in, tests::Made, watch::Watch},
        udisks::{
            open_at,
            tests::{again, bus_at, dismissed, file_at, opened_again},
        },
    },
    settings::{Disk, Settings},
};
use std::{
    cell::RefCell,
    env, fs,
    io::{Read, Write},
    path::Path,
    process,
    sync::{Arc, mpsc},
    time::Duration,
};
use vblub_disk::{Access, Device, Qcow2, Raw};

const SIZE: u64 = 3 << 20;

fn stick() -> RealDisk {
    RealDisk {
        name: "sdb".into(),
        plugged_in: 7,
        device: (8, 16),
        model: "Old Disk".into(),
        serial: None,
        size: SIZE,
        bus: "USB",
        partitions: vec![],
        mounted: vec![],
    }
}

const RIGHT: Questions = Questions {
    device: |_| Ok(Some((8, 16))),
    size: |_| {
        Ok(Size {
            disk: SIZE,
            sector: 512,
            plugged_in: Some(7),
        })
    },
};

/// `lists` are the first and the second one.
fn open(
    lists: [Vec<RealDisk>; 2],
    open: impl FnOnce() -> io::Result<File>,
    questions: &Questions,
) -> Result<(File, String), String> {
    let lists = RefCell::new(lists.into_iter());
    let list = |_: Option<&str>| {
        let offered = lists.borrow_mut().next().unwrap();
        let refused = vec![];
        Ok(RealDisks { offered, refused })
    };
    let open = |path: &str| {
        assert_eq!(path, "/dev/sdb");
        open()
    };
    open_and_ask(&ChosenDisk::new(&stick()), list, open, questions)
}

fn any_file() -> io::Result<File> {
    File::open(env::current_exe()?)
}

#[test]
fn only_the_chosen_disk_is_opened() {
    let never = || panic!("nothing may be opened");
    let twin = RealDisk {
        name: "sdc".into(),
        ..stick()
    };
    let mounted = RealDisk {
        mounted: vec!["/media/me/Old".into()],
        ..stick()
    };
    for (first, why) in [
        (vec![], "is not there"),
        (vec![stick(), twin], "look the same"),
        (vec![mounted.clone()], "as /media/me/Old"),
    ] {
        let error = open([first, vec![]], never, &RIGHT).unwrap_err();
        assert!(error.contains(why), "{error}");
    }
    let cancelled = || Err(io::Error::other("nobody gave the password"));
    let error = open([vec![stick()], vec![]], cancelled, &RIGHT).unwrap_err();
    assert!(error.contains("gave the password"), "{error}");

    let again = RealDisk {
        plugged_in: 8,
        ..stick()
    };
    for (second, why) in [
        (vec![], "is not there"),
        (vec![again], "plugged in again"),
        (vec![mounted], "as /media/me/Old"),
    ] {
        let error = open([vec![stick()], second], any_file, &RIGHT).unwrap_err();
        assert!(error.contains(why), "{error}");
    }
    let both = || [vec![stick()], vec![stick()]];
    assert_eq!(open(both(), any_file, &RIGHT).unwrap().1, "sdb");
}

/// Whoever opened it could have sent anything.
#[test]
fn what_was_opened_has_to_be_the_disk() {
    let both = || [vec![stick()], vec![stick()]];
    let writable = || File::options().read(true).write(true).open("/dev/null");
    let error = open(both(), writable, &RIGHT).unwrap_err();
    assert!(error.contains("only opened for reading"), "{error}");

    let size = |disk, sector, plugged_in| Size {
        disk,
        sector,
        plugged_in: Some(plugged_in),
    };
    assert_eq!(
        (RIGHT.size)(&any_file().unwrap()).unwrap(),
        size(SIZE, 512, 7)
    );
    let wrong: [(Questions, &str); 6] = [
        (
            Questions {
                device: |_| Ok(None),
                ..RIGHT
            },
            "any more",
        ),
        (
            Questions {
                device: |_| Ok(Some((8, 17))),
                ..RIGHT
            },
            "any more",
        ),
        (
            Questions {
                size: |file| {
                    (RIGHT.size)(file).map(|size| Size {
                        plugged_in: Some(8),
                        ..size
                    })
                },
                ..RIGHT
            },
            "plugged in again",
        ),
        (
            Questions {
                size: |file| (RIGHT.size)(file).map(|size| Size { disk: 512, ..size }),
                ..RIGHT
            },
            "another size",
        ),
        (
            Questions {
                size: |file| {
                    (RIGHT.size)(file).map(|size| Size {
                        sector: 4096,
                        ..size
                    })
                },
                ..RIGHT
            },
            "another size",
        ),
        (
            Questions {
                size: |_| Err(io::Error::other("no")),
                ..RIGHT
            },
            "cannot ask",
        ),
    ];
    for (questions, why) in wrong {
        let error = open(both(), any_file, &questions).unwrap_err();
        assert!(error.contains(why), "{error}");
    }

    // The real questions: neither a file nor something else in `/dev` is a disk.
    for path in [env::current_exe().unwrap(), "/dev/null".into()] {
        let list = |_: Option<&str>| {
            Ok(RealDisks {
                offered: vec![stick()],
                refused: vec![],
            })
        };
        let error = open_with(&ChosenDisk::new(&stick()), list, |_| File::open(&path));
        assert!(error.unwrap_err().contains("any more"));
        assert!(system::size_of(&File::open(&path).unwrap()).is_err());
    }
}

/// Everything but the bus and what the kernel says of the open file
#[test]
fn a_disk_comes_over_the_bus() {
    let folder = env::temp_dir().join(format!("vblub-bus-{}", process::id()));
    fs::create_dir(&folder).unwrap();
    let folder = Folder(folder);
    let bus = folder.0.join("bus");
    let over_bus = |second: RealDisk, questions: &Questions| {
        let mut asked = vec![];
        let list = |opened: Option<&str>| {
            asked.push(opened.map(String::from));
            let disk = if opened.is_some() { &second } else { &stick() };
            Ok(RealDisks {
                offered: vec![disk.clone()],
                refused: vec![],
            })
        };
        let open = |path: &str| open_at(&bus, path, &Patience::default());
        let result = open_and_ask(&ChosenDisk::new(&stick()), list, open, questions);
        (result, asked)
    };
    let with_bus = |answers, second, questions| {
        let thread = bus_at(&bus, answers);
        let (result, asked) = over_bus(second, questions);
        let [question, _] = thread.join().unwrap();
        let question = String::from_utf8_lossy(&question);
        assert!(question.contains("/block_devices/sdb\0"));
        fs::remove_file(&bus).unwrap();
        (result, asked)
    };
    let first = || (file_at(0), 1);
    let alone = || vec![first(), (again("UDisks2.Error.Failed"), 0)];

    let (result, asked) = with_bus(alone(), stick(), &RIGHT);
    let (file, name) = result.unwrap();
    assert_eq!(name, "sdb");
    assert_eq!(asked, [None, Some("sdb".into())]);
    let expected = any_file().unwrap().metadata().unwrap();
    assert_eq!(file.metadata().unwrap().ino(), expected.ino());

    for (answers, why) in [
        (vec![(dismissed(), 0)], "gave the password"),
        (vec![first(), (opened_again(), 1)], "at the same time"),
        (vec![], "ended"),
    ] {
        let (result, asked) = with_bus(answers, stick(), &RIGHT);
        let error = result.unwrap_err();
        assert!(error.contains(why), "{error}");
        assert_eq!(asked, [None]);
    }
    // Somebody was faster than the password.
    let other = RealDisk {
        plugged_in: 8,
        ..stick()
    };
    let error = with_bus(alone(), other, &RIGHT).0.unwrap_err();
    assert!(error.contains("plugged in again"), "{error}");
    // The bus sent a file that is no disk.
    let no_disk = Questions {
        device: |_| Ok(None),
        ..RIGHT
    };
    let error = with_bus(alone(), stick(), &no_disk).0.unwrap_err();
    assert!(error.contains("any more"), "{error}");
    let error = over_bus(stick(), &RIGHT).0.unwrap_err();
    assert!(error.contains("D-Bus is not there"), "{error}");
}

/// A folder that goes away with this
struct Folder(std::path::PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn the_layer_takes_what_the_guest_writes() {
    let folder = env::temp_dir().join(format!("vblub-open-linux-{}", process::id()));
    fs::create_dir(&folder).unwrap();
    let folder = Folder(folder);
    let model: Vec<_> = (0..SIZE).map(|n| (n % 253) as u8).collect();
    let image = folder.0.join("disk.img");
    fs::write(&image, &model).unwrap();
    let both = [vec![stick()], vec![stick()]];
    let (file, _) = open(both, || File::open(&image), &RIGHT).unwrap();
    assert!((&file).write_all(&[0; 512]).is_err());

    let firmware = folder.0.join("firmware");
    fs::write(&firmware, "rom").unwrap();
    let library = Library::open(&folder.0.join("library")).unwrap();
    let chosen = ChosenDisk::new(&stick());
    let settings = Settings {
        real_disk: Some(chosen.clone()),
        ..Settings::for_tests(firmware.to_str().unwrap().into(), Disk::None)
    };
    let entry = library.create(&settings, 0).unwrap();
    let claim = library.claim(&entry).unwrap();
    let guest = || {
        let open = OpenDisk::with(&claim, &chosen, file.try_clone().unwrap()).unwrap();
        let layer = Qcow2::open(open.layer, Access::Write).unwrap();
        let device = Device::new(open.disk, open.size, 512).unwrap();
        let base = Raw::open(device, Access::Read).unwrap();
        layer.with_base(Box::new(base)).unwrap()
    };
    let contents = |mut disk: Qcow2| {
        let mut data = vec![];
        disk.read_to_end(&mut data).unwrap();
        data
    };
    let mut disk = guest();
    disk.write_all(b"changed").unwrap();
    disk.flush().unwrap();
    drop(disk);
    // A machine that is saved goes on with it, and the next start does not.
    fs::write(claim.state(), "saved").unwrap();
    assert!(contents(guest()).starts_with(b"changed"));
    fs::remove_file(claim.state()).unwrap();
    assert!(contents(guest()) == model);
    assert!(fs::read(&image).unwrap() == model);
}

/// A computer of made-up folders, on which every disk that opens is `/dev/null`
#[derive(Debug)]
struct MadeUp(std::path::PathBuf);

impl Computer for MadeUp {
    fn watch(&self, size: u64, _: &str) -> Result<Box<dyn Watching>, String> {
        let watch = Watch::with(&self.0, size, Duration::from_millis(1));
        Ok(Box::new(watch?))
    }

    fn open(
        &self,
        _: &Path,
        chosen: &ChosenDisk,
        _: Option<&str>,
        _: &Patience,
    ) -> Result<(File, String), String> {
        let list = |_: Option<&str>| list_in(&self.0, &[]);
        // Only the size and the numbers of the right one fit.
        let disk = list(None)?.only(chosen)?;
        let device: fn(&File) -> io::Result<Numbers> = match disk.device {
            (8, 16) => |_| Ok(Some((8, 16))),
            (8, 32) => |_| Ok(Some((8, 32))),
            _ => |_| Ok(None),
        };
        let size = |_: &File| {
            Ok(Size {
                disk: 1 << 20,
                sector: 512,
                plugged_in: None,
            })
        };
        let open = |_: &str| File::open("/dev/null");
        open_and_ask(chosen, list, open, &Questions { device, size })
    }

    fn places(&self, name: &str) -> Result<Vec<String>, String> {
        places_in(&self.0, name)
    }

    fn mounted(&self, _: &Path, chosen: &ChosenDisk) -> Result<Vec<String>, String> {
        Ok(list_in(&self.0, &[])?.only(chosen)?.mounted)
    }
}

/// The machine is not here; `running.rs` acts on what the guard says.
#[test]
fn a_disk_comes_back_under_another_name() {
    const PATIENCE: Duration = Duration::from_secs(60);
    let made = Made::new();
    made.usb('b');
    let chosen = ChosenDisk::new(&list_in(&made.0, &[]).unwrap().offered[0]);
    let computer = Arc::new(MadeUp(made.0.clone()));
    let mut guard = Guard::new(
        computer,
        Path::new("/"),
        &chosen,
        "Tiger",
        &Patience::default(),
    )
    .unwrap();
    assert_eq!(guard.held.as_ref().unwrap().1, "sdb");
    let (sender, news) = mpsc::channel();
    let for_watch = sender.clone();
    guard
        .watch
        .set_wake(Box::new(move || _ = for_watch.send(())));
    let wake = Wake::new(move || _ = sender.send(()));

    made.pull_out('b');
    news.recv_timeout(PATIENCE).unwrap();
    assert_eq!(guard.watch.take(), [DiskEvent::Gone]);
    guard.gone();
    assert_eq!(guard.news.state, RealDiskState::Missing);
    // The desktop is faster than this program. Linux mounts nothing before it is there.
    made.usb('c');
    made.mounts(&[("8:33", "/media/me/x", "/dev/sdc1")]);
    news.recv_timeout(PATIENCE).unwrap();
    assert!(guard.watch.take().contains(&DiskEvent::Came));
    guard.open_by_itself(wake.clone());
    let wait = |guard: &mut Guard| {
        loop {
            if let Some(opened) = guard.take_opened() {
                return opened;
            }
            news.recv_timeout(PATIENCE).unwrap();
        }
    };
    let places = "/media/me/x".to_string();
    assert_eq!(
        wait(&mut guard).unwrap_err(),
        Unusable::Mounted(places.clone())
    );
    guard.wait_for_unmounting(places, wake.clone());

    // Somebody unmounts it, and that is seen.
    made.mounts(&[]);
    while !guard.watch.take().contains(&DiskEvent::Unmounted) {
        news.recv_timeout(PATIENCE).unwrap();
    }
    guard.open_by_itself(wake);
    let (file, name) = wait(&mut guard).unwrap();
    assert_eq!(name, "sdc");
    guard.watch.protect(&name);
    guard.held = Some((file, name));
    assert_eq!(guard.places(), None);
}
