//! How much two ways of drawing the same picture differ. The example `replay` decides
//! with this whether they are the same.

/// How much may differ by more than the last bit. Usually nothing
#[derive(Clone, Copy, Debug, Default)]
pub struct Limit {
    /// The largest difference of a byte
    pub steps: u8,
    /// How many bytes may differ like that in one comparison
    pub bytes: usize,
}

/// Between the bytes of two pictures
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Difference {
    /// How many bytes differ by one, which is only rounded differently
    pub rounded: usize,
    /// How many differ by more
    pub more: usize,
    /// The largest difference of a byte
    pub most: u8,
}

impl Difference {
    pub fn between(a: &[u8], b: &[u8]) -> Self {
        assert_eq!(a.len(), b.len(), "pictures of the same size");
        let mut all = Self::default();
        for steps in a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)) {
            all.rounded += usize::from(steps == 1);
            all.more += usize::from(steps > 1);
            all.most = all.most.max(steps);
        }
        all
    }

    /// Of two parts together
    pub fn and(self, other: Self) -> Self {
        Self {
            rounded: self.rounded + other.rounded,
            more: self.more + other.more,
            most: self.most.max(other.most),
        }
    }

    pub fn is_within(self, limit: Limit) -> bool {
        self.more == 0 || (self.more <= limit.bytes && self.most <= limit.steps)
    }
}
