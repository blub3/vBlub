//! The way between a machine and a USB device of this computer: a socket whose
//! other end has the device. The machine gets its end with the request `plug-in`
//! and sees nothing else of the device.
//!
//! Each message has a head of 12 bytes: its kind, two small values, a zero, the
//! number of the order and the length of what follows, both as 32 bits with the
//! lowest byte first. The machine sends orders, and each of them except `Cancel`
//! gets one reply with its number, in any order. Whoever gets something else
//! closes the socket, and that unplugs the device.
//!
//! Both sides are careful: a guest may have taken over the machine, and nobody
//! knows who built the device.

use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};

const HEAD_BYTES: usize = 12;
const SETUP_BYTES: usize = 8;
/// The most that a USB request can carry. No transfer of a machine is as long.
pub const MAX_DATA: usize = u16::MAX as usize;
/// So many orders may wait for their replies, those that were taken back too.
pub const MAX_OPEN: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Speed {
    /// 1.5 Mbit/s
    Low,
    /// 12 Mbit/s
    Full,
    /// 480 Mbit/s
    High,
    /// Everything above
    Super,
    #[serde(other, skip_serializing)]
    Unknown,
}

/// What the device shall do. Endpoints are 1 to 15.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Order {
    /// A request on endpoint 0. If the first byte of `setup` has bit 7, the
    /// reply has data, at most as many as the last two say; otherwise `data`
    /// has exactly as many.
    Request {
        setup: [u8; SETUP_BYTES],
        data: Vec<u8>,
    },
    /// Requests that this computer's system has to know of
    Configure(u8),
    Interface {
        number: u8,
        setting: u8,
    },
    /// Here the number has 0x80 if the endpoint sends.
    ClearHalt {
        endpoint: u8,
    },
    Send {
        endpoint: u8,
        data: Vec<u8>,
    },
    Receive {
        endpoint: u8,
        length: usize,
    },
    /// Takes the order with this number back. It gets its reply nevertheless,
    /// with the data that came until then.
    Cancel(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The device refused.
    Stall,
    /// It did not answer, or the order was taken back.
    Silent,
}

/// What the device sent, or nothing for orders that send something to it
pub type Reply = Result<Vec<u8>, Failure>;

fn wrong(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

fn write(to: &mut impl Write, kind: [u8; 3], number: u32, parts: [&[u8]; 2]) -> io::Result<()> {
    let length = parts[0].len() + parts[1].len();
    let mut message = Vec::with_capacity(HEAD_BYTES + length);
    message.extend(kind);
    message.push(0);
    message.extend(number.to_le_bytes());
    message.extend((length as u32).to_le_bytes());
    message.extend(parts.concat());
    // At once, so that no half of it waits
    to.write_all(&message)
}

/// Kind and small values, number, and what follows
type Message = ([u8; 3], u32, Vec<u8>);

/// Returns None if the other side is gone.
fn read(from: &mut impl Read, max: usize) -> io::Result<Option<Message>> {
    let mut head = [0; HEAD_BYTES];
    let first = loop {
        match from.read(&mut head) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            result => break result?,
        }
    };
    if first == 0 {
        return Ok(None);
    }
    from.read_exact(&mut head[first..])?;
    let [a, b, c, zero, n0, n1, n2, n3, l0, l1, l2, l3] = head;
    let length = u32::from_le_bytes([l0, l1, l2, l3]) as usize;
    if zero != 0 || length > max {
        return Err(wrong("not a message about USB"));
    }
    let mut data = vec![0; length];
    from.read_exact(&mut data)?;
    Ok(Some((
        [a, b, c],
        u32::from_le_bytes([n0, n1, n2, n3]),
        data,
    )))
}

