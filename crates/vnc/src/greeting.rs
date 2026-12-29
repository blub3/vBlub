//! What happens until somebody has given the password

use crate::{News, Place, Shared, Stage, Stream, password, short_in_tests, viewer::Ears};
use std::{
    io::{self, Error, Write},
    thread,
    time::Duration,
};

/// For what the program of a viewer answers alone
const TIME_TO_GREET: Duration = short_in_tests(10_000);
/// A person may have to type the password first.
const TIME_TO_ANSWER: Duration = Duration::from_secs(120);
/// Until somebody hears that the answer was wrong
const TIME_AFTER_WRONG: Duration = short_in_tests(1000);

const VERSION: &[u8; 12] = b"RFB 003.008\n";
const VERSION_BYTES: usize = VERSION.len();
/// "VNC Authentication". There is no way in without a password.
const WITH_PASSWORD: u8 = 2;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Version {
    /// Also for versions that nobody knows (RFC 6143, section 6). The viewer of
    /// macOS answers with this one.
    V3,
    V7,
    V8,
}

fn parse_version(text: &[u8; VERSION_BYTES]) -> Option<Version> {
    let numbers = text.strip_prefix(b"RFB ")?.strip_suffix(b"\n")?;
    let (major, minor) = (numbers.get(..3)?, numbers.strip_prefix(&numbers[..3])?);
    let minor = minor.strip_prefix(b".")?;
    let is_number = |text: &[u8]| text.iter().all(u8::is_ascii_digit);
    if !is_number(major) || !is_number(minor) {
        return None;
    }
    Some(match (major, minor) {
        (b"003", b"007") => Version::V7,
        (b"003", b"008") => Version::V8,
        _ => Version::V3,
    })
}

/// Tells whether the viewer may go on.
fn send_result(mut stream: &Stream, version: Version, refusal: Option<&str>) -> io::Result<()> {
    let mut message = u32::from(refusal.is_some()).to_be_bytes().to_vec();
    if let (Some(reason), Version::V8) = (refusal, version) {
        message.extend((reason.len() as u32).to_be_bytes());
        message.extend(reason.as_bytes());
    }
    stream.write_all(&message)
}

/// Lets somebody in who knows the password, and nobody else. Says nothing about the
/// machine before.
pub fn welcome(shared: &Shared, number: u64, mut stream: &Stream) -> io::Result<Place> {
    let sent_away = || Error::other("others came");
    let mut ears = Ears::new(stream);
    ears.wait_at_most(TIME_TO_GREET);
    stream.write_all(VERSION)?;
    let version = parse_version(&ears.read()?).ok_or_else(|| Error::other("no viewer"))?;
    if version == Version::V3 {
        stream.write_all(&u32::from(WITH_PASSWORD).to_be_bytes())?;
    } else {
        stream.write_all(&[1, WITH_PASSWORD])?;
        if ears.read()? != [WITH_PASSWORD] {
            return Err(Error::other("another way in"));
        }
    }

    let challenge = password::random()?;
    stream.write_all(&challenge)?;
    if !shared.set_stage(number, Stage::Answering) {
        return Err(sent_away());
    }
    ears.wait_at_most(TIME_TO_ANSWER);
    let answer = ears.read()?;
    // The same for right and wrong ones, so that nobody learns anything from the
    // time.
    if !shared.wait_for_turn(number) {
        return Err(sent_away());
    }
    if !shared.password.is_right(&challenge, &answer) {
        shared.desk.tell(News::WrongPassword);
        thread::sleep(TIME_AFTER_WRONG);
        send_result(stream, version, Some("the password is wrong"))?;
        return Err(Error::other("wrong password"));
    }
    if !shared.sign_in(number) {
        send_result(stream, version, Some("too many others look at it"))?;
        return Err(Error::other("too many viewers"));
    }
    let Some(place) = shared.desk.sit_down() else {
        send_result(stream, version, Some("the machine is not there any more"))?;
        return Err(Error::other("no machine"));
    };
    send_result(stream, version, None)?;
    ears.wait_at_most(TIME_TO_GREET);
    // Whether others may stay. They do, whatever it says.
    let [_] = ears.read()?;
    Ok(place)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_read() {
        for (text, expected) in [
            (b"RFB 003.003\n", Some(Version::V3)),
            (b"RFB 003.005\n", Some(Version::V3)),
            (b"RFB 003.007\n", Some(Version::V7)),
            (b"RFB 003.008\n", Some(Version::V8)),
            (b"RFB 003.889\n", Some(Version::V3)),
            (b"RFB 004.008\n", Some(Version::V3)),
            (b"RFB 003,008\n", None),
            (b"RFB 003.008 ", None),
            (b"RFB  03.008\n", None),
            (b"GET / HTTP/1", None),
        ] {
            assert!(parse_version(text) == expected, "{text:?}");
        }
    }
}
