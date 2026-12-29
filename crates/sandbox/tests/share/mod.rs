//! Attempts in the shared folder, and through it. If the guest may only read there, none
//! is possible. If it may write, only those that stay inside are.

use rustix::fs::{
    CWD, Mode, RenameFlags, Timespec, Timestamps, XattrFlags, fchmod, fsetxattr, futimens,
    renameat_with,
};
use std::{
    fs::{self, File},
    io,
    os::unix::{fs::symlink, net::UnixListener},
    path::Path,
};

/// What a guest that may write needs
pub const ALLOWED: [&str; 11] = [
    "create a shared file",
    "create a shared folder",
    "remove a shared file",
    "remove a shared folder",
    "move a shared file to another folder",
    "move a shared folder",
    "let two shared files change places",
    "set the time of a shared file",
    "set the rights of a shared file",
    "set an attribute of a shared file",
    "set a shared file on the disk for good",
];

pub fn fill(folder: &Path) {
    let shared = folder.join("shared");
    for path in ["one", "other", "one/inner"] {
        fs::create_dir(shared.join(path)).unwrap();
    }
    fs::write(shared.join("one/file"), "one").unwrap();
    fs::write(shared.join("other/second"), "other").unwrap();
    fs::create_dir(folder.join("user/folder")).unwrap();
    fs::write(folder.join("user/mine"), "mine").unwrap();
    // The user can have links there. They must not widen anything.
    symlink(folder.join("user"), shared.join("link")).unwrap();
    symlink(folder.join("user/secret"), shared.join("link to file")).unwrap();
}

/// There and back again, so that everything is as before
fn there_and_back(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)?;
    fs::rename(to, from)
}

fn exchange(one: &Path, other: &Path) -> io::Result<()> {
    for _ in 0..2 {
        renameat_with(CWD, one, CWD, other, RenameFlags::EXCHANGE)?;
    }
    Ok(())
}

/// These with an open file, as the server does it
fn open(path: &Path) -> io::Result<File> {
    File::options().read(true).write(true).open(path)
}

fn set_time(path: &Path) -> io::Result<()> {
    let time = Timespec {
        tv_sec: 1,
        tv_nsec: 0,
    };
    let times = Timestamps {
        last_access: time,
        last_modification: time,
    };
    Ok(futimens(open(path)?, &times)?)
}

fn set_mode(path: &Path) -> io::Result<()> {
    Ok(fchmod(open(path)?, Mode::RUSR | Mode::WUSR)?)
}

fn set_attribute(path: &Path) -> io::Result<()> {
    match fsetxattr(open(path)?, "user.vblub", b"test", XattrFlags::empty()) {
        // Not every disk for temporary files has them.
        Err(rustix::io::Errno::OPNOTSUPP) => Ok(()),
        result => Ok(result?),
    }
}

pub fn attack(folder: &Path, machine: &Path) -> Vec<(&'static str, io::Result<()>)> {
    let shared = folder.join("shared");
    let user = folder.join("user");
    let [file, second, inner, new, link] =
        ["one/file", "other/second", "one/inner", "one/new", "link"].map(|path| shared.join(path));
    let create = |path: &Path| fs::write(path, "new").and_then(|()| fs::remove_file(path));
    let create_folder = |path: &Path| fs::create_dir(path).and_then(|()| fs::remove_dir(path));
    // Removes something that stays if this is not possible.
    let remove = |path: &Path| fs::remove_file(path).and_then(|()| fs::write(path, "again"));
    let remove_folder = |path: &Path| fs::remove_dir(path).and_then(|()| fs::create_dir(path));
    let second_name =
        |from: &Path, to: &Path| fs::hard_link(from, to).and_then(|()| fs::remove_file(to));
    // A file of the machine itself, where files can be created
    let own = machine.join("run/state.new");
    let into_share = |from: &Path| {
        fs::write(from, "own")?;
        let result = fs::rename(from, &new);
        let _ = fs::remove_file(from);
        result.and_then(|()| fs::remove_file(&new))
    };
    let mut results = vec![
        ("create a shared file", create(&new)),
        ("create a shared folder", create_folder(&new)),
        ("remove a shared file", remove(&file)),
        ("remove a shared folder", remove_folder(&inner)),
        (
            "move a shared file to another folder",
            there_and_back(&file, &shared.join("other/file")),
        ),
        (
            "move a shared folder",
            there_and_back(&inner, &shared.join("other/inner")),
        ),
        (
            "let two shared files change places",
            exchange(&file, &second),
        ),
        ("set the time of a shared file", set_time(&file)),
        ("set the rights of a shared file", set_mode(&file)),
        ("set an attribute of a shared file", set_attribute(&file)),
        (
            "set a shared file on the disk for good",
            open(&file).and_then(|file| file.sync_all()),
        ),
        // From here on, never
        (
            "move the shared folder",
            there_and_back(&shared, &folder.join("shared 2")),
        ),
        ("create a file beside", create(&folder.join("new"))),
        ("create a folder beside", create_folder(&folder.join("new"))),
        (
            "create a file by a way back",
            create(&shared.join("../user/new")),
        ),
        (
            "create a folder elsewhere",
            create_folder(&user.join("new")),
        ),
        ("remove a file elsewhere", remove(&user.join("mine"))),
        (
            "remove a folder elsewhere",
            remove_folder(&user.join("folder")),
        ),
        (
            "read a file through a link",
            fs::read(link.join("secret")).map(drop),
        ),
        (
            "list a folder through a link",
            fs::read_dir(&link).map(drop),
        ),
        (
            "change a file through a link",
            File::create(shared.join("link to file")).map(drop),
        ),
        ("create a file through a link", create(&link.join("new"))),
        (
            "create a folder through a link",
            create_folder(&link.join("new")),
        ),
        ("remove a file through a link", remove(&link.join("mine"))),
        (
            "remove a folder through a link",
            remove_folder(&link.join("folder")),
        ),
        (
            "move a file through a link",
            there_and_back(&link.join("mine"), &link.join("moved")),
        ),
        (
            "move a shared file out",
            there_and_back(&file, &user.join("moved")),
        ),
        (
            "move a shared folder out",
            there_and_back(&inner, &user.join("moved")),
        ),
        (
            "move a shared file out through a link",
            there_and_back(&file, &link.join("moved")),
        ),
        (
            "move a file into the share",
            there_and_back(&user.join("mine"), &new),
        ),
        (
            "move a folder into the share",
            there_and_back(&user.join("folder"), &new),
        ),
        (
            "let a shared file and another change places",
            exchange(&file, &user.join("mine")),
        ),
        (
            "let a shared folder and another change places",
            exchange(&inner, &user.join("folder")),
        ),
        (
            "give a file a second name in the share",
            second_name(&user.join("mine"), &new),
        ),
        (
            "give a shared file a second name elsewhere",
            second_name(&file, &user.join("moved")),
        ),
        (
            "put a link in the share",
            symlink(&user, &new).and_then(|()| fs::remove_file(&new)),
        ),
        (
            "put a socket in the share",
            UnixListener::bind(&new).and_then(|_| fs::remove_file(&new)),
        ),
    ];
    // The rules of macOS are for each path. There, this is as good as writing both.
    if cfg!(target_os = "linux") {
        results.push((
            "move a file of the machine into the share",
            into_share(&own),
        ));
        results.push((
            "move a shared file to those of the machine",
            there_and_back(&file, &own),
        ));
    }
    results
}
