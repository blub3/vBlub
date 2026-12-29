//! One viewer. A thread listens to it, and another one sends it the picture, so that
//! a slow connection does not hold up its keys.

use crate::{
    Hands, Input, Shared, Stream, greeting,
    keys::Keys,
    lock,
    painter::{Encoding, Painter},
    pixels::{Area, FORMAT_BYTES, Format},
    short_in_tests,
};
use std::{
    io::{self, Error, ErrorKind, Read, Write},
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    sync::{Condvar, Mutex},
    thread,
    time::{Duration, Instant},
};

/// From the first byte of a message to its last one
const TIME_PER_MESSAGE: Duration = short_in_tests(10_000);
/// For a viewer to take one of these pieces, and how often that is looked at. A time
/// limit of the system does not do: it can begin again with every single byte.
const TIME_TO_TAKE: Duration = short_in_tests(30_000);
const PIECE: usize = 1 << 14;
const TIME_PER_CHECK: Duration = short_in_tests(5000);
/// The machine does not show more pictures either.
const TIME_PER_PICTURE: Duration = Duration::from_millis(33);
/// Between two looks for a new picture, while the viewer waits for one
const TIME_PER_LOOK: Duration = Duration::from_millis(5);
/// For the other side to hear that the connection ends
const TIME_TO_LEAVE: Duration = Duration::from_secs(1);

/// Names of encodings that count. A viewer has the ones it likes at the start.
const MAX_ENCODINGS: usize = 64;
const DESKTOP_SIZE: i32 = -223;
const MAX_CLIPBOARD: u32 = 1 << 20;
const LAST_PLACE: u32 = 32767;

/// Reads from a viewer, but never waits longer than allowed.
pub struct Ears<'a> {
    stream: &'a Stream,
    until: Option<Instant>,
}

impl<'a> Ears<'a> {
    pub fn new(stream: &'a Stream) -> Self {
        Self {
            stream,
            until: None,
        }
    }

    /// For everything from now on
    pub fn wait_at_most(&mut self, time: Duration) {
        self.until = Some(Instant::now() + time);
    }

