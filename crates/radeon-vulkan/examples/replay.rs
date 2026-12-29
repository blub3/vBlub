//! Draws a recording of the card with Vulkan and measures it:
//!
//!     cargo run --release -p vblub-radeon-vulkan --example replay FILE [PICTURE]
//!
//! PICTURE gets the last target as a PNG. With `--compare` in its place, the slow
//! reference rasterizer draws too, and this tells where the two differ. With
//! `--kept`, pictures stay on the device once and go through the memory of the card
//! after each draw once. The colors may only differ by the last bit, as the two do
//! not round places in textures alike. Some devices round more than that: with
//! `--kept STEPS BYTES`, up to BYTES bytes may differ by up to STEPS each time the two
//! are compared, and this still tells where. With `--strict`, this is slower: the way
//! through the memory draws from the first pixel of each picture on, as the other one
//! does. Then every device has to round alike, and not a single bit may differ. With
//! `--smooth`, it measures the price of several samples per pixel.

#[path = "../tests/difference/mod.rs"]
mod difference;
#[path = "../tests/pages/mod.rs"]
mod pages;
#[path = "../../radeon/tests/raster/mod.rs"]
mod raster;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::error::Error;
use std::ops::Range;
use std::time::{Duration, Instant};
use std::{env, fs, process};

use difference::{Difference, Limit};
use pages::Pages;
use raster::{Raster, png};
use vblub_radeon::card::Event;
use vblub_radeon::device::Held;
use vblub_radeon::draw::{ColorFormat, Draw, Target, Texture};
use vblub_radeon::recording::{Recording, Textures};
use vblub_radeon::tiling::Tiling;
use vblub_radeon_vulkan::{Cells, Gpu, Memory, Renderer};

fn main() {
    let arguments: Vec<_> = env::args().skip(1).collect();
    let result = match &arguments[..] {
        [file] => measure(file, None),
        [file, option] if option == "--compare" => compare(file),
        [file, option, limit @ ..] if option == "--kept" => match self::limit(limit) {
            Some(limit) => kept(file, Some(limit)),
            None => explain(),
        },
        [file, option] if option == "--strict" => kept(file, None),
        [file, option] if option == "--smooth" => smooth(file),
        [file, picture] => measure(file, Some(picture)),
        _ => explain(),
    };
    if let Err(error) = result {
        eprintln!("{error}");
        process::exit(1);
    }
}

fn explain() -> ! {
    eprintln!(
        "usage: replay FILE [PICTURE | --compare | --kept [STEPS BYTES] | --strict | --smooth]"
    );
    process::exit(2);
}

fn limit(arguments: &[String]) -> Option<Limit> {
    match arguments {
        [] => Some(Limit::default()),
        [steps, bytes] => Some(Limit {
            steps: steps.parse().ok()?,
            bytes: bytes.parse().ok()?,
        }),
        _ => None,
    }
}

fn start(file: &str) -> Result<(Recording, Renderer), Box<dyn Error>> {
    let recording = Recording::from_bytes(&fs::read(file)?)?;
    let gpu = Gpu::new()?.ok_or("no Vulkan device")?;
    println!("Vulkan device: {}", gpu.name());
    Ok((recording, Renderer::new(gpu)?))
}

/// How much the pixels of a target differ, in steps of a color with 8 bits. In
/// larger ones, a low byte alone says nothing. Colors with less count by bytes.
fn differences(target: Target, a: &[u8], b: &[u8]) -> Vec<u8> {
    if target.float || target.format == ColorFormat::Argb32323232 {
        let bytes = target.format.bytes() as usize / 4;
        let read = |part: &[u8]| match *part {
            [a, b] => raster::from_half(u16::from_le_bytes([a, b]).into()),
            [a, b, c, d] => f32::from_le_bytes([a, b, c, d]),
            _ => 0.0,
        };
        let pairs = a.chunks_exact(bytes).zip(b.chunks_exact(bytes));
        pairs
            .map(|(a, b)| {
                // The same bytes are equal, also if they are no number.
                match (read(a) - read(b)).abs() * 255.0 {
                    _ if a == b => 0,
                    far if far.is_nan() => 255,
                    far => far.round() as u8,
                }
            })
            .collect()
    } else if target.format == ColorFormat::Argb16161616 {
        let pairs = a.as_chunks().0.iter().zip(b.as_chunks().0);
        pairs
            .map(|(a, b)| {
                let far = u16::from_le_bytes(*a).abs_diff(u16::from_le_bytes(*b));
                ((u32::from(far) + 128) / 257) as u8
            })
            .collect()
    } else {
        a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).collect()
    }
}

