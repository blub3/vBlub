//! Compares with `qemu-img`, if this computer has it.

mod support;

use std::{
    fs::{self, File, OpenOptions},
    path::Path,
    process::Command,
};
use support::{Folder, Random, assert_clean, read_all, write};
use vblub_disk::{Access, BaseFormat, BaseName, CLUSTER_BITS, Qcow2, Raw};

fn run(folder: &Path, arguments: &[&str]) {
    let mut command = Command::new("qemu-img");
    let output = command.args(arguments).current_dir(folder).output();
    let output = output.unwrap();
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{arguments:?}: {text}");
}

fn new_file(path: &Path) -> File {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    options.open(path).unwrap()
}

#[test]
fn qemu_agrees() {
    if Command::new("qemu-img").arg("--version").output().is_err() {
        eprintln!("skipped: qemu-img is not installed");
        return;
    }
    let folder = Folder::new("qemu");
    let path = |name: &str| folder.path().join(name);
    let mut random = Random::new(1);
    let mut model = random.bytes(3 << 20);
    fs::write(path("base.raw"), &model).unwrap();
    let base = || Box::new(Raw::open(File::open(path("base.raw")).unwrap(), Access::Read).unwrap());

    // Ours, read by the other program
    let name = BaseName::new("base.raw", BaseFormat::Raw);
    let file = new_file(&path("ours.qcow2"));
    let mut image = Qcow2::create_linked(file, &name, base(), CLUSTER_BITS).unwrap();
    image.enlarge(5 << 20).unwrap();
    model.resize(5 << 20, 0);
    for _ in 0..50 {
        let data = random.bytes(5000);
        let position = random.below(model.len() - data.len());
        write(&mut image, position, &data).unwrap();
        model[position..position + data.len()].copy_from_slice(&data);
    }
    drop(image);
    run(folder.path(), &["check", "ours.qcow2"]);
    run(
        folder.path(),
        &["convert", "-O", "raw", "ours.qcow2", "ours.raw"],
    );
    assert!(fs::read(path("ours.raw")).unwrap() == model);

    // The layer without its base, and the base with the layer
    let open = |name: &str| {
        let file = File::options().read(true).write(true).open(path(name));
        Qcow2::open(file.unwrap(), Access::Write).unwrap()
    };
    fs::copy(path("ours.qcow2"), path("alone.qcow2")).unwrap();
    let mut image = open("alone.qcow2").with_base(base()).unwrap();
    image.detach().unwrap();
    image
        .copy_compact(new_file(&path("compact.qcow2")))
        .unwrap();
    drop(image);
    let file = File::options()
        .read(true)
        .write(true)
        .open(path("base.raw"));
    let mut merged = Raw::open(file.unwrap(), Access::Write).unwrap();
    open("ours.qcow2").merge_into(&mut merged).unwrap();
    drop(merged);
    assert!(fs::read(path("base.raw")).unwrap() == model);
    for name in ["alone.qcow2", "compact.qcow2"] {
        run(folder.path(), &["check", name]);
        run(folder.path(), &["compare", name, "ours.raw"]);
    }

    // Its images, read and written by us
    for (n, options) in [
        &["compat=0.10"][..],
        &["compat=1.1"],
        &["compat=1.1,refcount_bits=1"],
        &["compat=1.1,cluster_size=4096", "-c"],
    ]
    .into_iter()
    .enumerate()
    {
        let theirs = format!("theirs{n}.qcow2");
        let mut arguments = vec!["convert", "-O", "qcow2", "-o"];
        arguments.extend(options);
        arguments.extend(["ours.raw", &theirs]);
        run(folder.path(), &arguments);
        let file = File::options().read(true).write(true).open(path(&theirs));
        let opened = Qcow2::open(file.unwrap(), Access::Write).unwrap();
        let mut image = opened.without_base().unwrap();
        assert_clean(&image);
        assert!(read_all(&mut image) == model);
        write(&mut image, 123_456, &[1; 100_000]).unwrap();
        assert_clean(&image);
        drop(image);
        run(folder.path(), &["check", &theirs]);
    }
}
