//! Plays what the guest plays on the speakers of this computer.

use cpal::{
    ErrorKind, I24, SampleFormat, SizedSample, Stream, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use std::{
    collections::VecDeque,
    env,
    io::{BufRead, BufReader, Read},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
use vblub_machine::Speaker;

/// How much is kept back before it is heard, in milliseconds. The guest's time
/// passes in steps, and slower while its processor is busy.
const RESERVE: u32 = 60;
/// More than this is too late; the oldest is left out.
const LIMIT: u32 = 200;
/// If the guest goes on within this time after everything was heard, the sound
/// was interrupted. Otherwise it had ended.
const INTERRUPTION: u32 = 500;

/// What was played and not heard yet, at the rate of the speakers
pub struct Queue {
    rate: u32,
    frames: VecDeque<[i16; 2]>,
    /// The guest's last frame, and how far the next one for the speakers is
    /// behind it, in parts of 1 / (the guest's rate * `rate`) seconds
    last: [i16; 2],
    behind: u64,
    /// Frames of silence until the first in the queue is heard. None while it
    /// runs.
    silence: Option<u32>,
    /// Frames since everything was heard, if something was
    empty: Option<u32>,
    gaps: u32,
    is_muted: bool,
}

impl Queue {
    fn new(rate: u32) -> Self {
        Self {
            rate,
            frames: VecDeque::new(),
            last: [0; 2],
            behind: 0,
            silence: Some(0),
            empty: None,
            gaps: 0,
            is_muted: false,
        }
    }

    fn frames_in(&self, milliseconds: u32) -> usize {
        (u64::from(self.rate) * u64::from(milliseconds) / 1000) as usize
    }

    pub fn push(&mut self, frames: &[[i16; 2]], rate: u32) {
        if let Some(empty) = self.empty.take()
            && (empty as usize) < self.frames_in(INTERRUPTION)
        {
            self.gaps += 1;
        }
        let (step, whole) = (u64::from(rate), u64::from(self.rate));
        self.behind = self.behind.min(whole);
        for frame in frames {
            while self.behind < whole {
                let between = |side: usize| {
                    let (from, to) = (i64::from(self.last[side]), i64::from(frame[side]));
                    (from + (to - from) * self.behind as i64 / whole as i64) as i16
                };
                self.frames.push_back([between(0), between(1)]);
                self.behind += step;
            }
            self.behind -= whole;
            self.last = *frame;
        }
        let late = self.frames.len().saturating_sub(self.frames_in(LIMIT));
        self.frames.drain(..late);
    }

    /// What is heard next. It passes at the same pace when nobody hears it, so
    /// that nothing old is left for later.
    fn next(&mut self) -> [i16; 2] {
        let frame = self.pop();
        if self.is_muted { [0; 2] } else { frame }
    }

    fn pop(&mut self) -> [i16; 2] {
        if let Some(silence) = &mut self.silence {
            if self.frames.is_empty() {
                self.empty = self.empty.map(|empty| empty.saturating_add(1));
                return [0; 2];
            }
            *silence += 1;
            // A short sound is heard, too, although it never fills the reserve.
            if (*silence as usize) < self.frames_in(RESERVE) {
                return [0; 2];
            }
            self.silence = None;
        }
        self.frames.pop_front().unwrap_or_else(|| {
            self.silence = Some(0);
            self.empty = Some(0);
            [0; 2]
        })
    }

    pub fn report_gaps(&self) {
        if self.gaps != 0 {
            eprintln!("[the sound was interrupted {} times]", self.gaps);
        }
    }
}

pub fn lock(queue: &Mutex<Queue>) -> MutexGuard<'_, Queue> {
    queue.lock().unwrap_or_else(PoisonError::into_inner)
}

/// For a machine that is heard
pub struct Sound {
    pub speaker: Box<dyn Speaker>,
    pub mute: Mute,
    /// If another process plays: what it says once the speakers are open
    pub answer: Option<SoundAnswer>,
}

/// A line: [`PLAYS`], or why nobody hears the guest
pub type SoundAnswer = Box<dyn Read + Send>;
pub const PLAYS: &str = "plays";
/// More than any reason
const LONGEST_ANSWER: u64 = 4096;
/// More than speakers need on a busy computer. Whoever waits longer hears nothing.
pub const TIME_TO_ANSWER: Duration = Duration::from_secs(10);

/// Waits on threads of its own, and tells if nobody hears the guest.
pub fn wait_for_answer(answer: SoundAnswer, time: Duration, tell: impl Fn(&str) + Send + 'static) {
    let (sender, answers) = mpsc::channel();
    thread::spawn(move || {
        let mut line = Vec::new();
        _ = BufReader::new(answer.take(LONGEST_ANSWER)).read_until(b'\n', &mut line);
        _ = sender.send(String::from_utf8_lossy(&line).trim().to_string());
    });
    thread::spawn(move || {
        let answer = answers.recv_timeout(time).or_else(|_| {
            tell("the sound system of this computer does not answer");
            answers.recv()
        });
        match answer.as_deref() {
            Ok(PLAYS) => {}
            Ok("") | Err(_) => tell("the process that plays has ended"),
            Ok(reason) => tell(reason),
        }
    });
}

pub struct Speakers {
    queue: Arc<Mutex<Queue>>,
    /// Plays until it is dropped.
    _stream: Stream,
}

/// Silences the speakers, which the guest does not notice.
pub enum Mute {
    Here(Arc<Mutex<Queue>>),
    /// Before the sound goes to another process, which still plays what it has
    #[cfg_attr(not(target_os = "linux"), expect(dead_code))]
    Before(Arc<AtomicBool>),
}

impl Mute {
    pub fn set(&self, is_muted: bool) {
        match self {
            Self::Here(queue) => lock(queue).is_muted = is_muted,
            Self::Before(way) => way.store(is_muted, Ordering::Relaxed),
        }
    }
}

/// Why nobody hears the guest
#[derive(Debug)]
pub struct Silence {
    pub reason: String,
    /// Whether the sandbox can cause it, if there is one
    pub can_be_sandbox: bool,
}

impl From<ErrorKind> for Silence {
    fn from(kind: ErrorKind) -> Self {
        Self {
            reason: describe(kind).into(),
            can_be_sandbox: can_be_sandbox(env::consts::OS, kind),
        }
    }
}

/// Only the sandbox of macOS closes the way to the speakers, except for what is known to
/// be needed. On Linux, a process outside of it opens them, and the one of Windows only
/// keeps programs from being started.
fn can_be_sandbox(system: &str, kind: ErrorKind) -> bool {
    system == "macos" && kind != ErrorKind::DeviceBusy
}

/// To play in this process
pub fn open() -> Result<Sound, Silence> {
    let speakers = Speakers::open()?;
    Ok(Sound {
        mute: Mute::Here(speakers.queue()),
        speaker: Box::new(speakers),
        answer: None,
    })
}

impl Speakers {
    pub fn queue(&self) -> Arc<Mutex<Queue>> {
        Arc::clone(&self.queue)
    }

    /// Opens the speakers that the user chose for this computer.
    pub fn open() -> Result<Self, Silence> {
        Self::try_open().map_err(|error| {
            // For the log. Users cannot do anything with it.
            eprintln!("[the sound system of this computer says: {error}]");
            error.kind().into()
        })
    }

    fn try_open() -> Result<Self, cpal::Error> {
        let device = cpal::default_host()
            .default_output_device()
            .ok_or(ErrorKind::DeviceNotAvailable)?;
        let config = device.default_output_config()?;
        let queue = Arc::new(Mutex::new(Queue::new(config.sample_rate())));
        let source = Arc::clone(&queue);
        let stream = match config.sample_format() {
            SampleFormat::F32 => stream::<f32>(&device, config.into(), source),
            SampleFormat::I16 => stream::<i16>(&device, config.into(), source),
            SampleFormat::I24 => stream::<I24>(&device, config.into(), source),
            SampleFormat::I32 => stream::<i32>(&device, config.into(), source),
            other => {
                let message = format!("samples of the kind {other}");
                return Err(cpal::Error::with_message(
                    ErrorKind::UnsupportedConfig,
                    message,
                ));
            }
        }?;
        stream.play()?;
        Ok(Self {
            queue,
            _stream: stream,
        })
    }
}

/// Why nobody hears the guest, and what the user can do
fn describe(kind: ErrorKind) -> &'static str {
    match kind {
        ErrorKind::DeviceNotAvailable => {
            "this computer has no speakers that work. Connect speakers or headphones and start \
             the machine again, or switch its sound off"
        }
        ErrorKind::HostUnavailable => {
            "the sound system of this computer does not run. Restart this computer, or start \
             the sound system, and then start the machine again"
        }
        ErrorKind::DeviceBusy => {
            "another program has the speakers for itself. Close it, and start the machine again"
        }
        ErrorKind::PermissionDenied => {
            "this computer does not let vBlub use the speakers. Allow it in the settings of your \
             system, and start the machine again"
        }
        _ => {
            "the speakers of this computer do not work with vBlub. Choose others in the sound \
             settings of your system, and start the machine again"
        }
    }
}

