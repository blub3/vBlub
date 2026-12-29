//! AFP over TCP: 16 bytes in front of each request and answer. The folder is
//! read on a thread of its own, because the machine must not wait for it.

use crate::{
    folder::Folder,
    session::{Answer, GUEST_LOGIN, SERVER_NAME, Session, VERSION, put_string},
};
use std::{
    collections::{BTreeMap, VecDeque},
    io::{self, ErrorKind, Read, Write},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc::{Receiver, Sender, TryRecvError, channel},
    },
    thread,
    time::{Duration, Instant},
};
use vblub_net::{Service, Stream};

/// Where guests look for AFP
pub const PORT: u16 = 548;

const HEADER: usize = 16;
/// The longest data of a request. The guest is told.
const MAX_REQUEST: usize = 128 << 10;
/// A guest can take that for the data of a file alone, without the command.
const MAX_COMMAND: usize = 64;
/// While so many requests wait for the folder, or so many answers of a
/// connection are not fetched, the guest has to wait with the next one.
const MAX_WAITING: usize = 8;
/// It asks from time to time whether the other side is still there.
const TICKLE_TIME: Duration = Duration::from_secs(30);

const CLOSE_SESSION: u8 = 1;
const COMMAND: u8 = 2;
const GET_STATUS: u8 = 3;
const OPEN_SESSION: u8 = 4;
const TICKLE: u8 = 5;
const WRITE: u8 = 6;

/// What the server can: TCP, and nothing of the rest
const FLAGS: u16 = 0x20;

type Message = Vec<u8>;

/// To the thread of the folder. A connection exists there from its first request
/// on. So a guest that connects again and again leaves nothing behind.
enum Job {
    Request {
        header: [u8; HEADER],
        data: Vec<u8>,
        /// Comes with the first request.
        answers: Option<Sender<Message>>,
    },
    /// Only after a request, so there are not many of them either
    End,
}

/// The way to that thread
#[derive(Clone)]
struct Jobs {
    /// With the number of the connection
    sender: Sender<(u64, Job)>,
    /// Requests of all connections that are not answered yet, also of those
    /// that are gone
    waiting: Arc<AtomicUsize>,
}

/// Shares a folder with a guest that finds this at [`PORT`].
pub struct Server {
    jobs: Jobs,
    connections: u64,
}

impl Server {
    pub fn new(folder: Box<dyn Folder>) -> io::Result<Self> {
        let (sender, inbox) = channel();
        let waiting = Arc::new(AtomicUsize::new(0));
        let jobs = Jobs {
            sender,
            waiting: waiting.clone(),
        };
        // It ends when the server and all connections are gone.
        let builder = thread::Builder::new().name("shared folder".into());
        builder.spawn(move || work(folder, &inbox, &waiting))?;
        Ok(Self {
            jobs,
            connections: 0,
        })
    }
}

impl Service for Server {
    fn accept(&mut self) -> Box<dyn Stream> {
        self.connections += 1;
        Box::new(Connection::new(self.connections, self.jobs.clone()))
    }
}

fn work(mut folder: Box<dyn Folder>, jobs: &Receiver<(u64, Job)>, waiting: &AtomicUsize) {
    let mut sessions: BTreeMap<u64, (Sender<Message>, Session)> = BTreeMap::new();
    for (number, job) in jobs {
        let Job::Request {
            header,
            data,
            answers,
        } = job
        else {
            sessions.remove(&number);
            continue;
        };
        if let Some(answers) = answers {
            sessions.insert(number, (answers, Session::default()));
        }
        // Otherwise its session has ended since it asked.
        if let Some((answers, session)) = sessions.get_mut(&number) {
            let was_logged_in = session.is_logged_in();
            let answer = session.answer(&mut *folder, &data);
            // If it is gone, its end comes next.
            _ = answers.send(message(header, answer));
            if session.is_logged_in() && !was_logged_in {
                // A guest that started again does not come back to its old
                // session. The connection ends without its sender.
                sessions.retain(|other, (_, session)| *other == number || !session.is_logged_in());
            }
        }
        waiting.fetch_sub(1, Ordering::Relaxed);
    }
}

/// The answer to the request with this header
fn message(request: [u8; HEADER], answer: Answer) -> Message {
    let (code, data) = match answer {
        Ok(data) => (0, data),
        Err(failure) => (failure.code as i32, failure.data),
    };
    let [_, command, first, second, ..] = request;
    let mut message = vec![1, command, first, second];
    message.extend(code.to_be_bytes());
    message.extend((data.len() as u32).to_be_bytes());
    message.extend([0; 4]);
    message.extend(data);
    message
}

/// What everybody can ask before the login: the name, versions and logins. The
/// places of these stand in front.
fn status() -> Vec<u8> {
    let mut status = vec![0; 8];
    let put_place = |status: &mut Vec<u8>, at: usize| {
        let place = status.len() as u16;
        status[at..at + 2].copy_from_slice(&place.to_be_bytes());
    };
    status.extend(FLAGS.to_be_bytes());
    put_string(&mut status, SERVER_NAME.as_bytes());
    status.resize(status.len().next_multiple_of(2), 0);
    let more = status.len();
    // No signature, and the place of the addresses
    status.extend([0; 4]);
    put_place(&mut status, 0);
    put_string(&mut status, SERVER_NAME.as_bytes());
    for (at, text) in [(2, VERSION), (4, GUEST_LOGIN)] {
        put_place(&mut status, at);
        status.push(1);
        put_string(&mut status, text.as_bytes());
    }
    // One address of 6 bytes, which is an IPv4 one
    put_place(&mut status, more + 2);
    status.extend([1, 6, 1]);
    status.extend(ADDRESS);
    status
}

