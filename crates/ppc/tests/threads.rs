//! Two processors on one bus, each in a thread of its own.

mod support;
#[path = "support/together.rs"]
mod together;

use together::*;

#[test]
fn a_list_stays_whole() {
    assert!(list_stays_whole_at_the_worst_moment::<Interpreter>(true));
    // This is what the counters are for.
    assert!(!list_stays_whole_at_the_worst_moment::<Interpreter>(false));
    assert!(list_stays_whole::<Interpreter>(true, 100_000));
}

#[test]
fn nothing_is_counted_twice_or_lost() {
    const ROUNDS: u32 = 100_000;
    assert_eq!(count_together::<Interpreter>(ROUNDS), [2 * ROUNDS; 2]);
}

#[test]
fn sync_shows_stores_to_the_other() {
    let rounds = rounds_without_seeing_each_other::<Interpreter>("sync", 100_000);
    assert_eq!(rounds, 0);
}

#[test]
fn messages_come_in_order() {
    for _ in 0..10 {
        assert_eq!(messages_that_came_too_late::<Interpreter>(30_000), 0);
    }
}