fn stream<T: SizedSample + cpal::FromSample<i16>>(
    device: &cpal::Device,
    config: StreamConfig,
    queue: Arc<Mutex<Queue>>,
) -> Result<Stream, cpal::Error> {
    let channels = usize::from(config.channels);
    let mut is_reported = false;
    device.build_output_stream(
        config,
        move |samples: &mut [T], _| {
            let mut queue = lock(&queue);
            fill(samples, channels, &mut queue);
        },
        move |error| {
            if !is_reported {
                eprintln!("[the speakers have a problem: {error}]");
                is_reported = true;
            }
        },
        None,
    )
}

/// Further channels than left and right stay silent; a single one gets both.
fn fill<T: SizedSample + cpal::FromSample<i16>>(
    samples: &mut [T],
    channels: usize,
    queue: &mut Queue,
) {
    for output in samples.chunks_mut(channels) {
        let [left, right] = queue.next();
        output.fill(T::EQUILIBRIUM);
        if let [only] = output {
            *only = T::from_sample(((i32::from(left) + i32::from(right)) / 2) as i16);
        } else {
            output[0] = T::from_sample(left);
            output[1] = T::from_sample(right);
        }
    }
}

impl Drop for Speakers {
    fn drop(&mut self) {
        lock(&self.queue).report_gaps();
    }
}

