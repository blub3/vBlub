//! Plays what the guest plays, in a process of its own.
//!
//! On Linux, sounds go to a program that mixes those of all others. Whoever is
//! connected to it also gets the microphones and what others play, and nothing in the
//! sandbox can tell its socket from those that start programs. So the process of the
//! machine has no way to the speakers, only a pipe to this one, which was there before
//! the sandbox closed. A machine without the sandbox does the same, because the program
//! that mixes can keep whoever connects to it waiting forever.
//!
//! A piece of sound is its rate and how many frames follow, in 32 bits each, and the
//! frames. All numbers begin with their lowest byte. The answer is a single line, see
//! [`SoundAnswer`].

use crate::speakers::{self, Mute, PLAYS, Queue, Silence, Sound, SoundAnswer, Speakers};
use std::{
    env,
    io::{self, ErrorKind, Read, Write},
    os::fd::AsRawFd,
    process::{ChildStdin, Command, ExitCode, Stdio},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};
use vblub_machine::Speaker;

/// The only argument of the process that plays
pub const ARGUMENT: &str = "--only-play-sound";

/// Linux writes so much as a whole or not at all, so the other process always finds
/// the start of the next piece.
const PIECE: usize = libc::PIPE_BUF;
const HEAD: usize = 8;
const FRAME: usize = 4;
const MOST_FRAMES: usize = (PIECE - HEAD) / FRAME;
/// More than every rate of the guest
const RATES: std::ops::RangeInclusive<u32> = 1000..=200_000;

/// The end in the process of the machine
struct Player {
    pipe: ChildStdin,
    is_muted: Arc<AtomicBool>,
}

/// Starts the process that plays. It ends when this one does, in whatever way.
pub fn start() -> Result<Sound, Silence> {
    let error = |error| Silence {
        reason: format!("cannot start the process that plays: {error}"),
        // It does not stand yet.
        can_be_sandbox: false,
    };
    let mut command = Command::new(env::current_exe().map_err(error)?);
    command.arg(ARGUMENT).stdin(Stdio::piped());
    // Its other messages come to the same place as those from here.
    let mut process = command.stdout(Stdio::piped()).spawn().map_err(error)?;
    let pipe = process.stdin.take().expect("it has a pipe");
    let answer = process.stdout.take().expect("it has one for the answer");
    let answer: SoundAnswer = Box::new(answer);
    let player = Player::new(pipe).map_err(error)?;
    Ok(Sound {
        mute: Mute::Before(Arc::clone(&player.is_muted)),
        speaker: Box::new(player),
        answer: Some(answer),
    })
}

impl Player {
    fn new(pipe: ChildStdin) -> io::Result<Self> {
        never_wait(&pipe)?;
        let is_muted = Arc::default();
        Ok(Self { pipe, is_muted })
    }
}

