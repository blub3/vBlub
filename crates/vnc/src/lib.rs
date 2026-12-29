//! Shows a machine's screen to VNC viewers, and passes their keys and pointer on.
//! The protocol is RFB (RFC 6143).
//!
//! Whoever comes is a stranger, also on this computer. So this crate knows nothing
//! of machines: a [`Desk`] gives it a screen to look at and something to pass input
//! to, and only once somebody knew the password. There is no way from here to
//! discs, settings or saved states.
//!
//! Nothing is encrypted, and the password is only good against guessing. Whoever
//! records a connection can read everything in it. So it listens on 127.0.0.1 only;
//! others come through a tunnel, such as that of SSH.

mod des;
mod greeting;
mod keys;
mod painter;
mod password;
mod pixels;
mod viewer;
mod zrle;

pub use keys::{Layout, Stroke};
pub use password::Password;
use std::{
    collections::BTreeMap,
    io::{self, Error, ErrorKind},
    net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use vblub_control::closing::Closable;

/// The connection with somebody who came
type Stream = Closable<TcpStream>;

/// Those who did not give the password yet. A new one replaces the oldest, so that
/// nobody can keep others out by saying nothing.
const MAX_STRANGERS: usize = 16;
/// Those who did, for each machine
pub const MAX_VIEWERS: usize = 4;
/// With those that are just ending
const MAX_THREADS: usize = 64;
/// Between two answers that are looked at, whoever they come from. All possible
/// passwords would take longer than anybody lives, and somebody who only waits
/// stops nobody.
const TIME_PER_ANSWER: Duration = short_in_tests(100);
/// For connections to end, when the server does
const TIME_TO_END: Duration = Duration::from_secs(3);

/// Milliseconds. The tests wait for everything that takes long. Still, a busy
/// computer can stop for a second, and then nobody may be sent away.
const fn short_in_tests(time: u64) -> Duration {
    Duration::from_millis(if cfg!(test) { time / 3 } else { time })
}

/// What is on a screen
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Picture {
    /// Both are 0 if the screen is off.
    pub width: usize,
    pub height: usize,
    /// Row by row from the top left; red, green and blue in the lower 24 bits. The
    /// others can be anything.
    pub pixels: Vec<u32>,
}

/// The view of one viewer
pub trait Screen: Send {
    /// Copies the picture if there is a new one since the last call, and returns
    /// whether there was. If not, `picture` can hold anything afterwards. Is called
    /// often, so it should be quick if there is nothing new.
    fn look(&mut self, picture: &mut Picture) -> bool;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    /// A number from the keyboard page of the USB usage tables. The power key is never
    /// one of them.
    Key { usage: u8, pressed: bool },
    /// From 0 at the left and upper edge to 32767 at the others
    MovePointer { x: u16, y: u16 },
    /// 0 is the left, 1 the right, 2 the middle one.
    Button { button: u8, pressed: bool },
    /// Positive steps scroll up.
    Scroll { steps: i8 },
    /// Everything that this viewer still holds; always the last one
    Release,
}

/// Takes what one viewer does. If it waits, the viewer does, too.
pub trait Hands: Send {
    fn input(&mut self, input: Input);
}

/// What somebody gets who knew the password
pub struct Place {
    /// What the viewer writes above its window
    pub name: String,
    pub screen: Box<dyn Screen>,
    /// None if they may only look
    pub hands: Option<Box<dyn Hands>>,
    /// Of the keyboard, as it is set in the guest
    pub layout: Layout,
}

/// Something that a person may want to know
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum News {
    /// So many look at the machine now.
    Viewers(usize),
    WrongPassword,
    /// A connection ended because of a mistake in this program.
    Failed,
}

/// The machine, for its viewers. The functions are called on different threads.
pub trait Desk: Send + Sync {
    /// None if there is no machine any more
    fn sit_down(&self) -> Option<Place>;

    fn tell(&self, news: News);
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Stage {
    Greeting,
    /// The viewer may have to ask a person for the password.
    Answering,
    SignedIn,
    /// It was sent away, or its connection ends.
    Leaving,
}

struct Guest {
    stage: Stage,
    stream: Arc<Stream>,
}

#[derive(Default)]
struct Guests {
    last_number: u64,
    all: BTreeMap<u64, Guest>,
    is_closed: bool,
}

impl Guests {
    fn count(&self, is_counted: impl Fn(Stage) -> bool) -> usize {
        let stages = self.all.values().map(|guest| guest.stage);
        stages.filter(|stage| is_counted(*stage)).count()
    }

    fn viewers(&self) -> usize {
        self.count(|stage| stage == Stage::SignedIn)
    }

    /// Makes sure that one more stranger can come.
    fn make_room(&mut self) {
        let is_stranger = |stage| stage < Stage::SignedIn;
        if self.count(is_stranger) < MAX_STRANGERS {
            return;
        }
        let strangers = self.all.iter_mut();
        let strangers = strangers.filter(|(_, guest)| is_stranger(guest.stage));
        // Rather one who said nothing than one who is asked for the password
        if let Some((_, guest)) = strangers.min_by_key(|(number, guest)| (guest.stage, **number)) {
            guest.stage = Stage::Leaving;
            guest.stream.close();
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // A thread that failed left nothing half done in what we lock.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Shared {
    desk: Box<dyn Desk>,
    password: Password,
    guests: Mutex<Guests>,
    /// Somebody has left.
    left: Condvar,
    /// When the next answer may be looked at
    next_answer: Mutex<Instant>,
}

impl Shared {
    /// False if this one was sent away meanwhile
    fn set_stage(&self, number: u64, stage: Stage) -> bool {
        let mut guests = lock(&self.guests);
        let guest = guests.all.get_mut(&number);
        let Some(guest) = guest.filter(|guest| guest.stage != Stage::Leaving) else {
            return false;
        };
        guest.stage = stage;
        true
    }

    /// Waits until an answer may be looked at. Those who were sent away do not count
    /// any more, so that the others get their turn soon. False for them
    fn wait_for_turn(&self, number: u64) -> bool {
        loop {
            if !self.set_stage(number, Stage::Answering) {
                return false;
            }
            let mut next = lock(&self.next_answer);
            let now = Instant::now();
            if *next <= now {
                *next = now + TIME_PER_ANSWER;
                return true;
            }
            let time = *next - now;
            drop(next);
            thread::sleep(time);
        }
    }

    /// Whether there is a place for one more viewer
    fn sign_in(&self, number: u64) -> bool {
        let count = {
            let mut guests = lock(&self.guests);
            let count = guests.viewers() + 1;
            let guest = guests.all.get_mut(&number);
            let guest = guest.filter(|guest| guest.stage != Stage::Leaving);
            let (Some(guest), true) = (guest, count <= MAX_VIEWERS) else {
                return false;
            };
            guest.stage = Stage::SignedIn;
            count
        };
        self.desk.tell(News::Viewers(count));
        true
    }

    /// Everything about one connection, on its thread
    fn serve(&self, number: u64, stream: &Stream) {
        let serve = || viewer::serve(self, number, stream);
        // An error only says that the viewer is gone or makes no sense.
        let has_failed = catch_unwind(AssertUnwindSafe(serve)).is_err();
        let viewers = {
            let mut guests = lock(&self.guests);
            let guest = guests.all.get_mut(&number);
            let old = guest.map(|guest| std::mem::replace(&mut guest.stage, Stage::Leaving));
            let was_viewer = old == Some(Stage::SignedIn);
            (was_viewer && !guests.is_closed).then(|| guests.viewers())
        };
        if has_failed {
            self.desk.tell(News::Failed);
        }
        if let Some(viewers) = viewers {
            self.desk.tell(News::Viewers(viewers));
        }
        viewer::say_goodbye(stream);
        lock(&self.guests).all.remove(&number);
        self.left.notify_all();
    }

    fn admit(self: &Arc<Self>, stream: TcpStream) {
        let stream = Arc::new(Closable::new(stream));
        let mut guests = lock(&self.guests);
        if guests.is_closed || guests.all.len() >= MAX_THREADS {
            return;
        }
        guests.make_room();
        guests.last_number += 1;
        let number = guests.last_number;
        let guest = Guest {
            stage: Stage::Greeting,
            stream: stream.clone(),
        };
        let own = self.clone();
        let thread = thread::Builder::new().name("vblub-vnc".into());
        // It waits for the lock before it looks for itself.
        if thread.spawn(move || own.serve(number, &stream)).is_ok() {
            guests.all.insert(number, guest);
        }
    }

    fn is_closed(&self) -> bool {
        lock(&self.guests).is_closed
    }
}

/// Lets viewers come until it goes away. Then their connections end.
pub struct Server {
    shared: Arc<Shared>,
    address: SocketAddrV4,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    /// Listens at this port of 127.0.0.1, or at any free one if it is 0.
    pub fn open(port: u16, password: Password, desk: Box<dyn Desk>) -> io::Result<Self> {
        /// Nothing on the way can take time.
        const TIME: Duration = Duration::from_millis(200);
        let address = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
        // Some systems let us listen beside a program that listens on all addresses.
        if port != 0 && TcpStream::connect_timeout(&address.into(), TIME).is_ok() {
            return Err(Error::from(ErrorKind::AddrInUse));
        }
        let listener = TcpListener::bind(address)?;
        let address = SocketAddrV4::new(Ipv4Addr::LOCALHOST, listener.local_addr()?.port());
        let shared = Arc::new(Shared {
            desk,
            password,
            guests: Mutex::default(),
            left: Condvar::new(),
            next_answer: Mutex::new(Instant::now()),
        });
        let own = shared.clone();
        let listen = move || {
            loop {
                let result = listener.accept();
                if own.is_closed() {
                    return;
                }
                match result {
                    Ok((stream, _)) => own.admit(stream),
                    // For example, too many files are open. That can end.
                    Err(_) => thread::sleep(Duration::from_millis(100)),
                }
            }
        };
        let thread = thread::Builder::new().name("vblub-vnc".into());
        Ok(Self {
            shared,
            address,
            thread: Some(thread.spawn(listen)?),
        })
    }

    pub fn port(&self) -> u16 {
        self.address.port()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let mut guests = lock(&self.shared.guests);
        guests.is_closed = true;
        guests.all.values().for_each(|guest| guest.stream.close());
        drop(guests);
        // Ends the wait for the next one.
        let is_awake = TcpStream::connect_timeout(&self.address.into(), TIME_TO_END).is_ok();
        if let Some(thread) = self.thread.take().filter(|_| is_awake) {
            _ = thread.join();
        }
        // So that nothing is pressed any more, and nobody looks at the screen.
        let guests = lock(&self.shared.guests);
        let is_busy = |guests: &mut Guests| !guests.all.is_empty();
        let left = &self.shared.left;
        drop(left.wait_timeout_while(guests, TIME_TO_END, is_busy));
    }
}

#[cfg(test)]
mod tests;