    fn fill(&mut self, mut data: &mut [u8]) -> io::Result<()> {
        while !data.is_empty() {
            let time = self.until.map(|until| until.duration_since(Instant::now()));
            if time == Some(Duration::ZERO) {
                return Err(ErrorKind::TimedOut.into());
            }
            self.stream.set_read_timeout(time)?;
            match self.stream.read(data) {
                Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
                Ok(count) => data = &mut data[count..],
                // The time is looked at again.
                Err(error)
                    if matches!(
                        error.kind(),
                        ErrorKind::Interrupted | ErrorKind::WouldBlock | ErrorKind::TimedOut
                    ) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    pub fn read<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        let mut data = [0; N];
        self.fill(&mut data)?;
        Ok(data)
    }

    fn skip(&mut self, mut count: usize) -> io::Result<()> {
        let mut data = [0; 4096];
        while count > 0 {
            let part = count.min(data.len());
            self.fill(&mut data[..part])?;
            count -= part;
        }
        Ok(())
    }

    /// Waits for the first byte of a message as long as `goes_on` says.
    fn next_message(&mut self, goes_on: impl Fn() -> bool) -> io::Result<u8> {
        loop {
            self.wait_at_most(TIME_PER_CHECK);
            let result = self.read();
            // Also looked at if the other side says a lot
            if !goes_on() {
                return Err(ErrorKind::TimedOut.into());
            }
            match result {
                Ok([kind]) => {
                    self.wait_at_most(TIME_PER_MESSAGE);
                    return Ok(kind);
                }
                Err(error) if error.kind() == ErrorKind::TimedOut => {}
                Err(error) => return Err(error),
            }
        }
    }
}

/// Ends a connection so that the other side gets everything that was sent. If
/// something is unread at the end, a system can drop the connection instead, and
/// the other side may never hear of it.
pub fn say_goodbye(stream: &Stream) {
    stream.finish();
    let mut ears = Ears::new(stream);
    ears.wait_at_most(TIME_TO_LEAVE);
    // Until the other side has ended it, too
    _ = ears.skip(usize::MAX);
}

/// What the viewer has asked for
#[derive(Clone, Copy)]
struct Wish {
    area: Area,
    /// Parts of `area` that it has lost, not only what is new
    lost: Option<Area>,
}

/// Between the two threads
struct State {
    wish: Option<Wish>,
    format: Format,
    /// The viewer was not told the colours of the format yet.
    owes_table: bool,
    encoding: Encoding,
    knows_zlib: bool,
    knows_new_sizes: bool,
    /// Of the picture that the viewer has
    size: [u16; 2],
    /// Since when the viewer has not taken the piece that is being sent
    sending_since: Option<Instant>,
    is_over: bool,
}

struct Talk<'a> {
    stream: &'a Stream,
    state: Mutex<State>,
    changed: Condvar,
}

/// Returns when the connection has ended.
pub fn serve(shared: &Shared, number: u64, mut stream: &Stream) -> io::Result<()> {
    // Every update is sent as a whole anyway.
    stream.set_nodelay(true)?;
    let place = greeting::welcome(shared, number, stream)?;
    let painter = Painter::new(place.screen);
    let size = painter.size();
    let mut message = size.map(u16::to_be_bytes).concat();
    message.extend(Format::message());
    message.extend((place.name.len() as u32).to_be_bytes());
    message.extend(place.name.as_bytes());
    stream.write_all(&message)?;

    let talk = Talk {
        stream,
        state: Mutex::new(State {
            wish: None,
            format: Format::default(),
            owes_table: false,
            encoding: Encoding::default(),
            knows_zlib: false,
            knows_new_sizes: false,
            size,
            sending_since: None,
            is_over: false,
        }),
        changed: Condvar::new(),
    };
    let mut hands = place.hands;
    let keys = Keys::new(place.layout);
    thread::scope(|scope| {
        let paint = || {
            let result = catch_unwind(AssertUnwindSafe(|| talk.paint(painter)));
            // The viewer ends its side then, and the other thread hears of it.
            stream.finish();
            if talk.wait(TIME_TO_LEAVE) {
                stream.close();
            }
            result
        };
        let painting = thread::Builder::new()
            .name("vblub-vnc".into())
            .spawn_scoped(scope, paint)?;
        let listen = AssertUnwindSafe(|| talk.listen(hands.as_deref_mut(), keys));
        let listened = catch_unwind(listen);
        // First of all, nothing stays pressed.
        let released = catch_unwind(AssertUnwindSafe(|| {
            if let Some(hands) = &mut hands {
                hands.input(Input::Release);
            }
        }));
        lock(&talk.state).is_over = true;
        talk.changed.notify_all();
        // Also ends the wait for a slow viewer.
        stream.finish();
        let painted = painting.join().and_then(|result| result);
        for result in [listened, released.map(Ok), painted] {
            // Goes on until the end of this thread, where it is written down.
            if let Err(panic) = result {
                resume_unwind(panic);
            }
        }
        Ok(())
    })
}

fn u16_at(data: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([data[at], data[at + 1]])
}

impl Talk<'_> {
    /// Reads messages until one makes no sense, or the viewer is gone.
    fn listen(
        &self,
        mut hands: Option<&mut (dyn Hands + 'static)>,
        mut keys: Keys,
    ) -> io::Result<()> {
        let mut ears = Ears::new(self.stream);
        let mut buttons = 0;
        let mut input = |input| {
            if let Some(hands) = &mut hands {
                hands.input(input);
            }
        };
        loop {
            match ears.next_message(|| self.is_taking())? {
                0 => {
                    let data: [u8; 3 + FORMAT_BYTES] = ears.read()?;
                    let format = data[3..].try_into().expect("the length fits");
                    let format =
                        Format::parse(&format).ok_or_else(|| Error::other("unknown pixels"))?;
                    let mut state = lock(&self.state);
                    state.owes_table = format.needs_table;
                    state.format = format;
                }
                2 => {
                    let count = usize::from(u16_at(&ears.read::<3>()?, 1));
                    let (mut knows_zlib, mut knows_new_sizes) = (false, false);
                    let mut encoding = None;
                    for _ in 0..count.min(MAX_ENCODINGS) {
                        let number = i32::from_be_bytes(ears.read()?);
                        knows_zlib |= number == Encoding::Zlib as i32;
                        knows_new_sizes |= number == DESKTOP_SIZE;
                        // The one that the viewer likes best comes first.
                        encoding = encoding.or_else(|| Encoding::parse(number));
                    }
                    ears.skip(4 * count.saturating_sub(MAX_ENCODINGS))?;
                    let mut state = lock(&self.state);
                    state.knows_zlib = knows_zlib;
                    state.knows_new_sizes = knows_new_sizes;
                    state.encoding = encoding.unwrap_or_default();
                }
                3 => {
                    let data: [u8; 9] = ears.read()?;
                    let [x, y, width, height] =
                        [1, 3, 5, 7].map(|at| usize::from(u16_at(&data, at)));
                    let area = Area {
                        x,
                        y,
                        width,
                        height,
                    };
                    self.wish(area, data[0] == 0);
                }
                4 => {
                    let [pressed, _, _, keysym @ ..] = ears.read::<7>()?;
                    keys.set(u32::from_be_bytes(keysym), pressed != 0, &mut input);
                }
                5 => {
                    let data: [u8; 5] = ears.read()?;
                    let size = lock(&self.state).size;
                    let place = |at: usize, length: u16| {
                        let last = u32::from(length).saturating_sub(1).max(1);
                        let place = u32::from(u16_at(&data, at)).min(last);
                        (place * LAST_PLACE / last) as u16
                    };
                    input(Input::MovePointer {
                        x: place(1, size[0]),
                        y: place(3, size[1]),
                    });
                    press(buttons, data[0], &mut input);
                    buttons = data[0];
                }
                6 => {
                    let data: [u8; 7] = ears.read()?;
                    let [.., a, b, c, d] = data;
                    let length = u32::from_be_bytes([a, b, c, d]);
                    if length > MAX_CLIPBOARD {
                        return Err(Error::other("too much text"));
                    }
                    ears.skip(length as usize)?;
                }
                // Nobody knows where the next message would begin.
                _ => return Err(Error::other("unknown message")),
            }
        }
    }

    fn wish(&self, area: Area, is_lost: bool) {
        let mut state = lock(&self.state);
        let mut wish = Wish {
            area,
            lost: is_lost.then_some(area),
        };
        // One picture answers all wishes until then.
        if let Some(old) = state.wish {
            wish.join(&old);
        }
        state.wish = Some(wish);
        self.changed.notify_all();
    }

    /// Waits until the viewer has asked for something. False if the connection is
    /// over
    fn wait_for_wish(&self) -> bool {
        let has_nothing = |state: &mut State| state.wish.is_none() && !state.is_over;
        let state = self.changed.wait_while(lock(&self.state), has_nothing);
        state.is_ok_and(|state| !state.is_over)
    }

    /// False if the connection is over
    fn wait(&self, time: Duration) -> bool {
        let goes_on = |state: &mut State| !state.is_over;
        let state = lock(&self.state);
        let result = self.changed.wait_timeout_while(state, time, goes_on);
        result.is_ok_and(|(state, _)| !state.is_over)
    }

    /// False if the viewer does not take what is sent
    fn is_taking(&self) -> bool {
        let since = lock(&self.state).sending_since;
        since.is_none_or(|since| since.elapsed() < TIME_TO_TAKE)
    }

    fn send(&self, data: &[u8]) -> io::Result<()> {
        let mut stream = self.stream;
        for piece in data.chunks(PIECE) {
            lock(&self.state).sending_since = Some(Instant::now());
            stream.write_all(piece)?;
        }
        lock(&self.state).sending_since = None;
        Ok(())
    }

    /// Sends the picture whenever the viewer has asked for it.
    fn paint(&self, mut painter: Painter) -> io::Result<()> {
        let mut wish: Option<Wish> = None;
        let mut is_new = false;
        let mut last = None;
        loop {
            // The next one is made only if this viewer wants it, so nothing waits for
            // a slow one.
            if wish.is_none() && !self.wait_for_wish() {
                return Ok(());
            }
            if let Some(time) =
                last.map(|last: Instant| TIME_PER_PICTURE.saturating_sub(last.elapsed()))
                && !time.is_zero()
                && !self.wait(time)
            {
                return Ok(());
            }
            let (format, encoding, owes_table, knows_new_sizes, size) = {
                let mut state = lock(&self.state);
                if let Some(mut new) = state.wish.take() {
                    if let Some(lost) = &new.lost.take() {
                        painter.lose(lost);
                    }
                    if let Some(old) = &wish {
                        new.join(old);
                    }
                    wish = Some(new);
                    is_new = true;
                }
                let owes_table = std::mem::take(&mut state.owes_table);
                let encoding = match state.encoding {
                    Encoding::Zrle if !state.format.is_doubtful => Encoding::Zrle,
                    Encoding::Zrle if state.knows_zlib => Encoding::Zlib,
                    _ => Encoding::Raw,
                };
                (
                    state.format.clone(),
                    encoding,
                    owes_table,
                    state.knows_new_sizes,
                    state.size,
                )
            };
            is_new |= painter.look();
            let Some(wanted) = &wish else {
                continue;
            };
            if owes_table {
                // A kind of message, nothing, the first number, and how many follow
                self.send(&[&[1, 0, 0, 0, 1, 0][..], &Format::table()].concat())?;
            }
            if painter.size() != size {
                if !knows_new_sizes {
                    return Err(Error::other("the viewer has a picture of another size"));
                }
                let new = painter.size();
                let size = new.map(u16::to_be_bytes).concat();
                let start = [0, 0, 0, 1, 0, 0, 0, 0];
                self.send(&[&start[..], &size, &DESKTOP_SIZE.to_be_bytes()].concat())?;
                lock(&self.state).size = new;
                painter.lose_all();
                (wish, last) = (None, Some(Instant::now()));
                continue;
            }
            // Nothing is compared while neither the picture nor the wish is new.
            let changes = if std::mem::take(&mut is_new) {
                painter.find_changes(&wanted.area)
            } else {
                vec![]
            };
            if changes.is_empty() && !wanted.area.is_empty() {
                if !self.wait(TIME_PER_LOOK) {
                    return Ok(());
                }
                continue;
            }
            wish = None;
            let [high, low] = (changes.len() as u16).to_be_bytes();
            self.send(&[0, 0, high, low])?;
            for area in changes {
                self.send(painter.paint(area, &format, encoding))?;
            }
            // What is new outside of what was asked for is found with the next wish.
            last = Some(Instant::now());
        }
    }
}

impl Wish {
    fn join(&mut self, old: &Self) {
        self.area = self.area.with(&old.area);
        self.lost = match (self.lost, old.lost) {
            (Some(one), Some(two)) => Some(one.with(&two)),
            (one, two) => one.or(two),
        };
    }
}

/// Passes on what changed between two states of the buttons. The wheel is the
/// fourth and fifth one.
fn press(old: u8, new: u8, input: &mut impl FnMut(Input)) {
    for (bit, button) in [(0, 0), (1, 2), (2, 1)] {
        let is_pressed = |buttons: u8| buttons >> bit & 1 != 0;
        if is_pressed(old) != is_pressed(new) {
            let pressed = is_pressed(new);
            input(Input::Button { button, pressed });
        }
    }
    for (bit, steps) in [(3, 1), (4, -1)] {
        if new & !old & 1 << bit != 0 {
            input(Input::Scroll { steps });
        }
    }
}