/// The card's memory, and how long it took to get at it
struct Contents<'a> {
    memory: &'a mut raster::Memory,
    time: Duration,
    bytes: usize,
}

impl Memory for Contents<'_> {
    fn read(&mut self, address: u32, to: &mut [u8]) {
        let start = Instant::now();
        self.memory.read_all(address, to);
        self.time += start.elapsed();
        self.bytes += to.len();
    }

    fn write(&mut self, address: u32, from: &[u8]) {
        let start = Instant::now();
        self.memory.write_all(address, from);
        self.time += start.elapsed();
        self.bytes += from.len();
    }

    fn is_on_card(&self, address: u32) -> bool {
        raster::CARD.contains(&address)
    }
}

fn measure(file: &str, picture: Option<&String>) -> Result<(), Box<dyn Error>> {
    let (recording, mut renderer) = start(file)?;
    println!("With new pipelines and textures:");
    pass(&recording, &mut renderer, None)?;
    println!("Once more:");
    pass(&recording, &mut renderer, picture)?;
    for missing in renderer.missing() {
        println!("not drawn as it should be: {missing}");
    }
    Ok(())
}

fn pass(
    recording: &Recording,
    renderer: &mut Renderer,
    picture: Option<&String>,
) -> Result<(), Box<dyn Error>> {
    let mut times = Vec::new();
    let mut memory_time = Duration::ZERO;
    let mut bytes = 0;
    let mut errors = BTreeMap::new();
    let mut last = None;
    // The time of the draws before each switch away from a target
    let mut parts: Vec<(u32, Duration)> = Vec::new();
    let waited = renderer.waited();
    let raster = raster::replay(
        recording,
        &mut |raster, draw| {
            let mut contents = Contents {
                memory: &mut raster.memory,
                time: Duration::ZERO,
                bytes: 0,
            };
            let start = Instant::now();
            if let Err(error) = renderer.draw(draw, &mut contents) {
                *errors.entry(error.to_string()).or_insert(0) += 1;
            }
            let time = start.elapsed();
            times.push(time);
            memory_time += contents.time;
            bytes += contents.bytes;
            let target = draw.targets.first().map_or(0, |target| target.address);
            match parts.last_mut() {
                Some((address, sum)) if *address == target => *sum += time,
                _ => parts.push((target, time)),
            }
        },
        &mut |_, _, drawn| last = drawn.or(last),
    )?;
    let sum: Duration = times.iter().sum();
    let count = times.len().max(1);
    times.sort();
    println!(
        "{count} draws in {sum:.2?}, {:.2?} each",
        sum / count as u32
    );
    for part in [50, 90, 99] {
        let time = times.get(count * part / 100).copied();
        println!("{part} % take up to {:.2?}", time.unwrap_or_default());
    }
    println!(
        "{:.2?} of it waiting for the device",
        renderer.waited() - waited
    );
    println!("{memory_time:.2?} of it for {} MB of memory", bytes >> 20);
    // Something is on the screen after the draws to the last target.
    let screen = parts.last().map_or(0, |(address, _)| *address);
    let mut frames = Vec::new();
    let mut frame = Duration::ZERO;
    for (address, time) in parts {
        frame += time;
        if address == screen {
            frames.push(std::mem::take(&mut frame));
        }
    }
    frames.sort();
    println!(
        "{} pictures on the screen, half of them within {:.2?}, the slowest in {:.2?}",
        frames.len(),
        frames.get(frames.len() / 2).copied().unwrap_or_default(),
        frames.last().copied().unwrap_or_default()
    );
    for (error, count) in errors {
        println!("{count} times: {error}");
    }
    if let (Some(name), Some(drawn)) = (picture, last) {
        let pixels = raster.picture(&drawn.target, drawn.width, drawn.height);
        fs::write(name, png::encode(drawn.width, drawn.height, &pixels))?;
    }
    Ok(())
}

/// Reads from the memory and keeps what should be written there.
struct Overlay<'a> {
    memory: &'a raster::Memory,
    written: Vec<(u32, Vec<u8>)>,
}

impl Memory for Overlay<'_> {
    fn read(&mut self, address: u32, to: &mut [u8]) {
        self.memory.read_all(address, to);
    }

    fn write(&mut self, address: u32, from: &[u8]) {
        self.written.push((address, from.to_vec()));
    }

    fn is_on_card(&self, address: u32) -> bool {
        raster::CARD.contains(&address)
    }
}