impl Order {
    pub fn write(&self, number: u32, to: &mut impl Write) -> io::Result<()> {
        let nothing = [&[][..]; 2];
        match self {
            Self::Request { setup, data } => write(to, [1, 0, 0], number, [setup, data]),
            Self::Configure(value) => write(to, [2, *value, 0], number, nothing),
            Self::Interface { number: a, setting } => write(to, [3, *a, *setting], number, nothing),
            Self::ClearHalt { endpoint } => write(to, [4, *endpoint, 0], number, nothing),
            Self::Send { endpoint, data } => write(to, [5, *endpoint, 0], number, [data, &[]]),
            Self::Receive { endpoint, length } => {
                let length = (*length as u32).to_le_bytes();
                write(to, [6, *endpoint, 0], number, [&length, &[]])
            }
            Self::Cancel(old) => write(to, [7, 0, 0], number, [&old.to_le_bytes(), &[]]),
        }
    }

    /// Reads the next one with its number. None if the machine is gone.
    pub fn read(from: &mut impl Read) -> io::Result<Option<(u32, Self)>> {
        let Some((kind, number, data)) = read(from, SETUP_BYTES + MAX_DATA)? else {
            return Ok(None);
        };
        let word = || data[..].try_into().map(u32::from_le_bytes);
        let is_endpoint = |endpoint| (1..=15).contains(&endpoint);
        let order = match kind {
            [1, 0, 0] => {
                let (setup, data) = data
                    .split_first_chunk()
                    .ok_or_else(|| wrong("half a request"))?;
                let length = u16::from_le_bytes([setup[6], setup[7]]);
                let sent = if setup[0] & 0x80 == 0 { length } else { 0 };
                if data.len() != usize::from(sent) {
                    return Err(wrong("a request with other data than it says"));
                }
                Self::Request {
                    setup: *setup,
                    data: data.to_vec(),
                }
            }
            [2, value, 0] if data.is_empty() => Self::Configure(value),
            [3, number, setting] if data.is_empty() => Self::Interface { number, setting },
            [4, endpoint, 0] if data.is_empty() && is_endpoint(endpoint & 0x7f) => {
                Self::ClearHalt { endpoint }
            }
            [5, endpoint, 0] if is_endpoint(endpoint) && data.len() <= MAX_DATA => {
                Self::Send { endpoint, data }
            }
            [6, endpoint, 0] if is_endpoint(endpoint) => match word() {
                Ok(length) if length as usize <= MAX_DATA => Self::Receive {
                    endpoint,
                    length: length as usize,
                },
                _ => return Err(wrong("an order for too much")),
            },
            [7, 0, 0] => Self::Cancel(word().map_err(|_| wrong("no number"))?),
            _ => return Err(wrong("an unknown order")),
        };
        Ok(Some((number, order)))
    }

    /// The most data that its reply may have
    pub fn reply_limit(&self) -> usize {
        match self {
            Self::Request { setup, .. } if setup[0] & 0x80 != 0 => {
                u16::from_le_bytes([setup[6], setup[7]]).into()
            }
            Self::Receive { length, .. } => *length,
            _ => 0,
        }
    }
}

pub fn write_reply(number: u32, reply: &Reply, to: &mut impl Write) -> io::Result<()> {
    match reply {
        Ok(data) => write(to, [0, 0, 0], number, [data, &[]]),
        Err(Failure::Stall) => write(to, [1, 0, 0], number, [&[]; 2]),
        Err(Failure::Silent) => write(to, [2, 0, 0], number, [&[]; 2]),
    }
}

