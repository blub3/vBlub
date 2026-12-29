//! Tests what `replay --kept` takes for the same picture.

mod difference;

use difference::{Difference, Limit};

const LIMIT: Limit = Limit { steps: 4, bytes: 4 };

/// Of a picture in which these bytes are changed by so much
fn changed(changes: &[(usize, i16)]) -> Difference {
    let picture: Vec<u8> = (0..=255).collect();
    let mut other = picture.clone();
    for &(at, steps) in changes {
        other[at] = u8::try_from(i16::from(other[at]) + steps).unwrap();
    }
    let difference = Difference::between(&picture, &other);
    assert_eq!(difference, Difference::between(&other, &picture));
    difference
}

#[test]
fn differences_are_counted() {
    assert_eq!(changed(&[]), Difference::default());
    let some = changed(&[(3, 1), (7, -1), (90, 2), (91, -5), (255, -255)]);
    let expected = Difference {
        rounded: 2,
        more: 3,
        most: 255,
    };
    assert_eq!(some, expected);
}

#[test]
fn rounding_is_no_difference() {
    let all: Vec<_> = (0..255).map(|at| (at, 1)).collect();
    for limit in [Limit::default(), LIMIT] {
        assert!(changed(&[]).is_within(limit));
        assert!(changed(&all).is_within(limit));
    }
}

#[test]
fn nothing_else_may_differ_without_a_limit() {
    assert!(!changed(&[(100, 2)]).is_within(Limit::default()));
}

#[test]
fn a_limit_counts_for_steps_and_bytes() {
    let four = [(10, 4), (11, -4), (12, 2), (200, 3)];
    assert!(changed(&four).is_within(LIMIT));
    // Rounded ones do not count.
    assert!(changed(&[&four[..], &[(50, 1), (51, -1)]].concat()).is_within(LIMIT));
    // One more byte, or one more step
    assert!(!changed(&[&four[..], &[(50, 2)]].concat()).is_within(LIMIT));
    assert!(!changed(&[(10, 5)]).is_within(LIMIT));
}

#[test]
fn parts_count_together() {
    let (a, b) = (changed(&[(1, 1), (10, 2), (11, 3)]), changed(&[(20, -4)]));
    let both = a.and(b);
    assert_eq!(both, changed(&[(1, 1), (10, 2), (11, 3), (20, -4)]));
    assert!(both.is_within(LIMIT));
    assert!(!both.and(b).and(b).is_within(LIMIT));
}

#[test]
#[should_panic(expected = "pictures of the same size")]
fn a_part_is_not_the_whole() {
    Difference::between(&[1, 2, 3], &[1, 2]);
}
