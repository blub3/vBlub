//! What others on the same bus can do

use super::*;

/// Everybody on the bus of the system may send news to one program alone, and write into
/// its head what they like, also the number of the question. The bus only checks answers.
#[test]
fn news_of_others_do_not_disturb() {
    const NEWS: u8 = 4;
    let mut long = from_bus(NEWS, 0, "", "ay", &[]);
    let size = LONGEST as u32 + 1;
    long[4..8].copy_from_slice(&(size + 4).to_le_bytes());
    long.extend(size.to_le_bytes());
    long.resize(long.len() + size as usize, 0);
    // From a computer that writes numbers the other way round, or says that it is one
    let mut other_order = from_bus(NEWS, 2, "", "s", &text("x"));
    other_order[0] = b'B';
    for at in [4, 12] {
        other_order[at..at + 4].reverse();
    }
    let mut strange_fields = from_bus(NEWS, 2, "", "s", &text("x"));
    strange_fields[18] = b'v';
    // It asks us something, as if we were a service.
    let question = from_bus(CALL, 2, "", "s", &text("x"));
    for (what, news) in [
        ("its order", other_order),
        ("its fields", strange_fields),
        ("its kind", question),
        ("its number", from_bus(NEWS, 2, "", "s", &text("x"))),
        ("its size", long),
    ] {
        let file = ask(vec![(news, 0), (file_at(0), 1)]).0;
        assert!(file.is_ok(), "{what}: {file:?}");
    }
}

/// News never bring the disk, even with a file and the right number.
#[test]
fn news_of_others_are_no_disk() {
    let news = from_bus(4, 2, "", "h", &0_u32.to_le_bytes());
    assert!(ask(vec![(news, 1)]).0.is_err());
}