impl Speaker for Speakers {
    fn play(&mut self, frames: &[[i16; 2]], rate: u32) {
        lock(&self.queue).push(frames, rate);
    }
}

// These tests must not open the speakers: tests make no noise.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn problems_say_what_to_do() {
        for kind in [
            ErrorKind::DeviceNotAvailable,
            ErrorKind::HostUnavailable,
            ErrorKind::DeviceBusy,
            ErrorKind::PermissionDenied,
            ErrorKind::UnsupportedConfig,
            ErrorKind::BackendError,
        ] {
            let text = describe(kind);
            assert!(text.contains("start the machine again"), "{text}");
            assert!(!text.contains(&kind.to_string()) && !text.contains("ALSA"));
        }
    }

    #[test]
    fn the_sandbox_is_a_reason_only_where_it_stands_before_the_speakers() {
        let missing = ErrorKind::DeviceNotAvailable;
        for (system, kind, expected) in [
            ("macos", missing, true),
            ("macos", ErrorKind::BackendError, true),
            ("macos", ErrorKind::DeviceBusy, false),
            ("linux", missing, false),
            ("windows", missing, false),
        ] {
            assert_eq!(can_be_sandbox(system, kind), expected, "{system} {kind:?}");
        }
    }

    fn heard(queue: &mut Queue, frames: usize) -> Vec<[i16; 2]> {
        (0..frames).map(|_| queue.pop()).collect()
    }

    #[test]
    fn short_sounds_are_heard_after_the_reserve() {
        let mut queue = Queue::new(1000);
        assert_eq!(heard(&mut queue, 500), [[0; 2]; 500]);
        queue.push(&[[5, -5]; 11], 1000);
        assert_eq!(heard(&mut queue, 59), [[0; 2]; 59]);
        // The first one leads from silence to the sound.
        assert_eq!(heard(&mut queue, 11)[1..], [[5, -5]; 10]);
        assert_eq!(queue.pop(), [0; 2]);
        // The next one waits again.
        queue.push(&[[7, 7]; 100], 1000);
        assert_eq!(heard(&mut queue, 59), [[0; 2]; 59]);
        assert_eq!(heard(&mut queue, 100)[1..], [[7, 7]; 99]);
    }

    #[test]
    fn answers_say_why_nothing_is_heard() {
        let told = |answer: SoundAnswer, time| {
            let (sender, told) = mpsc::channel();
            wait_for_answer(answer, time, move |text| sender.send(text.into()).unwrap());
            // Until the thread has nothing more to tell
            told.iter().collect::<Vec<String>>()
        };
        for (line, expected) in [
            (&b"plays\n"[..], None),
            (b"", Some("the process that plays has ended")),
            (b"no speakers\nplays\n", Some("no speakers")),
            (b"no \xff\n", Some("no \u{fffd}")),
        ] {
            let expected: Vec<_> = expected.into_iter().collect();
            assert_eq!(told(Box::new(line), TIME_TO_ANSWER), expected);
        }
        // Too late, but it plays then.
        let (answer, mut process) = std::io::pipe().unwrap();
        let late = thread::spawn(move || {
            thread::sleep(Duration::from_millis(100));
            std::io::Write::write_all(&mut process, b"plays\n").unwrap();
        });
        let expected = ["the sound system of this computer does not answer"];
        assert_eq!(told(Box::new(answer), Duration::from_millis(1)), expected);
        late.join().unwrap();
    }

    #[test]
    fn interruptions_are_counted() {
        let mut queue = Queue::new(1000);
        let mut play = |pause: usize| {
            queue.push(&[[1, 1]; 100], 1000);
            heard(&mut queue, 159 + pause);
            queue.gaps
        };
        assert_eq!(play(1), 0);
        assert_eq!(play(500), 1);
        assert_eq!(play(501), 2);
        // The pause before this one was long enough for the end of a sound.
        assert_eq!(play(1), 2);
    }

    #[test]
    fn rates_are_converted() {
        let mut queue = Queue::new(48000);
        // In pieces, as they come
        for start in 0..100 {
            let piece: Vec<_> = (0..147).map(|i| [(start * 147 + i) as i16, 0]).collect();
            queue.push(&piece, 44100);
            queue.frames.drain(..queue.frames.len().min(159));
        }
        // 147 frames make 160: one of each piece is left.
        assert_eq!(queue.frames.len(), 100);
        let steps = queue.frames.iter().zip(queue.frames.iter().skip(1));
        assert!(
            steps
                .into_iter()
                .all(|(a, b)| (0..=1).contains(&(b[0] - a[0])))
        );
    }

    #[test]
    fn what_is_too_late_is_left_out() {
        let mut queue = Queue::new(1000);
        let frames: Vec<_> = (0..1000).map(|i| [i, i]).collect();
        queue.push(&frames, 1000);
        assert_eq!(queue.frames.len(), 200);
        assert_eq!(queue.frames.back(), Some(&[998, 998]));
    }

    /// Silence has the same pace, and afterwards all is as if it had not been.
    #[test]
    fn muted_speakers_only_leave_out_what_is_played_meanwhile() {
        let queues = [1000; 2].map(|rate| Arc::new(Mutex::new(Queue::new(rate))));
        let mute = Mute::Here(Arc::clone(&queues[1]));
        let mut sound = 0;
        for round in 0..60 {
            // Also with an interruption, and with more than there is room for
            let count = match round {
                25 | 45 => 0,
                30 | 50 => 400,
                _ => 20,
            };
            let frames: Vec<_> = (sound..sound + count).map(|i| [i + 1, -i - 1]).collect();
            sound += count;
            let is_muted = (20..40).contains(&round);
            mute.set(is_muted);
            let [heard, other] = [&queues[0], &queues[1]].map(|queue| {
                let mut queue = queue.lock().unwrap();
                queue.push(&frames, 1000);
                let mut samples = [1i16; 50];
                fill(&mut samples, 2, &mut queue);
                samples
            });
            if is_muted {
                assert_eq!(other, [0; 50], "{round}");
            } else {
                assert_eq!(other, heard, "{round}");
            }
        }
        let [queue, other] = queues.each_ref().map(|queue| queue.lock().unwrap());
        assert_eq!((&queue.frames, queue.gaps), (&other.frames, other.gaps));
        assert_ne!(queue.gaps, 0);
    }

    #[test]
    fn any_number_of_channels_works() {
        let mut queue = Queue::new(1000);
        queue.push(&[[100, 300]; 10], 1000);
        queue.silence = None;
        queue.pop();
        let mut samples = [1i16; 6];
        fill(&mut samples[..1], 1, &mut queue);
        assert_eq!(samples[0], 200);
        fill(&mut samples, 6, &mut queue);
        assert_eq!(samples, [100, 300, 0, 0, 0, 0]);
    }
}