/// If the other process stands still, the machine must not.
#[allow(
    unsafe_code,
    reason = "the standard library cannot do this with a pipe"
)]
fn never_wait(pipe: &ChildStdin) -> io::Result<()> {
    // SAFETY: takes only numbers. The other end has flags of its own.
    let result = unsafe { libc::fcntl(pipe.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

impl Speaker for Player {
    fn play(&mut self, frames: &[[i16; 2]], rate: u32) {
        // Silence takes as long as the sound, as in `Queue::next`.
        let is_muted = self.is_muted.load(Ordering::Relaxed);
        for frames in frames.chunks(MOST_FRAMES) {
            // If there is no room, this would be heard too late anyway. If the other
            // process is gone, it said why.
            _ = self.pipe.write_all(&piece(frames, rate, is_muted));
        }
    }
}

fn piece(frames: &[[i16; 2]], rate: u32, is_muted: bool) -> Vec<u8> {
    let mut piece = Vec::with_capacity(HEAD + frames.len() * FRAME);
    piece.extend(rate.to_le_bytes());
    piece.extend((frames.len() as u32).to_le_bytes());
    for sample in frames.as_flattened() {
        let sample = if is_muted { 0 } else { *sample };
        piece.extend(sample.to_le_bytes());
    }
    piece
}

/// Reads until the pipe ends, or something comes that `piece` does not make: a guest
/// that took over the process of the machine can write anything.
fn read_pieces(mut pipe: impl Read, mut play: impl FnMut(&[[i16; 2]], u32)) -> io::Result<()> {
    let mut bytes = [0; MOST_FRAMES * FRAME];
    loop {
        let mut head = [[0; HEAD / 2]; 2];
        pipe.read_exact(head.as_flattened_mut())?;
        let [rate, count] = head.map(u32::from_le_bytes);
        let count = count as usize;
        if !RATES.contains(&rate) || count > MOST_FRAMES {
            return Err(ErrorKind::InvalidData.into());
        }
        let bytes = &mut bytes[..count * FRAME];
        pipe.read_exact(bytes)?;
        let (frames, _) = bytes.as_chunks::<FRAME>();
        let frames = frames.iter().map(|&[a, b, c, d]| {
            [i16::from_le_bytes([a, b]), i16::from_le_bytes([c, d])] //
        });
        play(&frames.collect::<Vec<_>>(), rate);
    }
}

/// All that the other process does
pub fn run() -> ExitCode {
    let queue = Arc::new(OnceLock::<Arc<Mutex<Queue>>>::new());
    // From the start: opening the speakers can take forever, but this ends with the
    // machine.
    let opened = Arc::clone(&queue);
    thread::spawn(move || {
        let result = read_pieces(io::stdin().lock(), |frames, rate| {
            if let Some(queue) = opened.get() {
                speakers::lock(queue).push(frames, rate);
            }
        });
        if result.is_err_and(|error| error.kind() != ErrorKind::UnexpectedEof) {
            eprintln!("[what the machine plays makes no sense, so it is not heard any more]");
        }
        if let Some(queue) = opened.get() {
            speakers::lock(queue).report_gaps();
        }
        end();
    });
    // If the machine is gone, nobody wants to know.
    let answer = |line: &str| _ = writeln!(io::stdout(), "{}", line.replace('\n', " "));
    match Speakers::open() {
        Ok(speakers) => {
            _ = queue.set(speakers.queue());
            answer(PLAYS);
            loop {
                thread::park();
            }
        }
        Err(silence) => {
            answer(&silence.reason);
            ExitCode::FAILURE
        }
    }
}

/// Without closing the speakers. That can wait for the program that mixes, and until
/// then the manager waits for more messages.
#[allow(unsafe_code, reason = "the standard library cleans up first")]
fn end() -> ! {
    // SAFETY: ends the process at once, so nothing is used afterwards.
    unsafe { libc::_exit(0) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(bytes: &[u8]) -> (Vec<([i16; 2], u32)>, ErrorKind) {
        let mut played = vec![];
        let result = read_pieces(bytes, |frames, rate| {
            played.extend(frames.iter().map(|frame| (*frame, rate)));
        });
        (played, result.unwrap_err().kind())
    }

    #[test]
    fn sounds_arrive_as_they_were() {
        let frames = [[1, -1], [i16::MIN, i16::MAX], [0, 258]];
        let bytes = [
            piece(&frames, 44100, false),
            piece(&[], 7350, false),
            piece(&frames[..1], 7350, true),
            piece(&frames[1..], 7350, false),
        ]
        .concat();
        let expected = vec![
            (frames[0], 44100),
            (frames[1], 44100),
            (frames[2], 44100),
            ([0; 2], 7350),
            (frames[1], 7350),
            (frames[2], 7350),
        ];
        assert_eq!(read(&bytes), (expected.clone(), ErrorKind::UnexpectedEof));
        // The machine can end in the middle.
        let (played, kind) = read(&bytes[..bytes.len() - 1]);
        assert_eq!(
            (&played[..], kind),
            (&expected[..4], ErrorKind::UnexpectedEof)
        );
    }

    #[test]
    fn a_full_piece_is_written_at_once() {
        assert_eq!(piece(&[[1; 2]; MOST_FRAMES], 44100, false).len(), PIECE);
        assert_eq!(PIECE, 4096);
    }

    #[test]
    fn nonsense_ends_the_sound() {
        let most = MOST_FRAMES as u32;
        for (rate, count, is_right) in [
            (1000, 1, true),
            (200_000, most, true),
            (0, 1, false),
            (999, 1, false),
            (200_001, 1, false),
            (u32::MAX, 1, false),
            (44100, most + 1, false),
            (44100, u32::MAX, false),
        ] {
            let mut bytes = [u32::to_le_bytes(rate), u32::to_le_bytes(count)].concat();
            bytes.resize(HEAD + PIECE * 2, 0);
            let (played, kind) = read(&bytes[..HEAD + most as usize * FRAME]);
            assert_eq!(!played.is_empty(), is_right, "{rate} {count}");
            // Only zeros follow, which are no rate.
            assert!(is_right || kind == ErrorKind::InvalidData, "{rate} {count}");
        }
    }

    /// Whatever the other process does, the machine goes on, and what arrives is whole.
    #[test]
    fn a_full_pipe_leaves_out_whole_pieces() {
        let mut other = Command::new("cat");
        let other = other.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut other = other.spawn().unwrap();
        let mut player = Player::new(other.stdin.take().unwrap()).unwrap();
        // `cat` stops when nobody reads its output, and then this end is full, too.
        let sent = 300;
        for n in 0..sent {
            player.play(&[[n, -n]; 1500], 44100);
        }
        drop(player);
        let mut counts = std::collections::BTreeMap::new();
        let result = read_pieces(other.stdout.take().unwrap(), |frames, rate| {
            assert_eq!(rate, 44100);
            assert!(frames.iter().all(|frame| *frame == frames[0]));
            assert_eq!(frames[0][1], -frames[0][0]);
            *counts.entry(frames[0][0]).or_insert(0) += frames.len();
        });
        assert_eq!(result.unwrap_err().kind(), ErrorKind::UnexpectedEof);
        other.wait().unwrap();
        assert_eq!(counts.get(&0), Some(&1500));
        assert!(counts.len() < sent as usize, "{counts:?}");
        // Its end is gone now.
        let mut other = Command::new("true").stdin(Stdio::piped()).spawn().unwrap();
        let pipe = other.stdin.take().unwrap();
        other.wait().unwrap();
        Player::new(pipe).unwrap().play(&[[1; 2]; 10], 44100);
    }
}
