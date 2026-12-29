//! Converts an image in Apple's format into a raw one, which must not exist:
//!
//!     cargo run --release -p vblub-disk --example dmg -- IMAGE.dmg NEW.img

use std::{env, error::Error, fs::File};
use vblub_disk::Dmg;

fn main() -> Result<(), Box<dyn Error>> {
    let arguments: Vec<_> = env::args_os().skip(1).collect();
    let [image, new] = arguments.as_slice() else {
        return Err("usage: dmg IMAGE.dmg NEW.img".into());
    };
    let mut image = Dmg::open(File::open(image)?)?;
    let target = File::options().write(true).create_new(true).open(new)?;
    let mut shown = 0;
    image.convert(&target, &mut |done, size| {
        let percent = (done * 100).checked_div(size).unwrap_or(100);
        if percent >= shown + 10 {
            shown = percent;
            println!("{percent} %");
        }
        true
    })?;
    println!("{} bytes", image.size());
    Ok(())
}
