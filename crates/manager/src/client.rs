//! The connections with other programs, each with two threads: one that reads, and
//! one that writes. [`crate::host`] decides what happens; nothing here can make it
//! wait, whatever a client does or does not do.

use crate::{
    api::{Answer, Caller, HostMessage, PROTOCOL, Request, RequestMessage, parse_request},
    assistants::{Gate, Look, Permitted, Visitor},
    running::Picture,
};
use std::{
    collections::VecDeque,
    io::{self, BufRead, BufReader, ErrorKind as Trouble, Read, Write},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use vblub_control::{
    ErrorKind, Line,
    local::{Closer, Connection, Listener},
    read_line, to_line,
};

const MAX_CLIENTS: usize = 16;
/// Of them, so that there is always a place for the person
const MAX_ASSISTANTS: usize = 8;
/// How soon assistants lose what is switched off
const TIME_PER_LOOK: Duration = Duration::from_millis(500);
/// Until `hello` is there as a whole
const TIME_TO_GREET: Duration = Duration::from_secs(5);
/// Requests of one client without an answer. Further ones stay unread.
const MAX_OPEN: usize = 32;
/// Bytes that wait for a client, besides one picture. Whoever leaves more unread
/// loses the connection.
const MAX_WAITING: usize = 1 << 20;
/// For what is left at the end, until the client has read it
const TIME_TO_FINISH: Duration = Duration::from_secs(2);
/// What a client may still send meanwhile
const MAX_IGNORED: u64 = 1 << 20;
/// After an error such as too many open files, which does not go away at once
const PAUSE: Duration = Duration::from_millis(500);

/// Never used twice
pub(crate) type ClientId = u64;

pub(crate) enum FromClient {
    /// They said `hello` with this number, and it was right.
    Came {
        outbox: Door,
        caller: Caller,
        id: u64,
    },
    /// It was decided a moment ago that they may.
    Asks(Box<Permitted>),
    /// Only from assistants, all the time: what they may still do
    May(Look),
    /// Follows on every `Came`.
    Gone,
}

/// Which lines replace an older one that nobody has read yet: the kind of the event,
/// and its machine
pub(crate) type Replaces = (u8, String);

struct Entry {
    bytes: Vec<u8>,
    replaces: Option<Replaces>,
    is_picture: bool,
}

#[derive(Default)]
struct Waiting {
    entries: VecDeque<Entry>,
    /// Without pictures
    bytes: usize,
    /// Requests without an answer
    open: usize,
    /// From the request until all of it was sent
    has_picture: bool,
    /// Nothing more comes, but what is here should still go out.
    is_finishing: bool,
    /// The client knows that it was the last.
    is_finished: bool,
    is_closed: bool,
}

/// What waits for a client
pub(crate) struct Outbox {
    waiting: Mutex<Waiting>,
    changed: Condvar,
    connection: Connection,
    /// For assistants: it takes out of refusals what they must not learn.
    gate: OnceLock<Arc<Gate>>,
}

impl Outbox {
    fn new(connection: Connection) -> Self {
        Self {
            waiting: Mutex::default(),
            changed: Condvar::new(),
            connection,
            gate: OnceLock::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().expect("nobody panics with it")
    }

    fn push(&self, mut waiting: MutexGuard<Waiting>, entry: Entry) {
        if waiting.is_closed || waiting.is_finishing {
            return;
        }
        if let Some(replaces) = &entry.replaces {
            let is_old = |old: &Entry| old.replaces.as_ref() == Some(replaces);
            if let Some(place) = waiting.entries.iter().position(is_old) {
                let old = waiting.entries.remove(place);
                waiting.bytes -= old.map_or(0, |old| old.bytes.len());
            }
        }
        if !entry.is_picture {
            waiting.bytes += entry.bytes.len();
        }
        let is_too_much = waiting.bytes > MAX_WAITING;
        waiting.entries.push_back(entry);
        drop(waiting);
        if is_too_much {
            self.close();
        } else {
            self.changed.notify_all();
        }
    }

    pub(crate) fn tell(&self, message: &HostMessage, replaces: Option<Replaces>) {
        let bytes = to_line(message).expect("texts and numbers");
        let entry = Entry {
            bytes,
            replaces,
            is_picture: false,
        };
        self.push(self.lock(), entry);
    }

    /// Exactly once for each request
    pub(crate) fn answer(&self, id: Option<u64>, answer: Answer) {
        let bytes = to_line(&HostMessage::Answer { id, answer }).expect("texts and numbers");
        let mut waiting = self.lock();
        waiting.open = waiting.open.saturating_sub(1);
        let entry = Entry {
            bytes,
            replaces: None,
            is_picture: false,
        };
        self.push(waiting, entry);
    }

    pub(crate) fn refuse(&self, id: Option<u64>, kind: ErrorKind, message: impl Into<String>) {
        let message = message.into();
        let message = match self.gate.get() {
            Some(gate) => gate.without_paths(&message),
            None => message,
        };
        self.answer(id, Answer::Error { kind, message });
    }

    /// Reserves the place for one. False if there is still another one. The answer
    /// has to be [`Outbox::answer_picture`].
    pub(crate) fn begin_picture(&self) -> bool {
        !std::mem::replace(&mut self.lock().has_picture, true)
    }

    pub(crate) fn answer_picture(&self, id: u64, picture: Result<Picture, (ErrorKind, String)>) {
        let picture = match picture {
            Ok(picture) => picture,
            Err((kind, message)) => {
                self.lock().has_picture = false;
                return self.refuse(Some(id), kind, message);
            }
        };
        let answer = Answer::Picture {
            width: picture.width,
            height: picture.height,
            bytes: picture.pixels.len(),
        };
        let id = Some(id);
        let mut bytes = to_line(&HostMessage::Answer { id, answer }).expect("texts and numbers");
        bytes.extend(picture.pixels);
        let mut waiting = self.lock();
        waiting.open = waiting.open.saturating_sub(1);
        let entry = Entry {
            bytes,
            replaces: None,
            is_picture: true,
        };
        self.push(waiting, entry);
    }

    /// Waits until the client may ask for something more. False if they are gone, or have
    /// to go.
    fn wait_for_room(&self) -> bool {
        let is_full = |waiting: &mut Waiting| {
            !waiting.is_closed && !waiting.is_finishing && waiting.open >= MAX_OPEN
        };
        let waiting = self.changed.wait_while(self.lock(), is_full);
        let mut waiting = waiting.expect("nobody panics with it");
        waiting.open += 1;
        !waiting.is_closed && !waiting.is_finishing
    }

    fn is_finishing(&self) -> bool {
        self.lock().is_finishing
    }

    /// Sends what is there until now, and nothing more. Whoever reads from the client has
    /// to [see them off](Self::see_off) then. In any case, the connection ends soon.
    fn finish(self: &Arc<Self>) {
        let mut waiting = self.lock();
        if waiting.is_closed || waiting.is_finishing {
            return;
        }
        waiting.is_finishing = true;
        drop(waiting);
        self.changed.notify_all();
        // The write itself has no time limit: after one, Windows does not promise
        // anything about a connection any more.
        let own = self.clone();
        let wait = move || {
            let is_open = |waiting: &mut Waiting| !waiting.is_closed;
            drop(
                own.changed
                    .wait_timeout_while(own.lock(), TIME_TO_FINISH, is_open),
            );
            own.close();
        };
        if !spawn("client end", wait) {
            self.close();
        }
    }

    /// Ends the connection after [`Outbox::finish`], once the client had everything: they
    /// end it, too, or a moment has passed.
    fn see_off(&self, input: impl Read) {
        let is_sending = |waiting: &mut Waiting| !waiting.is_finished && !waiting.is_closed;
        drop(self.changed.wait_while(self.lock(), is_sending));
        ignore_rest(input);
        self.close();
    }

    /// Waits until the connection has ended.
    pub(crate) fn wait_for_end(&self) {
        let is_open = |waiting: &mut Waiting| !waiting.is_closed;
        drop(self.changed.wait_while(self.lock(), is_open));
    }

    /// Whether the connection has ended, at the latest after this time
    fn ends_within(&self, time: Duration) -> bool {
        let is_open = |waiting: &mut Waiting| !waiting.is_closed;
        let result = self.changed.wait_timeout_while(self.lock(), time, is_open);
        result.expect("nobody panics with it").0.is_closed
    }

    /// Ends the connection now.
    fn close(&self) {
        let mut waiting = self.lock();
        waiting.is_closed = true;
        waiting.entries.clear();
        drop(waiting);
        self.changed.notify_all();
        self.connection.close();
    }

    /// Sends everything until the connection ends.
    fn send_all(&self, mut connection: Connection) {
        loop {
            let has_nothing = |waiting: &mut Waiting| {
                waiting.entries.is_empty() && !waiting.is_closed && !waiting.is_finishing
            };
            let waiting = self.changed.wait_while(self.lock(), has_nothing);
            let mut waiting = waiting.expect("nobody panics with it");
            // Without one, this is the end.
            let Some(entry) = waiting.entries.pop_front() else {
                if waiting.is_closed {
                    return;
                }
                connection.finish();
                waiting.is_finished = true;
                drop(waiting);
                return self.changed.notify_all();
            };
            if !entry.is_picture {
                waiting.bytes -= entry.bytes.len();
            }
            drop(waiting);
            let mut bytes = &entry.bytes[..];
            if entry.is_picture
                && let Some((last, others)) = bytes.split_last()
            {
                if connection.write_all(others).is_err() {
                    break;
                }
                // Before the client can have all of it, as it may ask for the next one then.
                self.lock().has_picture = false;
                bytes = std::slice::from_ref(last);
            }
            if connection.write_all(bytes).is_err() {
                break;
            }
        }
        self.close();
    }
}

/// The place of a client in the host. The connection ends with it, after everything
/// was sent, so nobody waits for a host that is gone.
pub(crate) struct Door(Arc<Outbox>);

impl std::ops::Deref for Door {
    type Target = Outbox;

    fn deref(&self) -> &Outbox {
        &self.0
    }
}

impl Door {
    pub(crate) fn outbox(&self) -> Arc<Outbox> {
        self.0.clone()
    }
}

impl Drop for Door {
    fn drop(&mut self) {
        self.0.finish();
    }
}

/// Reads until a moment, however slowly the bytes come.
struct Patient {
    connection: Connection,
    until: Option<Instant>,
}

impl Read for Patient {
    fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
        if let Some(until) = self.until {
            let time = until.saturating_duration_since(Instant::now());
            if time.is_zero() {
                return Err(Trouble::TimedOut.into());
            }
            self.connection.set_read_timeout(Some(time))?;
        }
        self.connection.read(to)
    }
}

/// Reads until the client ends the connection, too. If something of theirs was left when
/// it closes, Windows would take our last words away from them.
fn ignore_rest(input: impl Read) {
    _ = io::copy(&mut input.take(MAX_IGNORED), &mut io::sink());
}

/// Reads the first line. None if the connection has no future.
fn greet(input: &mut impl BufRead, outbox: &Outbox, gate: &Gate) -> Option<(Visitor, u64)> {
    let refuse = |id, kind, message: &str| {
        outbox.refuse(id, kind, message);
        None
    };
    let line = match read_line(input) {
        Ok(Line::Complete(line)) => line,
        Ok(Line::TooLong) => return refuse(None, ErrorKind::TooLong, "the line is too long"),
        Ok(Line::End) => return None,
        Err(_) => return refuse(None, ErrorKind::NotNow, "\"hello\" did not come in time"),
    };
    match parse_request(&line) {
        Ok(message) => match message.request {
            Request::Hello {
                protocol,
                caller,
                program,
            } if protocol == PROTOCOL => match gate.greet(caller, &program) {
                Ok(visitor) => Some((visitor, message.id)),
                Err(reason) => refuse(Some(message.id), ErrorKind::NotAllowed, &reason),
            },
            Request::Hello { protocol, .. } => {
                let text = format!(
                    "this is another version of vBlub (protocol {PROTOCOL}, not {protocol})"
                );
                refuse(Some(message.id), ErrorKind::Invalid, &text)
            }
            _ => refuse(Some(message.id), ErrorKind::NotNow, "\"hello\" comes first"),
        },
        Err(refusal) => refuse(refusal.id, refusal.kind, &refusal.message),
    }
}

/// Reads requests until the client is gone.
fn read_requests(
    input: &mut impl BufRead,
    outbox: &Outbox,
    decide: impl Fn(RequestMessage) -> Result<Permitted, (ErrorKind, String)>,
    ask: impl Fn(Permitted),
) {
    while outbox.wait_for_room() {
        match read_line(input) {
            Ok(Line::Complete(line)) => match parse_request(&line) {
                Ok(message) => {
                    let id = message.id;
                    match decide(message) {
                        Ok(permitted) => ask(permitted),
                        Err((kind, reason)) => outbox.refuse(Some(id), kind, reason),
                    }
                }
                Err(refusal) => outbox.refuse(refusal.id, refusal.kind, refusal.message),
            },
            Ok(Line::TooLong) => outbox.refuse(None, ErrorKind::TooLong, "the line is too long"),
            Ok(Line::End) | Err(_) => return,
        }
    }
}

/// Connections that have not said hello yet, the oldest first
#[derive(Clone, Default)]
struct Silent(Arc<Mutex<VecDeque<(ClientId, Connection)>>>);

impl Silent {
    fn lock(&self) -> MutexGuard<'_, VecDeque<(ClientId, Connection)>> {
        self.0.lock().expect("nobody panics with it")
    }

    fn add(&self, id: ClientId, connection: Connection) {
        self.lock().push_back((id, connection));
    }

    /// False if it is not among them any more
    fn remove(&self, id: ClientId) -> bool {
        let mut all = self.lock();
        let place = all.iter().position(|(other, _)| *other == id);
        place.is_some_and(|place| all.remove(place).is_some())
    }

    /// Ends the oldest one. False if there is none
    fn end_one(&self) -> bool {
        let oldest = self.lock().pop_front();
        oldest.is_some_and(|(_, connection)| {
            connection.close();
            true
        })
    }
}

