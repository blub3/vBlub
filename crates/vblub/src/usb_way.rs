//! The machine's side of the way to a USB device of this computer. The crate
//! `vblub-control` describes the messages.

use std::{
    fs::File,
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use vblub_control::usb::Speed;
use vblub_machine::Handed;

/// A device that is plugged in
pub struct PluggedIn {
    /// Its number, from the manager
    pub device: u32,
    pub port: usize,
    is_gone: Arc<AtomicBool>,
}

impl PluggedIn {
    pub fn new(device: u32, port: usize, is_gone: Arc<AtomicBool>) -> Self {
        Self {
            device,
            port,
            is_gone,
        }
    }

    /// Whether the other side closed the way, or sent nonsense
    pub fn is_gone(&self) -> bool {
        self.is_gone.load(Ordering::Relaxed)
    }
}

/// Makes a device from the open socket that leads to it. The other value tells
/// later when it is gone.
#[cfg(not(unix))]
pub fn connect(_: File, _: Speed) -> io::Result<(Handed, Arc<AtomicBool>)> {
    _ = Ordering::Relaxed;
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(unix)]
pub use way::connect;

#[cfg(unix)]
mod way {
    use super::*;
    use std::{
        collections::{BTreeMap, VecDeque},
        net::Shutdown,
        os::{fd::OwnedFd, unix::net::UnixStream},
        sync::mpsc::{self, Receiver, Sender},
        thread,
    };
    use vblub_control::usb::{self as messages, MAX_OPEN, read_reply};
    use vblub_machine::{Failure, Order, Remote, Reply};

    pub fn connect(file: File, speed: Speed) -> io::Result<(Handed, Arc<AtomicBool>)> {
        let speed = match speed {
            Speed::Low => vblub_machine::Speed::Low,
            Speed::Full => vblub_machine::Speed::Full,
            Speed::High => vblub_machine::Speed::High,
            Speed::Super => vblub_machine::Speed::Super,
            Speed::Unknown => return Err(io::Error::other("this speed is not known")),
        };
        let way = Way::new(UnixStream::from(OwnedFd::from(file)))?;
        let is_gone = way.is_gone.clone();
        Ok((Handed::new(speed, Box::new(way)), is_gone))
    }

    /// One thread writes and one reads, because the machine must not wait for
    /// the other side.
    struct Way {
        socket: UnixStream,
        orders: Sender<(u32, messages::Order)>,
        replies: Receiver<(u32, messages::Reply)>,
        /// Orders without a reply, and how much data it may have
        open: BTreeMap<u32, usize>,
        /// Orders that were too many
        refused: VecDeque<u32>,
        is_gone: Arc<AtomicBool>,
    }

    impl Way {
        fn new(socket: UnixStream) -> io::Result<Self> {
            let (mut from, mut to) = (socket.try_clone()?, socket.try_clone()?);
            let (orders, new_orders) = mpsc::channel::<(u32, messages::Order)>();
            // More wait in the socket.
            let (new_replies, replies) = mpsc::sync_channel(MAX_OPEN);
            let is_gone = Arc::new(AtomicBool::new(false));
            let gone = is_gone.clone();
            thread::Builder::new().spawn(move || {
                while let Ok(Some(reply)) = read_reply(&mut from) {
                    if new_replies.send(reply).is_err() {
                        break;
                    }
                }
                gone.store(true, Ordering::Relaxed);
                // Ends the other thread, too.
                _ = from.shutdown(Shutdown::Both);
            })?;
            thread::Builder::new().spawn(move || {
                for (number, order) in new_orders {
                    if order.write(number, &mut to).is_err() {
                        break;
                    }
                }
            })?;
            Ok(Self {
                socket,
                orders,
                replies,
                open: BTreeMap::new(),
                refused: VecDeque::new(),
                is_gone,
            })
        }

        fn close(&self) {
            self.is_gone.store(true, Ordering::Relaxed);
            _ = self.socket.shutdown(Shutdown::Both);
        }
    }

    impl Drop for Way {
        fn drop(&mut self) {
            self.close();
        }
    }

    fn message(order: Order) -> messages::Order {
        match order {
            Order::Request { setup, data } => messages::Order::Request { setup, data },
            Order::Configure(value) => messages::Order::Configure(value),
            Order::Interface { number, setting } => messages::Order::Interface { number, setting },
            Order::ClearHalt { endpoint } => messages::Order::ClearHalt { endpoint },
            Order::Send { endpoint, data } => messages::Order::Send { endpoint, data },
            Order::Receive { endpoint, length } => messages::Order::Receive { endpoint, length },
            Order::Cancel(old) => messages::Order::Cancel(old),
        }
    }

    impl Remote for Way {
        fn order(&mut self, number: u32, order: Order) {
            if let Order::Cancel(old) = order {
                // Its reply may be here already.
                if !self.open.contains_key(&old) {
                    return;
                }
            } else if self.open.len() >= MAX_OPEN {
                self.refused.push_back(number);
                return;
            }
            let order = message(order);
            if !matches!(order, messages::Order::Cancel(_)) {
                self.open.insert(number, order.reply_limit());
            }
            // If the thread is gone, the device is, too.
            _ = self.orders.send((number, order));
        }

        fn reply(&mut self) -> Option<(u32, Reply)> {
            if let Some(number) = self.refused.pop_front() {
                return Some((number, Err(Failure::Silent)));
            }
            let (number, reply) = self.replies.try_recv().ok()?;
            let limit = self.open.remove(&number);
            let is_right = limit.is_some_and(|limit| reply.as_ref().map_or(0, Vec::len) <= limit);
            if !is_right {
                self.close();
                return None;
            }
            let reply = reply.map_err(|failure| match failure {
                messages::Failure::Stall => Failure::Stall,
                messages::Failure::Silent => Failure::Silent,
            });
            Some((number, reply))
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::time::{Duration, Instant};
        use vblub_control::usb::write_reply;

        fn wait_for<T>(mut check: impl FnMut() -> Option<T>) -> T {
            let end = Instant::now() + Duration::from_secs(120);
            loop {
                if let Some(found) = check() {
                    return found;
                }
                assert!(Instant::now() < end, "it did not come");
                thread::sleep(Duration::from_millis(1));
            }
        }

        fn receive(length: usize) -> Order {
            Order::Receive {
                endpoint: 1,
                length,
            }
        }

        fn connected() -> (Way, UnixStream) {
            let (here, there) = UnixStream::pair().unwrap();
            (Way::new(here).unwrap(), there)
        }

        #[test]
        fn orders_and_replies_go_through() {
            let (mut way, mut device) = connected();
            way.order(1, receive(512));
            way.order(2, Order::Configure(1));
            way.order(3, Order::Cancel(1));
            // Nobody waits for that one.
            way.order(4, Order::Cancel(9));
            way.order(5, Order::ClearHalt { endpoint: 0x81 });
            let mut next = || messages::Order::read(&mut device).unwrap().unwrap();
            let expected = messages::Order::Receive {
                endpoint: 1,
                length: 512,
            };
            assert_eq!(next(), (1, expected));
            assert_eq!(next(), (2, messages::Order::Configure(1)));
            assert_eq!(next(), (3, messages::Order::Cancel(1)));
            assert_eq!(next(), (5, messages::Order::ClearHalt { endpoint: 0x81 }));
            for (number, reply) in [
                (2, Err(messages::Failure::Stall)),
                (1, Ok(vec![7; 512])),
                (5, Ok(vec![])),
            ] {
                write_reply(number, &reply, &mut device).unwrap();
            }
            assert_eq!(wait_for(|| way.reply()), (2, Err(Failure::Stall)));
            assert_eq!(wait_for(|| way.reply()), (1, Ok(vec![7; 512])));
            assert_eq!(wait_for(|| way.reply()), (5, Ok(vec![])));
            assert!(way.open.is_empty() && !way.is_gone.load(Ordering::Relaxed));
            drop(way);
            assert_eq!(messages::Order::read(&mut device).unwrap(), None);
        }

        #[test]
        fn a_device_that_does_not_read_stops_nobody() {
            let (mut way, device) = connected();
            for number in 0..100 {
                let data = vec![0; 8192];
                way.order(number, Order::Send { endpoint: 2, data });
            }
            assert_eq!(way.open.len(), MAX_OPEN);
            for number in MAX_OPEN as u32..100 {
                assert_eq!(way.reply(), Some((number, Err(Failure::Silent))));
            }
            assert_eq!(way.reply(), None);
            drop(device);
            wait_for(|| way.is_gone.load(Ordering::Relaxed).then_some(()));
        }

        #[test]
        fn nonsense_unplugs_the_device() {
            type Try = fn(&mut UnixStream) -> io::Result<()>;
            let tries: [Try; 4] = [
                // To an order that nobody gave, too long, no message, and the end
                |device| write_reply(2, &Ok(vec![]), device),
                |device| write_reply(1, &Ok(vec![0; 65]), device),
                |device| io::Write::write_all(device, &[0xff; 12]),
                |device| device.shutdown(Shutdown::Both),
            ];
            for bad in tries {
                let (mut way, mut device) = connected();
                way.order(1, receive(64));
                messages::Order::read(&mut device).unwrap();
                bad(&mut device).unwrap();
                wait_for(|| {
                    assert_eq!(way.reply(), None);
                    way.is_gone.load(Ordering::Relaxed).then_some(())
                });
                assert!(!matches!(messages::Order::read(&mut device), Ok(Some(_))));
            }
        }
    }
}