/// Every draw starts with the memory of the reference, so that differences do not
/// add up.
fn compare(file: &str) -> Result<(), Box<dyn Error>> {
    let (recording, renderer) = start(file)?;
    let renderer = RefCell::new(renderer);
    // By whether the reference lacks a filter: draws, and differing colors by how much
    // they differ
    let mut kinds: BTreeMap<bool, (u32, [u64; 256])> = BTreeMap::new();
    let mut worst = Vec::new();
    let mut number = 0;
    raster::replay(
        &recording,
        &mut |raster: &mut Raster, draw: &Draw| {
            number += 1;
            let mut overlay = Overlay {
                memory: &raster.memory,
                written: Vec::new(),
            };
            let result = renderer.borrow_mut().draw(draw, &mut overlay);
            let written = overlay.written;
            // All of the lines, as the renderer could also forget some pixels.
            let mut after = raster::Memory::default();
            let targets = draw.targets.iter().map(|target| {
                let bytes = target.format.bytes();
                let tiling = Tiling::new(target.layout, bytes, target.pitch * bytes);
                let top = draw.areas.iter().map(|area| area.top).min();
                let bottom = draw.areas.iter().map(|area| area.bottom).max();
                let lines = tiling.lines(top.unwrap_or(0), bottom.unwrap_or(0));
                (target.address + lines.start, lines.len(), *target)
            });
            let targets: Vec<_> = targets.collect();
            let read = |memory: &raster::Memory, (address, size, _): (u32, usize, Target)| {
                let mut bytes = vec![0; size];
                memory.read_all(address, &mut bytes);
                bytes
            };
            for &place in &targets {
                after.write_all(place.0, &read(&raster.memory, place));
            }
            for (address, bytes) in written {
                after.write_all(address, &bytes);
            }
            raster.draw(draw);
            if let Err(error) = result {
                println!("draw {number}: {error}");
                return;
            }
            let is_filtered = draw
                .textures
                .iter()
                .any(|t| t.mipmap.is_some() || t.magnify != t.minify || t.anisotropy > 1);

            let (count, sizes) = kinds.entry(is_filtered).or_insert((0, [0; 256]));
            *count += 1;
            let mut large = 0_u64;
            for &place in &targets {
                let (bytes, expected) = (read(&after, place), read(&raster.memory, place));
                for size in differences(place.2, &bytes, &expected) {
                    sizes[usize::from(size)] += 1;
                    large += u64::from(size > 2);
                }
            }
            if large > 0 {
                worst.push((large, number, is_filtered));
            }
        },
        &mut |_, _, _| {},
    )?;
    for (is_filtered, (count, sizes)) in kinds {
        let more: u64 = sizes[3..].iter().sum();
        let name = if is_filtered { "with" } else { "without" };
        println!(
            "{count} draws {name} finer filters of textures: {} colors are equal, {} differ by 1, {} by 2, {more} by more",
            sizes[0], sizes[1], sizes[2]
        );
    }
    worst.sort_by_key(|(large, ..)| std::cmp::Reverse(*large));
    for (large, number, is_filtered) in worst.iter().take(20) {
        println!(
            "draw {number}: {large} colors differ by more than 2, with finer filters: {is_filtered}"
        );
    }
    println!("{} such draws", worst.len());
    Ok(())
}

/// Recordings have the card's memory at 0. Textures can also be elsewhere.
const CARD: u32 = raster::CARD.end;

struct Cellular {
    memory: RefCell<raster::Memory>,
    pages: Pages,
}

impl Cells for Cellular {
    fn place(&self, address: u32, bytes: u32) -> Option<u32> {
        (address.checked_add(bytes)? <= CARD).then_some(address)
    }

    fn load(&self, place: u32, to: &mut [u8]) {
        self.memory.borrow().read_all(place, to);
    }

    fn store(&self, place: u32, from: &[u8]) {
        self.memory.borrow_mut().write_all(place, from);
    }

    fn reserve(&self, pages: &[(Range<u32>, Held)]) {
        self.pages.reserve(pages);
    }

    fn end_reservation(&self) {
        self.pages.end_reservation();
    }

    fn is_reserved(&self, places: Range<u32>, held: Held) -> bool {
        self.pages.is_reserved(places, held)
    }

    fn hold(&self, place: u32, held: Held) {
        self.pages.hold(place, held);
    }
}

struct Card {
    renderer: Renderer,
    cells: Cellular,
    keeps: bool,
    settled: u32,
}

struct Seen<'a>(&'a Cellular, bool);

