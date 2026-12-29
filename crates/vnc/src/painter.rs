//! Finds what changed on the screen since a viewer saw it.

use crate::{
    Picture, Screen,
    pixels::{Area, Format},
    zrle::{Encoder, Packer, TILE},
};

/// No pixel of a screen has this value, so it differs from all of them.
const UNKNOWN: u32 = u32::MAX;
/// If the screen is off when the viewer comes
const FIRST_SIZE: (usize, usize) = (640, 480);

/// More would also be too many pieces for one message.
const MAX_PIXELS: usize = 1 << 24;

/// How pixels are sent
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Encoding {
    /// As they are. Every viewer knows it.
    #[default]
    Raw = 0,
    /// As they are, and then made small (RFC 6143 only names it; the registry of its numbers
    /// says what it is). Only for [`Format::is_doubtful`]
    Zlib = 6,
    Zrle = 16,
}

impl Encoding {
    pub fn parse(number: i32) -> Option<Self> {
        let mut all = [Self::Raw, Self::Zrle].into_iter();
        all.find(|own| *own as i32 == number)
    }
}

pub struct Painter {
    screen: Box<dyn Screen>,
    /// Filled by the screen, and only good if it says so
    next: Picture,
    /// What is on the screen now; never empty
    shown: Picture,
    /// What the viewer has
    sent: Vec<u32>,
    message: Vec<u8>,
    encoder: Option<Encoder>,
    /// For [`Encoding::Zlib`], which has a stream of its own
    packer: Option<Packer>,
    /// For the encoder
    area: Vec<u32>,
    /// For the packer
    bytes: Vec<u8>,
}

impl Painter {
    pub fn new(screen: Box<dyn Screen>) -> Self {
        let (width, height) = FIRST_SIZE;
        let mut painter = Self {
            screen,
            next: Picture::default(),
            shown: Picture {
                width,
                height,
                pixels: vec![0; width * height],
            },
            sent: vec![],
            message: vec![],
            encoder: None,
            packer: None,
            area: vec![],
            bytes: vec![],
        };
        painter.look();
        painter.lose_all();
        painter
    }

    /// Of the picture
    pub fn size(&self) -> [u16; 2] {
        // `look` takes no larger one.
        [self.shown.width as u16, self.shown.height as u16]
    }

    /// Returns whether there is something new.
    pub fn look(&mut self) -> bool {
        let next = &mut self.next;
        if !self.screen.look(next) {
            return false;
        }
        let is_usable = |length| (1..=usize::from(u16::MAX)).contains(&length);
        if is_usable(next.width)
            && is_usable(next.height)
            && next.pixels.len() <= MAX_PIXELS
            && next.pixels.len() == next.width * next.height
        {
            next.pixels.iter_mut().for_each(|pixel| *pixel &= 0xff_ffff);
            std::mem::swap(&mut self.shown, next);
        } else {
            // It is off, and black. Viewers do not know screens without a size.
            self.shown.pixels.fill(0);
        }
        true
    }

    /// The viewer knows nothing of the picture any more.
    pub fn lose_all(&mut self) {
        self.sent.clear();
        self.sent.resize(self.shown.pixels.len(), UNKNOWN);
    }

    fn rows(&self, area: Area) -> impl Iterator<Item = std::ops::Range<usize>> + use<> {
        let width = self.shown.width;
        // Without a width, it can begin behind the last pixel.
        let height = if area.is_empty() { 0 } else { area.height };
        (area.y..area.y + height).map(move |y| {
            let start = y * width + area.x;
            start..start + area.width
        })
    }

    /// The viewer has lost this part, which can be outside of the screen.
    pub fn lose(&mut self, area: &Area) {
        for row in self.rows(area.within(&Area::all(&self.shown))) {
            self.sent[row].fill(UNKNOWN);
        }
    }

    /// The parts in `area` that differ from what the viewer has. All lie on the
    /// screen.
    pub fn find_changes(&self, area: &Area) -> Vec<Area> {
        let area = area.within(&Area::all(&self.shown));
        let mut found: Vec<Area> = vec![];
        for y in (0..self.shown.height).step_by(TILE) {
            let mut before: Option<Area> = None;
            for x in (0..self.shown.width).step_by(TILE) {
                let tile = Area {
                    x,
                    y,
                    width: TILE,
                    height: TILE,
                };
                let tile = tile.within(&area);
                let is_new =
                    |row: std::ops::Range<usize>| self.shown.pixels[row.clone()] != self.sent[row];
                if tile.is_empty() || !self.rows(tile).any(is_new) {
                    found.extend(before.take());
                    continue;
                }
                // Neighbours go together.
                before = Some(before.map_or(tile, |before| before.with(&tile)));
            }
            found.extend(before);
        }
        found
    }

    /// The message about one of [`Painter::find_changes`]. The viewer has it then.
    pub fn paint(&mut self, area: Area, format: &Format, encoding: Encoding) -> &[u8] {
        self.message.clear();
        for number in [area.x, area.y, area.width, area.height] {
            self.message.extend((number as u16).to_be_bytes());
        }
        self.message.extend((encoding as i32).to_be_bytes());
        self.area.clear();
        self.bytes.clear();
        for row in self.rows(area) {
            let pixels = &self.shown.pixels[row.clone()];
            match encoding {
                Encoding::Raw => format.write(pixels, &mut self.message),
                Encoding::Zlib => format.write(pixels, &mut self.bytes),
                Encoding::Zrle => self.area.extend(pixels),
            }
            self.sent[row].copy_from_slice(pixels);
        }
        if encoding == Encoding::Zlib {
            let packer = self.packer.get_or_insert_with(Packer::new);
            packer.write(&self.bytes, &mut self.message);
        }
        if encoding == Encoding::Zrle {
            let encoder = self.encoder.get_or_insert_with(Encoder::new);
            encoder.write(&self.area, area.width, format, &mut self.message);
        }
        &self.message
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Never has a whole picture
    struct Still;

    impl Screen for Still {
        fn look(&mut self, picture: &mut Picture) -> bool {
            picture.width += 1;
            picture.pixels.push(1);
            false
        }
    }

    #[test]
    fn a_viewer_can_ask_for_what_is_not_there() {
        let mut painter = Painter::new(Box::new(Still));
        let numbers = [0, 1, 639, 640, 641, 60_000, 65_535];
        let sizes = numbers.map(|width| numbers.map(|height| (width, height)));
        let all = sizes.as_flattened();
        for &(x, y) in all {
            for &(width, height) in all {
                let area = Area {
                    x,
                    y,
                    width,
                    height,
                };
                painter.lose(&area);
                assert!(!painter.look());
                let screen = Area::all(&painter.shown);
                for found in painter.find_changes(&area) {
                    assert!(!found.is_empty() && found.within(&screen) == found);
                }
            }
        }
    }
}