/// A client who has to go, and does not know it yet
struct Leaving {
    outbox: Arc<Outbox>,
    input: BufReader<Patient>,
}

impl Leaving {
    fn new(outbox: Arc<Outbox>, mut input: BufReader<Patient>) -> Self {
        outbox.finish();
        input.get_mut().until = Some(Instant::now() + TIME_TO_FINISH);
        Self { outbox, input }
    }
}

/// Returns whoever still has to be seen off. They need no place for that.
fn serve(
    connection: Connection,
    gate: &Arc<Gate>,
    assistants: &Arc<AtomicUsize>,
    has_greeted: impl FnOnce() -> bool,
    tell: impl Fn(FromClient) + Clone + Send + 'static,
) -> Option<Leaving> {
    let outbox = Arc::new(Outbox::new(connection.clone()));
    let (to_send, writer) = (outbox.clone(), connection.clone());
    if !spawn("client writer", move || to_send.send_all(writer)) {
        return None;
    }
    let mut input = BufReader::new(Patient {
        connection,
        until: Some(Instant::now() + TIME_TO_GREET),
    });
    let Some((visitor, id)) = greet(&mut input, &outbox, gate) else {
        return Some(Leaving::new(outbox, input));
    };
    // Otherwise, its place went to somebody else a moment ago.
    if !has_greeted() {
        return Some(Leaving::new(outbox, input));
    }
    let caller = visitor.caller;
    if caller == Caller::Assistant {
        _ = outbox.gate.set(gate.clone());
    }
    let visitor = Arc::new(visitor);
    let _place = match caller {
        Caller::Person => None,
        Caller::Assistant => {
            let place = Place::take(assistants, MAX_ASSISTANTS);
            if place.is_none() {
                let message = format!("{MAX_ASSISTANTS} other assistants are connected already");
                outbox.refuse(Some(id), ErrorKind::NotNow, message);
                return Some(Leaving::new(outbox, input));
            }
            place
        }
    };
    input.get_mut().until = None;
    if input.get_ref().connection.set_read_timeout(None).is_err() {
        outbox.close();
        return None;
    }
    tell(FromClient::Came {
        outbox: Door(outbox.clone()),
        caller,
        id,
    });
    // Nobody uses anything without somebody who looks whether it is still allowed.
    if caller == Caller::Person || watch(&visitor, &outbox, gate, tell.clone()) {
        let decide = |message| gate.decide(&visitor, message);
        read_requests(&mut input, &outbox, decide, |permitted| {
            tell(FromClient::Asks(Box::new(permitted)));
        });
    }
    let leaving = if outbox.is_finishing() {
        Some(Leaving::new(outbox, input))
    } else {
        outbox.close();
        None
    };
    tell(FromClient::Gone);
    leaving
}