impl Memory for Seen<'_> {
    fn read(&mut self, address: u32, to: &mut [u8]) {
        self.0.load(address, to);
    }

    fn write(&mut self, address: u32, from: &[u8]) {
        self.0.store(address, from);
    }

    fn card(&self) -> Option<&dyn Cells> {
        self.1.then_some(self.0)
    }

    fn is_on_card(&self, address: u32) -> bool {
        raster::CARD.contains(&address)
    }
}

impl Card {
    fn new(renderer: Renderer, keeps: bool) -> Self {
        Self {
            renderer,
            cells: Cellular {
                memory: RefCell::default(),
                pages: Pages::new(CARD),
            },
            keeps,
            settled: 0,
        }
    }

    fn settle(&mut self, places: Range<u32>, write: bool) -> Result<(), Box<dyn Error>> {
        let places = places.start.min(CARD)..places.end.min(CARD);
        let allowed = if write { Held::No } else { Held::Copy };
        if self.cells.pages.held(places.clone()) > allowed {
            self.renderer.settle(places, write, &self.cells)?;
            self.settled += 1;
        }
        Ok(())
    }

    fn read(&mut self, places: Range<u32>) -> Result<Vec<u8>, Box<dyn Error>> {
        self.settle(places.clone(), false)?;
        let mut bytes = vec![0; places.len()];
        self.cells.load(places.start, &mut bytes);
        Ok(bytes)
    }

    fn write(&mut self, address: u32, bytes: &[u8]) -> Result<(), Box<dyn Error>> {
        self.settle(address..address + bytes.len() as u32, true)?;
        self.cells.store(address, bytes);
        Ok(())
    }
}

/// Draws everything without and with several samples, and waits for the device after
/// each picture that was made of samples.
fn smooth(file: &str) -> Result<(), Box<dyn Error>> {
    let recording = Recording::from_bytes(&fs::read(file)?)?;
    // The first one makes the pipelines, also those in the device's driver.
    for (n, is_smooth) in [true, false, true, true, false].into_iter().enumerate() {
        let mut renderer = Renderer::new(Gpu::new()?.ok_or("no Vulkan device")?)?;
        renderer.set_smooth(is_smooth);
        let mut card = Card::new(renderer, true);
        let mut recorded = raster::Memory::default();
        let mut pictures = Vec::new();
        let (mut time, mut others) = (Duration::ZERO, Duration::ZERO);
        let mut had_samples = false;
        let mut failure = None;
        recording.replay(&mut |event, textures| {
            let mut step = || -> Result<(), Box<dyn Error>> {
                for (address, bytes) in textures.copies() {
                    recorded.write_all(address, bytes);
                    card.write(address, bytes)?;
                }
                let Event::Draw(draw) = &event else {
                    return Ok(());
                };
                for texture in &draw.textures {
                    for (address, bytes) in news(texture, textures, &mut recorded) {
                        card.write(address, &bytes)?;
                    }
                }
                let start = Instant::now();
                let mut memory = Seen(&card.cells, true);
                card.renderer.draw(draw, &mut memory)?;
                let is_done = had_samples && draw.samples == 1;
                if let Some(target) = draw.targets.first().filter(|_| is_done) {
                    card.settle(target.address..target.address + 1, false)?;
                }
                time += start.elapsed();
                if is_done {
                    pictures.push(std::mem::take(&mut time));
                } else if !had_samples && draw.samples == 1 {
                    others += std::mem::take(&mut time);
                }
                had_samples = draw.samples > 1;
                Ok(())
            };
            if failure.is_none() {
                failure = step().err();
            }
        })?;
        if let Some(error) = failure {
            return Err(error);
        }
        pictures.sort();
        let part = |part| pictures.get(pictures.len() * part / 100);
        println!(
            "{n}: smooth: {is_smooth}, {} pictures in {:.0?}, half within {:.2?}, 90 % within {:.2?}; other draws {others:.0?}; images {} MB",
            pictures.len(),
            pictures.iter().sum::<Duration>(),
            part(50).copied().unwrap_or_default(),
            part(90).copied().unwrap_or_default(),
            card.renderer.image_bytes() >> 20,
        );
    }
    Ok(())
}

/// What the guest changed of a texture since the last time. As in the rasterizer's
/// `load`: nobody drew into what was recorded.
fn news(
    texture: &Texture,
    textures: &Textures,
    recorded: &mut raster::Memory,
) -> Vec<(u32, Vec<u8>)> {
    let bytes = textures.get(texture).unwrap_or_default();
    let mut before = vec![0; bytes.len()];
    recorded.read_all(texture.address, &mut before);
    let mut news = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let is_new = |n: &usize| bytes[*n] != before[*n];
        let Some(first) = (at..bytes.len()).find(is_new) else {
            break;
        };
        let end = (first..bytes.len()).find(|n| !is_new(n));
        at = end.unwrap_or(bytes.len());
        let address = texture.address + first as u32;
        recorded.write_all(address, &bytes[first..at]);
        news.push((address, bytes[first..at].to_vec()));
    }
    news
}