/// Reads the next one with its number. None if the other side is gone.
pub fn read_reply(from: &mut impl Read) -> io::Result<Option<(u32, Reply)>> {
    let Some((kind, number, data)) = read(from, MAX_DATA)? else {
        return Ok(None);
    };
    let reply = match kind {
        [0, 0, 0] => Ok(data),
        [1, 0, 0] if data.is_empty() => Err(Failure::Stall),
        [2, 0, 0] if data.is_empty() => Err(Failure::Silent),
        _ => return Err(wrong("an unknown reply")),
    };
    Ok(Some((number, reply)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn orders() -> Vec<Order> {
        vec![
            Order::Request {
                setup: [0x80, 6, 0, 1, 0, 0, 18, 0],
                data: vec![],
            },
            Order::Request {
                setup: [0x21, 9, 0, 2, 0, 0, 3, 0],
                data: vec![1, 2, 3],
            },
            Order::Configure(1),
            Order::Interface {
                number: 2,
                setting: 3,
            },
            Order::ClearHalt { endpoint: 0x81 },
            Order::Send {
                endpoint: 2,
                data: vec![7; MAX_DATA],
            },
            Order::Receive {
                endpoint: 1,
                length: 8192,
            },
            Order::Cancel(0x0102_0304),
        ]
    }

    #[test]
    fn messages_arrive_as_they_were() {
        let mut way = vec![];
        for (number, order) in (0xffff_fffc..=u32::MAX).chain(0..).zip(orders()) {
            order.write(number, &mut way).unwrap();
        }
        let mut from = &way[..];
        for (number, order) in (0xffff_fffc..=u32::MAX).chain(0..).zip(orders()) {
            assert_eq!(Order::read(&mut from).unwrap(), Some((number, order)));
        }
        assert_eq!(Order::read(&mut from).unwrap(), None);

        let replies = [
            Ok(vec![]),
            Ok(vec![9; MAX_DATA]),
            Err(Failure::Stall),
            Err(Failure::Silent),
        ];
        way.clear();
        for reply in &replies {
            write_reply(5, reply, &mut way).unwrap();
        }
        let mut from = &way[..];
        for reply in replies {
            assert_eq!(read_reply(&mut from).unwrap(), Some((5, reply)));
        }
        assert_eq!(read_reply(&mut from).unwrap(), None);
    }

    #[test]
    fn head_is_fixed() {
        let mut way = vec![];
        let order = Order::Receive {
            endpoint: 1,
            length: 512,
        };
        order.write(0x0102, &mut way).unwrap();
        assert_eq!(way, [6, 1, 0, 0, 2, 1, 0, 0, 4, 0, 0, 0, 0, 2, 0, 0]);
    }

    #[test]
    fn wrong_messages_are_refused() {
        let message = |kind: [u8; 4], length: u32, data: &[u8]| {
            [&kind[..], &[0; 4], &length.to_le_bytes(), data].concat()
        };
        for bad in [
            message([0; 4], 0, &[]),
            message([8, 0, 0, 0], 0, &[]),
            message([2, 1, 0, 1], 0, &[]),
            message([2, 1, 1, 0], 0, &[]),
            message([2, 1, 0, 0], 1, &[0]),
            // Half a request, and those with too many or too few data
            message([1, 0, 0, 0], 7, &[0; 7]),
            message([1, 0, 0, 0], 9, &[0; 9]),
            message([1, 0, 0, 0], 8, &[0, 9, 0, 0, 0, 0, 1, 0]),
            message([1, 0, 0, 0], 9, &[0x80, 6, 0, 0, 0, 0, 1, 0, 0]),
            // Endpoints that do not exist
            message([4, 0x80, 0, 0], 0, &[]),
            message([5, 0, 0, 0], 0, &[]),
            message([5, 0x81, 0, 0], 0, &[]),
            message([6, 16, 0, 0], 4, &[0; 4]),
            // Too much, or no number
            message([6, 1, 0, 0], 4, &[0, 0, 1, 0]),
            message([6, 1, 0, 0], 0, &[]),
            message([7, 0, 0, 0], 3, &[0; 3]),
            message([5, 1, 0, 0], 0x1_0000, &[0; 0x1_0000]),
            message([5, 1, 0, 0], u32::MAX, &[]),
            // The end in the middle
            message([5, 1, 0, 0], 2, &[0]),
            vec![2, 0],
        ] {
            assert!(Order::read(&mut &bad[..]).is_err(), "{bad:?}");
        }
        for bad in [
            message([3, 0, 0, 0], 0, &[]),
            message([1, 0, 0, 0], 1, &[0]),
            message([0, 1, 0, 0], 0, &[]),
            message([0, 0, 0, 0], 0x1_0000, &[0; 0x1_0000]),
            message([0, 0, 0, 0], 2, &[0]),
        ] {
            assert!(read_reply(&mut &bad[..]).is_err());
        }
    }
}