/// Tells what an assistant may do until its connection ends. False if nobody can
fn watch(
    visitor: &Arc<Visitor>,
    outbox: &Arc<Outbox>,
    gate: &Arc<Gate>,
    tell: impl Fn(FromClient) + Send + 'static,
) -> bool {
    let (visitor, outbox, gate) = (visitor.clone(), outbox.clone(), gate.clone());
    spawn("client rights", move || {
        while !outbox.ends_within(TIME_PER_LOOK) {
            tell(FromClient::May(gate.look(&visitor)));
        }
    })
}

/// False if the computer has no room for another thread.
fn spawn(name: &str, work: impl FnOnce() + Send + 'static) -> bool {
    let builder = thread::Builder::new().name(name.into());
    builder.spawn(work).is_ok()
}

/// One of [`MAX_CLIENTS`] or [`MAX_ASSISTANTS`]
struct Place(Arc<AtomicUsize>);

impl Place {
    fn take(taken: &Arc<AtomicUsize>, max: usize) -> Option<Self> {
        let more = |count: usize| (count < max).then_some(count + 1);
        let result = taken.try_update(Ordering::SeqCst, Ordering::SeqCst, more);
        result.is_ok().then(|| Self(taken.clone()))
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Takes everybody who comes until there is a None. An error is no reason to stop,
/// but it would come again at once.
fn take_all<T>(
    mut accept: impl FnMut() -> io::Result<Option<T>>,
    pause: Duration,
    mut take: impl FnMut(T),
) {
    loop {
        match accept() {
            Ok(Some(one)) => take(one),
            Ok(None) => return,
            Err(_) => thread::sleep(pause),
        }
    }
}

/// Others can come in for as long as this is there.
pub(crate) struct Open(Closer);

impl Drop for Open {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// Lets others come in from now on. `tell` is called on several threads.
pub(crate) fn listen(
    listener: Listener,
    gate: Arc<Gate>,
    tell: impl Fn(ClientId, FromClient) + Clone + Send + 'static,
) -> Result<Open, String> {
    let open = Open(listener.closer());
    let taken = Arc::new(AtomicUsize::new(0));
    let assistants = Arc::new(AtomicUsize::new(0));
    let leaving = Arc::new(AtomicUsize::new(0));
    let silent = Silent::default();
    let mut next = 0;
    let take = move |mut connection: Connection| {
        let mut place = Place::take(&taken, MAX_CLIENTS);
        // Whoever only comes and says nothing must not keep the others out.
        if place.is_none() && silent.end_one() {
            let until = Instant::now() + PAUSE;
            while place.is_none() && Instant::now() < until {
                thread::sleep(Duration::from_millis(2));
                place = Place::take(&taken, MAX_CLIENTS);
            }
        }
        let Some(place) = place else {
            let answer = Answer::Error {
                kind: ErrorKind::NotNow,
                message: format!("{MAX_CLIENTS} other programs are connected already"),
            };
            let line = to_line(&HostMessage::Answer { id: None, answer });
            // The first line always finds room, and nobody waits for it.
            _ = connection.set_write_timeout(Some(PAUSE));
            _ = connection.write_all(&line.expect("texts and numbers"));
            connection.finish();
            // If too many leave at once, some may not hear why.
            if let Some(place) = Place::take(&leaving, MAX_CLIENTS) {
                let until = Some(Instant::now() + TIME_TO_FINISH);
                spawn("client leaves", move || {
                    ignore_rest(Patient { connection, until });
                    drop(place);
                });
            }
            return;
        };
        next += 1;
        silent.add(next, connection.clone());
        let silent = silent.clone();
        let (id, tell) = (next, tell.clone());
        let (gate, assistants) = (gate.clone(), assistants.clone());
        let (known, leaving) = (silent.clone(), leaving.clone());
        let has_thread = spawn("client", move || {
            let tell = move |what| tell(id, what);
            let has_greeted = || silent.remove(id);
            let left = serve(connection, &gate, &assistants, has_greeted, tell);
            silent.remove(id);
            drop(place);
            if let Some(Leaving { outbox, input }) = left {
                let place = Place::take(&leaving, MAX_CLIENTS);
                // Without a place, this only waits until everything was sent.
                outbox.see_off(input.take(if place.is_some() { MAX_IGNORED } else { 0 }));
            }
        });
        if !has_thread {
            known.remove(id);
        }
    };
    let work = move || take_all(|| listener.accept(), PAUSE, take);
    if !spawn("clients", work) {
        return Err("this computer has no room for another thread".into());
    }
    Ok(open)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_while_waiting_are_no_busy_loop() {
        let mut results = vec![
            Ok(None),
            Ok(Some(2)),
            Err(io::Error::other("too many open files")),
            Err(io::Error::other("too many open files")),
            Ok(Some(1)),
        ];
        let pause = Duration::from_millis(30);
        let (start, mut taken) = (Instant::now(), vec![]);
        take_all(|| results.pop().unwrap(), pause, |one| taken.push(one));
        assert_eq!(taken, [1, 2]);
        assert!(start.elapsed() >= 2 * pause);
    }

    #[test]
    fn places_come_back() {
        let taken = Arc::default();
        let mut all: Vec<_> = (0..MAX_CLIENTS)
            .map(|_| Place::take(&taken, MAX_CLIENTS))
            .collect();
        assert!(all.iter().all(Option::is_some) && Place::take(&taken, MAX_CLIENTS).is_none());
        all.pop();
        assert!(Place::take(&taken, MAX_CLIENTS).is_some());
    }
}