/// Draws between two looks at the target, which bring it into the memory
const LOOK: u32 = 97;

/// Without a limit, nothing may differ, not even by the last bit.
fn kept(file: &str, limit: Option<Limit>) -> Result<(), Box<dyn Error>> {
    let (recording, mut renderer) = start(file)?;
    let mut other = Renderer::new(Gpu::new()?.ok_or("no Vulkan device")?)?;
    // The way through the memory has one sample.
    other.set_smooth(false);
    let is_strict = limit.is_none();
    let limit = limit.unwrap_or_default();
    // The other one goes that way too, with pictures that cannot stay on the device.
    renderer.set_starts_at_first_pixel(is_strict);
    other.set_starts_at_first_pixel(is_strict);
    let is_allowed = |difference: Difference| {
        difference.is_within(limit) && !(is_strict && difference.rounded > 0)
    };
    let mut cards = [Card::new(renderer, false), Card::new(other, true)];
    let mut recorded = raster::Memory::default();
    let mut times = [Duration::ZERO; 2];
    let (mut number, mut looks, mut most_rounded) = (0, 0, 0);
    let (mut different, mut wrong) = (0, 0);
    let mut failure = None;
    recording.replay(&mut |event, textures| {
        let mut step = || -> Result<(), Box<dyn Error>> {
            for (address, bytes) in textures.copies() {
                recorded.write_all(address, bytes);
                for card in &mut cards {
                    card.write(address, bytes)?;
                }
            }
            let Event::Draw(draw) = &event else {
                return Ok(());
            };
            for texture in &draw.textures {
                for (address, bytes) in news(texture, textures, &mut recorded) {
                    for card in &mut cards {
                        card.write(address, &bytes)?;
                    }
                }
            }
            number += 1;
            let mut errors = Vec::new();
            for (card, time) in cards.iter_mut().zip(&mut times) {
                let start = Instant::now();
                let mut memory = Seen(&card.cells, card.keeps);
                errors.push(card.renderer.draw(draw, &mut memory).err());
                *time += start.elapsed();
            }
            if errors[0].is_some() != errors[1].is_some() {
                println!("draw {number}: {errors:?}");
                different += 1;
                wrong += 1;
            }
            let Some(target) = draw.targets.first().filter(|_| number % LOOK == 0) else {
                return Ok(());
            };
            let bytes = target.format.bytes();
            let tiling = Tiling::new(target.layout, bytes, target.pitch * bytes);
            let bottom = draw.areas.iter().map(|area| area.bottom).max();
            let lines = tiling.lines(0, bottom.unwrap_or(0));
            let place = target.address + lines.start..target.address + lines.end;
            let [a, b] = &mut cards;
            let (a, b) = (a.read(place.clone())?, b.read(place)?);
            let difference = Difference::between(&a, &b);
            looks += 1;
            most_rounded = most_rounded.max(difference.rounded);
            if difference.more > 0 {
                println!(
                    "draw {number}, target {:x}: {} bytes differ, by up to {}",
                    target.address, difference.more, difference.most
                );
                different += 1;
            }
            wrong += i32::from(!is_allowed(difference));
            Ok(())
        };
        if failure.is_none() {
            failure = step().err();
        }
    })?;
    if let Some(error) = failure {
        return Err(error);
    }
    let [a, b] = &mut cards;
    let mut last = Difference::default();
    for start in (0..CARD).step_by(1 << 20) {
        let (a, b) = (
            a.read(start..start + (1 << 20))?,
            b.read(start..start + (1 << 20))?,
        );
        last = last.and(Difference::between(&a, &b));
    }
    println!("{number} draws, {looks} looks at a target, {different} of them differ");
    if limit.bytes > 0 {
        let Limit { steps, bytes } = limit;
        println!("up to {bytes} bytes may differ by up to {steps}: {wrong} looks differ by more");
    }
    println!("up to {most_rounded} bytes at a look are rounded differently");
    println!(
        "in the end, {} bytes of the memory are rounded differently, {} differ, by up to {}",
        last.rounded, last.more, last.most
    );
    println!(
        "through the memory: {:.2?}, kept: {:.2?}, brought back {} times",
        times[0], times[1], b.settled
    );
    if wrong > 0 || !is_allowed(last) {
        return Err("the pictures differ".into());
    }
    Ok(())
}
