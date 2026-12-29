/// The largest place that a guest's pointer reports, at the right and lower edge
pub const MAX_POSITION: u16 = 0x7fff;

/// The part of a window that shows the picture: as large as it fits without
/// distortion, in the middle
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Area {
    pub left: usize,
    pub top: usize,
    pub width: usize,
    pub height: usize,
}

impl Area {
    /// Both sizes are width and height in pixels. Returns None if there is
    /// nothing to show or no place for it.
    pub fn new(picture: [usize; 2], place: [usize; 2]) -> Option<Self> {
        let ([picture_width, picture_height], [width, height]) = (picture, place);
        if [picture_width, picture_height, width, height].contains(&0) {
            return None;
        }
        // The larger of the two ratios decides; the other direction gets a
        // border.
        let (shown_width, shown_height) = if picture_width * height > picture_height * width {
            (width, (picture_height * width / picture_width).max(1))
        } else {
            ((picture_width * height / picture_height).max(1), height)
        };
        Some(Self {
            left: (width - shown_width) / 2,
            top: (height - shown_height) / 2,
            width: shown_width,
            height: shown_height,
        })
    }

    /// Converts a place in the window to what the guest's pointer reports. The
    /// border counts as the edge of the picture.
    pub fn position(&self, x: f64, y: f64) -> [u16; 2] {
        [(x, self.left, self.width), (y, self.top, self.height)].map(|(place, start, length)| {
            let last = (length.max(2) - 1) as f64;
            let share = ((place - start as f64) / last).clamp(0.0, 1.0);
            (share * f64::from(MAX_POSITION)).round() as u16
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pointer_follows_the_picture_and_not_the_window() {
        let picture = [1024, 768];
        // Twice the size, with a border of 100 pixels left and right
        let area = Area::new(picture, [2248, 1536]).unwrap();
        assert_eq!((area.left, area.top), (100, 0));
        assert_eq!(area.position(100.0, 0.0), [0, 0]);
        assert_eq!(area.position(2147.0, 1535.0), [MAX_POSITION; 2]);
        assert_eq!(area.position(0.0, 9999.0), [0, MAX_POSITION]);
        let [x, y] = area.position(1123.5, 767.5);
        assert_eq!([x, y], [MAX_POSITION.div_ceil(2); 2]);
        assert_eq!(Area::new([0, 0], [10, 10]), None);
        assert_eq!(Area::new(picture, [10, 0]), None);
    }
}