const ADDRESS: [u8; 4] = vblub_net::WithService::<vblub_net::Isolated>::ADDRESS;

struct Connection {
    number: u64,
    jobs: Jobs,
    /// For the thread of the folder, until the first request goes there
    answer: Option<Sender<Message>>,
    answers: Receiver<Message>,
    /// A part of a request
    incoming: Vec<u8>,
    outgoing: VecDeque<u8>,
    /// Requests without an answer
    waiting: usize,
    /// The guest has opened a session.
    is_open: bool,
    /// Nothing more comes from us.
    is_over: bool,
    tickles: u16,
    /// When we sent something last
    spoken: Instant,
}

impl Connection {
    fn new(number: u64, jobs: Jobs) -> Self {
        let (answer, answers) = channel();
        Self {
            number,
            jobs,
            answer: Some(answer),
            answers,
            incoming: Vec::new(),
            outgoing: VecDeque::new(),
            waiting: 0,
            is_open: false,
            is_over: false,
            tickles: 0,
            spoken: Instant::now(),
        }
    }

    /// Takes a whole request.
    fn take(&mut self, header: [u8; HEADER], data: Vec<u8>) -> io::Result<()> {
        let [flags, command, ..] = header;
        if flags != 0 {
            // An answer to our tickle
            return Ok(());
        }
        let answer = match command {
            GET_STATUS => Ok(status()),
            OPEN_SESSION if !self.is_open => {
                self.is_open = true;
                // Option 0: the longest request
                Ok([&[0, 4], &(MAX_REQUEST as u32).to_be_bytes()[..]].concat())
            }
            COMMAND | WRITE if self.is_open => {
                self.waiting += 1;
                self.jobs.waiting.fetch_add(1, Ordering::Relaxed);
                let job = Job::Request {
                    header,
                    data,
                    answers: self.answer.take(),
                };
                let sent = self.jobs.sender.send((self.number, job));
                return sent.map_err(|_| ErrorKind::BrokenPipe.into());
            }
            TICKLE => return Ok(()),
            CLOSE_SESSION => {
                self.is_over = true;
                return Ok(());
            }
            _ => return Err(ErrorKind::InvalidData.into()),
        };
        self.outgoing.extend(message(header, answer));
        Ok(())
    }

    /// Gets the answers that are ready.
    fn collect(&mut self) {
        while !self.is_over {
            match self.answers.try_recv() {
                Ok(answer) => {
                    self.waiting -= 1;
                    self.outgoing.extend(answer);
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => self.is_over = true,
            }
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        if self.answer.is_none() {
            _ = self.jobs.sender.send((self.number, Job::End));
        }
    }
}

impl Write for Connection {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.is_over {
            return Ok(data.len());
        }
        let length = match self.incoming.first_chunk::<HEADER>() {
            None => HEADER,
            Some(header) => HEADER + data_length(header)?,
        };
        // Only this thread adds requests, so there are never more. What needs no
        // folder is answered also when the disk hangs.
        let command = self.incoming.iter().chain(data).nth(1);
        let is_for_folder = matches!(command, Some(&(COMMAND | WRITE)));
        let is_full =
            self.waiting >= MAX_WAITING || self.jobs.waiting.load(Ordering::Relaxed) >= MAX_WAITING;
        // What is not fetched yet counts like what waits.
        if is_for_folder && is_full || self.outgoing.len() > MAX_REQUEST {
            return Err(ErrorKind::WouldBlock.into());
        }
        let count = data.len().min(length - self.incoming.len());
        self.incoming.extend(&data[..count]);
        if let Some(header) = self.incoming.first_chunk::<HEADER>().copied()
            && self.incoming.len() == HEADER + data_length(&header)?
        {
            let data = self.incoming.split_off(HEADER);
            self.incoming = Vec::new();
            self.take(header, data)?;
        }
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn data_length(header: &[u8; HEADER]) -> io::Result<usize> {
    let length = header[8..12].try_into().expect("these are four bytes");
    let length = u32::from_be_bytes(length) as usize;
    if length > MAX_REQUEST + MAX_COMMAND {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(length)
}

impl Read for Connection {
    fn read(&mut self, room: &mut [u8]) -> io::Result<usize> {
        self.collect();
        if self.outgoing.is_empty() {
            if self.is_over {
                return Ok(0);
            }
            if !self.is_open || self.spoken.elapsed() < TICKLE_TIME {
                return Err(ErrorKind::WouldBlock.into());
            }
            self.tickles = self.tickles.wrapping_add(1);
            let [first, second] = self.tickles.to_be_bytes();
            self.outgoing.extend([0, TICKLE, first, second]);
            self.outgoing.extend([0; 12]);
        }
        self.spoken = Instant::now();
        self.outgoing.read(room)
    }
}

impl Stream for Connection {
    fn finish(&mut self) {
        self.is_over = true;
    }
}

#[cfg(test)]
mod tests;
