//! Pictures of a screen for assistants

use crate::running::Picture;
use std::time::{Duration, Instant};

/// What assistants can use without making it smaller themselves, which would move
/// everything on it
const MAX_SIZE: [u32; 2] = [1920, 1200];
const MAX_FILE: usize = 4 << 20;
/// How long the screen has to stand still
const STILL: Duration = Duration::from_secs(1);
/// One pixel of so many can change meanwhile, such as those of a caret or a clock.
const CHANGING: usize = 1000;

pub(super) struct Shot {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// How many pixels of the screen are one pixel of the picture, in both directions
    pub scale: u32,
}

/// Half as wide and high. What is left over at the edges gets lost.
fn halve(picture: &Picture) -> Picture {
    let [width, height] = [picture.width, picture.height].map(|size| (size / 2).max(1));
    let row = picture.width as usize * 3;
    let at = |x: usize, y: usize, color| {
        let y = y.min(picture.height as usize - 1);
        let x = x.min(picture.width as usize - 1);
        u32::from(picture.pixels[y * row + x * 3 + color])
    };
    let mut pixels = Vec::with_capacity(width as usize * height as usize * 3);
    for y in (0..height as usize).map(|y| y * 2) {
        for x in (0..width as usize).map(|x| x * 2) {
            for color in 0..3 {
                let sum = at(x, y, color)
                    + at(x + 1, y, color)
                    + at(x, y + 1, color)
                    + at(x + 1, y + 1, color);
                pixels.push((sum / 4) as u8);
            }
        }
    }
    Picture {
        width,
        height,
        pixels,
    }
}

fn encode(picture: &Picture) -> Result<Vec<u8>, String> {
    let mut file = vec![];
    let mut encoder = png::Encoder::new(&mut file, picture.width, picture.height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let write = || {
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&picture.pixels)?;
        writer.finish()
    };
    write().map_err(|error| format!("cannot write the picture: {error}"))?;
    Ok(file)
}

/// A file with the picture, smaller if it would be too large
pub(super) fn shoot(mut picture: Picture) -> Result<Shot, String> {
    if picture.width == 0 || picture.height == 0 {
        return Err("the screen is off".into());
    }
    let mut scale = 1;
    loop {
        let fits = picture.width <= MAX_SIZE[0] && picture.height <= MAX_SIZE[1];
        if fits {
            let png = encode(&picture)?;
            if png.len() <= MAX_FILE {
                return Ok(Shot {
                    png,
                    width: picture.width,
                    height: picture.height,
                    scale,
                });
            }
        }
        picture = halve(&picture);
        scale *= 2;
    }
}

/// Finds out whether a screen stands still.
#[derive(Default)]
pub(super) struct Watch(Option<(Instant, Picture)>);

impl Watch {
    /// Whether it has stood still for a while, with this newest picture
    pub fn is_still(&mut self, picture: &Picture, now: Instant) -> bool {
        // With the first one of the time, so that something slow counts as well
        if let Some((since, first)) = &self.0
            && is_like(first, picture)
        {
            return now.duration_since(*since) >= STILL;
        }
        self.0 = Some((now, picture.clone()));
        false
    }
}

fn is_like(one: &Picture, other: &Picture) -> bool {
    if (one.width, one.height) != (other.width, other.height) {
        return false;
    }
    let pixels = |picture: &Picture| picture.pixels.as_chunks::<3>().0.len();
    let pairs = one.pixels.as_chunks::<3>().0.iter();
    let pairs = pairs.zip(other.pixels.as_chunks::<3>().0);
    pairs.filter(|(one, other)| one != other).count() * CHANGING <= pixels(one)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(width: u32, height: u32, color: impl Fn(u32) -> u8) -> Picture {
        Picture {
            width,
            height,
            pixels: (0..width * height * 3).map(color).collect(),
        }
    }

    #[test]
    fn pictures_keep_their_pixels() {
        let own = picture(33, 7, |n| (n * 7) as u8);
        let shot = shoot(own.clone()).unwrap();
        assert_eq!((shot.width, shot.height, shot.scale), (33, 7, 1));
        let mut reader = png::Decoder::new(std::io::Cursor::new(shot.png))
            .read_info()
            .unwrap();
        let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
        reader.next_frame(&mut pixels).unwrap();
        assert_eq!(pixels, own.pixels);
        assert!(shoot(picture(0, 0, |_| 0)).is_err());
    }

    #[test]
    fn large_ones_get_smaller() {
        let shot = shoot(picture(2560, 1600, |_| 9)).unwrap();
        assert_eq!((shot.width, shot.height, shot.scale), (1280, 800, 2));
        // One that no file makes small
        let mut state = 1_u32;
        let mut noise = picture(1900, 1200, |_| 0);
        noise.pixels.fill_with(|| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        });
        let shot = shoot(noise).unwrap();
        assert_eq!((shot.width, shot.height, shot.scale), (950, 600, 2));
        assert!(shot.png.len() <= MAX_FILE);
        // Of two and three rows, one is left.
        let small = halve(&picture(2, 3, |n| if n < 6 { 10 } else { 20 }));
        assert_eq!(small, picture(1, 1, |_| 15));
        assert_eq!((halve(&small).width, halve(&small).height), (1, 1));
    }

    #[test]
    fn carets_blink_on_still_screens() {
        let start = Instant::now();
        let at = |time| start + Duration::from_millis(time);
        let still = picture(100, 100, |_| 0);
        let mut caret = still.clone();
        caret.pixels[..30].fill(255);
        let mut bar = caret.clone();
        bar.pixels[..33].fill(255);
        let mut watch = Watch::default();
        assert!(!watch.is_still(&still, at(0)));
        assert!(!watch.is_still(&caret, at(500)));
        assert!(watch.is_still(&still, at(1000)));
        assert!(!watch.is_still(&bar, at(1500)));
        assert!(!watch.is_still(&bar, at(2000)));
        assert!(watch.is_still(&bar, at(2500)));
        assert!(!watch.is_still(&picture(50, 200, |_| 0), at(3000)));
    }
}
