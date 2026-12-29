//! Draws a recording of the card with the slow reference rasterizer:
//!
//!     cargo run --release -p vblub-radeon --example reference FILE FOLDER [--each]
//!
//! The folder gets a PNG whenever the target changes and at the end, or with
//! `--each` after each draw.

#[path = "../tests/raster/mod.rs"]
mod raster;

use std::collections::BTreeMap;
use std::error::Error;
use std::path::{Path, PathBuf};
use std::{env, fs, process};

use raster::{Drawn, Raster, png};
use vblub_radeon::card::Event;
use vblub_radeon::recording::Recording;

fn main() {
    let mut arguments: Vec<_> = env::args().skip(1).collect();
    let each = arguments.last().is_some_and(|last| last == "--each");
    if each {
        arguments.pop();
    }
    let [file, folder] = &arguments[..] else {
        eprintln!("usage: reference FILE FOLDER [--each]");
        process::exit(2);
    };
    if let Err(error) = run(Path::new(file), PathBuf::from(folder), each) {
        eprintln!("{error}");
        process::exit(1);
    }
}

fn run(file: &Path, folder: PathBuf, each: bool) -> Result<(), Box<dyn Error>> {
    let recording = Recording::from_bytes(&fs::read(file)?)?;
    fs::create_dir_all(&folder)?;
    let mut pictures = Pictures { folder, saved: 0 };
    let mut draws = 0;
    let mut last: Option<Drawn> = None;
    let mut failure = None;
    let mut others = BTreeMap::new();
    let result = raster::replay(
        &recording,
        &mut Raster::draw,
        &mut |raster, event, drawn| {
            match event {
                Event::Draw(_) => draws += 1,
                Event::Undrawable(error) => *others.entry(error.to_string()).or_insert(0) += 1,
                Event::Broken(broken) => *others.entry(format!("{broken:?}")).or_insert(0) += 1,
                Event::Packet { opcode, .. } => {
                    *others.entry(format!("packet {opcode:02x}")).or_insert(0) += 1;
                }
                Event::Register { .. } | Event::CountPixels | Event::PixelCount { .. } => {}
            }
            let Some(drawn) = drawn else {
                return;
            };
            // The next draw is already in the memory, but in another target.
            let left = last.filter(|last| last.target.address != drawn.target.address);
            for finished in left.into_iter().chain(each.then_some(drawn)) {
                if let Err(error) = pictures.save(raster, finished) {
                    failure.get_or_insert(error);
                }
            }
            // The whole of what was drawn to
            last = Some(match last {
                Some(last) if last.target == drawn.target => Drawn {
                    width: last.width.max(drawn.width),
                    height: last.height.max(drawn.height),
                    ..drawn
                },
                _ => drawn,
            });
        },
    );
    if let Some(error) = failure {
        return Err(error.into());
    }
    let raster = result?;
    if let Some(last) = last {
        pictures.save(&raster, last)?;
    }
    println!("{draws} draws, {} pictures", pictures.saved);
    for (what, count) in others {
        println!("{count} times: {what}");
    }
    for missing in &raster.missing {
        println!("not drawn as it should be: {missing}");
    }
    Ok(())
}

struct Pictures {
    folder: PathBuf,
    saved: u32,
}

impl Pictures {
    fn save(&mut self, raster: &Raster, drawn: Drawn) -> std::io::Result<()> {
        let Drawn {
            target,
            width,
            height,
        } = drawn;
        self.saved += 1;
        let name = format!("{:05}-{:08x}.png", self.saved, target.address);
        let pixels = raster.picture(&target, width, height);
        fs::write(self.folder.join(name), png::encode(width, height, &pixels))
    }
}
