//! The sound chip of a Power Mac G4: a "Screamer", the later form of the chip
//! that Apple calls AWACS, with its two DMA channels in KeyLargo.
//!
//! NetBSD's sys/arch/macppc/dev/awacs.c describes the registers, and Darwin's
//! AppleScreamerAudio the frame counter and how codec registers are read back.
//! All registers are little-endian.

use crate::{
    TIME_BASE_HZ,
    board::Access,
    dbdma::{Channel, Device, Memory},
};
use std::cell::Cell;
use vblub_state::{Reader, State, StateError, Writer};

/// Where the registers are in KeyLargo, which can be moved, and its size
const PLACE: u32 = 0x1_4000;
const ADDRESSES: u32 = 0x7_ffff;

const CONTROL: u32 = 0x00;
const CODEC_CONTROL: u32 = 0x10;
const CODEC_STATUS: u32 = 0x20;
const CLIPPED: u32 = 0x30;
const BYTE_SWAP: u32 = 0x40;
const FRAME_COUNT: u32 = 0x50;

/// In `CONTROL`: an error, and a plug that was moved. Neither happens here.
const CONTROL_EVENTS: u32 = 3 << 11;
/// Frames per second, by bits 8 to 10 of `CONTROL`
const RATES: [u32; 8] = [44100, 29400, 22050, 17640, 14700, 11025, 8820, 7350];
/// In `CODEC_CONTROL`: the codec has not taken the value yet. It always has.
const CODEC_BUSY: u32 = 1 << 24;
/// In `CODEC_STATUS`: valid, revision 3 made by Crystal. Headphones are plugged
/// in, on the line where this Mac has them: their sound is stereo.
const STATUS: u32 = 1 << 22 | 3 << 12 | 1 << 8 | 1 << 2;

// Codec registers
const MUTES: usize = 1;
const HEADPHONES: usize = 2;
const SPEAKER: usize = 4;
const READ_BACK: usize = 7;

const MUTE_SPEAKER: u16 = 1 << 7;
const MUTE_HEADPHONES: u16 = 1 << 9;

/// Two samples of 16 bits, left first
const FRAME_BYTES: usize = 4;

/// If the output starts so soon after the guest wrote the frame counter, both belong
/// together: this part of a second. When the host has stopped vBlub, up to 0.1 s of
/// the guest's time can pass at once, even between two instructions.
const START_FOLLOWS: u32 = 10;

/// Receives what the guest plays.
pub trait Speaker: Send {
    /// Continues with these samples, left and right, at so many per second.
    /// While the guest plays nothing, this is not called.
    fn play(&mut self, frames: &[[i16; 2]], rate: u32);
}

/// Counts frames as time passes.
#[derive(Default)]
struct Clock {
    /// When the rate was last changed, and the count at that time
    start: u64,
    base: u64,
}

impl Clock {
    fn frames(&self, now: u64, rate: u32) -> u64 {
        let ticks = u128::from(now.saturating_sub(self.start));
        let frames = ticks * u128::from(rate) / u128::from(TIME_BASE_HZ);
        self.base.wrapping_add(frames as u64)
    }

    /// The first tick at which the count is `frame`
    fn time_of(&self, frame: u64, rate: u32) -> u64 {
        let frames = u128::from(frame.wrapping_sub(self.base));
        let ticks = (frames * u128::from(TIME_BASE_HZ)).div_ceil(u128::from(rate));
        self.start
            .saturating_add(ticks.try_into().unwrap_or(u64::MAX))
    }
}

#[derive(Default)]
pub struct Screamer {
    control: u32,
    codec: [u16; 8],
    codec_control: u32,
    byte_swap: u32,
    /// What the guest's frame counter has more than the clock
    counter_offset: u32,
    /// The clock's count when the guest wrote the frame counter, if the output stood
    /// still then and nobody has read the counter since
    counter_written: Option<u64>,
    clock: Clock,
    /// Until where the channels had their frames
    served: u64,
    /// Start of a frame whose end is in the next DMA command
    partial: Vec<u8>,
    output: Channel,
    input: Channel,
    speaker: Option<Box<dyn Speaker>>,
}

/// The chip as its channels see it: it wants data only as fast as it plays, and
/// records silence.
struct Stream {
    due: usize,
    /// What the frame counter shows when nothing is due any more
    count: u32,
    is_count_read: Cell<bool>,
    played: Vec<u8>,
}

impl Device for Stream {
    fn take(&mut self, limit: usize) -> Vec<u8> {
        let length = limit.min(self.due);
        self.due -= length;
        vec![0; length]
    }

    fn wanted(&self) -> usize {
        self.due
    }

    fn give(&mut self, data: &[u8]) {
        self.due -= data.len();
        self.played.extend(data);
    }

    /// Mac OS 9 lets the output channel note when each part of a sound began.
    fn register(&self, address: u32) -> Option<u32> {
        let missing = self.due.div_ceil(FRAME_BYTES) as u32;
        (address & ADDRESSES == PLACE | FRAME_COUNT).then(|| {
            self.is_count_read.set(true);
            self.count.wrapping_sub(missing)
        })
    }
}

/// How much of the amplitude is left at one side. Each step takes 1.5 dB.
fn gain(attenuation: u16) -> f32 {
    10f32.powf(-1.5 / 20. * f32::from(attenuation & 15))
}

impl Screamer {
    pub fn connect(&mut self, speaker: Box<dyn Speaker>) {
        self.speaker = Some(speaker);
    }

    /// The state after power-on, with the same speaker
    pub fn restarted(&mut self) -> Self {
        Self {
            speaker: self.speaker.take(),
            ..Self::default()
        }
    }

    fn rate(&self) -> u32 {
        RATES[(self.control >> 8 & 7) as usize]
    }

    /// Accesses a register of the chip. `update` must come before.
    pub fn access(&mut self, offset: u32, access: Access, now: u64) -> bool {
        let frames = self.clock.frames(now, self.rate());
        let count = frames as u32;
        match access {
            Access::Read(data) => {
                let Ok(data) = <&mut [u8; 4]>::try_from(data) else {
                    return false;
                };
                let value = match offset {
                    CONTROL => self.control,
                    CODEC_CONTROL => self.codec_control,
                    CODEC_STATUS => self.codec_status(),
                    CLIPPED => 0,
                    BYTE_SWAP => self.byte_swap,
                    FRAME_COUNT => {
                        self.counter_written = None;
                        count.wrapping_add(self.counter_offset)
                    }
                    _ => return false,
                };
                *data = value.to_le_bytes();
            }
            Access::Write(data) => {
                let Ok(data) = <[u8; 4]>::try_from(data) else {
                    return false;
                };
                let value = u32::from_le_bytes(data);
                match offset {
                    CONTROL => {
                        self.clock = Clock {
                            start: now,
                            base: self.clock.frames(now, self.rate()),
                        };
                        self.control = value & !CONTROL_EVENTS;
                    }
                    CODEC_CONTROL => {
                        self.codec_control = value & !CODEC_BUSY;
                        let register = (value >> 12 & 0x3ff) as usize;
                        if let Some(register) = self.codec.get_mut(register) {
                            *register = value as u16 & 0xfff;
                        }
                    }
                    BYTE_SWAP => self.byte_swap = value,
                    FRAME_COUNT => {
                        self.counter_offset = value.wrapping_sub(count);
                        self.counter_written = (!self.output.is_running()).then_some(frames);
                    }
                    // Reading resets it.
                    CLIPPED => {}
                    _ => return false,
                }
            }
        }
        true
    }

    /// The codec's status, or a register if one is selected to be read back
    fn codec_status(&self) -> u32 {
        let selection = self.codec[READ_BACK];
        if selection & 1 == 0 {
            return STATUS;
        }
        let register = self.codec[usize::from(selection >> 1 & 7)];
        STATUS & 1 << 22 | u32::from(register) << 4
    }

    /// Accesses a register of a DMA channel. `update` must come before.
    pub fn access_channel(
        &mut self,
        input: bool,
        offset: u32,
        access: Access,
        memory: &Memory,
    ) -> bool {
        let channel = if input {
            &mut self.input
        } else {
            &mut self.output
        };
        let known = channel.access(offset, access, memory);
        if self.output.is_running() {
            self.start_count();
        }
        // It fetches a command, but nothing is due yet.
        self.run(0, memory);
        known
    }

    /// Mac OS X sets the frame counter to 0 and starts the output right after that. If a
    /// new frame began in between, the counter would always name one more than was
    /// read, and Mac OS X clears its buffer up to there: every 4096th frame would be
    /// silent. So the count begins when the output starts. Nobody sees it go back.
    fn start_count(&mut self) {
        if let Some(written) = self.counter_written.take() {
            let passed = self.served.wrapping_sub(written);
            if passed <= u64::from(self.rate() / START_FOLLOWS) {
                self.counter_offset = self.counter_offset.wrapping_sub(passed as u32);
            }
        }
    }

    /// Plays what is due since the last call.
    pub fn update(&mut self, now: u64, memory: &Memory) {
        let frames = self.clock.frames(now, self.rate());
        // Calls are much more frequent if there is something to play.
        let due = frames.wrapping_sub(self.served).min(self.rate().into());
        self.served = frames;
        if due != 0 {
            self.run(due as usize * FRAME_BYTES, memory);
        }
    }

    fn run(&mut self, due: usize, memory: &Memory) {
        let mut stream = Stream {
            due,
            count: (self.served as u32).wrapping_add(self.counter_offset),
            is_count_read: Cell::new(false),
            played: vec![],
        };
        self.input.run(memory, &mut stream);
        stream.due = due;
        self.output.run(memory, &mut stream);
        if stream.is_count_read.get() {
            self.counter_written = None;
        }
        self.partial.extend(stream.played);
        let whole = self.partial.len() / FRAME_BYTES * FRAME_BYTES;
        if whole != 0 {
            let bytes: Vec<u8> = self.partial.drain(..whole).collect();
            self.play(&bytes);
        }
    }

    fn play(&mut self, bytes: &[u8]) {
        let gains = self.gains();
        let rate = self.rate();
        let Some(speaker) = &mut self.speaker else {
            return;
        };
        let decode = if self.byte_swap & 1 == 0 {
            i16::from_be_bytes
        } else {
            i16::from_le_bytes
        };
        let (frames, _) = bytes.as_chunks::<FRAME_BYTES>();
        let frames = frames.iter().map(|&[a, b, c, d]| {
            let [left, right] = [decode([a, b]), decode([c, d])];
            let scaled = |sample: i16, gain: f32| (f32::from(sample) * gain).round() as i16;
            [scaled(left, gains[0]), scaled(right, gains[1])]
        });
        speaker.play(&frames.collect::<Vec<_>>(), rate);
    }

    /// Loudness left and right. The computer has only one output, so it gets
    /// the louder one of the chip's two.
    fn gains(&self) -> [f32; 2] {
        let outputs = [(HEADPHONES, MUTE_HEADPHONES), (SPEAKER, MUTE_SPEAKER)];
        [6, 0].map(|shift| {
            let gains = outputs
                .iter()
                .filter(|(_, mute)| self.codec[MUTES] & mute == 0)
                .map(|&(register, _)| gain(self.codec[register] >> shift));
            gains.fold(0., f32::max)
        })
    }

    /// Whether output and input have requested an interrupt since the last call
    pub fn take_interrupts(&mut self) -> [bool; 2] {
        [&mut self.output, &mut self.input].map(Channel::take_interrupt)
    }

    /// When the first of the current DMA commands ends, as that is when the
    /// guest expects an interrupt
    pub fn deadline(&self) -> Option<u64> {
        let channels = [&self.output, &self.input];
        let left = channels.into_iter().filter_map(Channel::left).min()?;
        let frames = usize::from(left).div_ceil(FRAME_BYTES).max(1);
        let end = self.served.wrapping_add(frames as u64);
        Some(self.clock.time_of(end, self.rate()))
    }
}

impl State for Screamer {
    fn save(&self, to: &mut Writer) {
        let Self {
            control,
            codec,
            codec_control,
            byte_swap,
            counter_offset,
            // Without it, the count of a sound that starts just then is as exact as
            // the guest's two accesses.
            counter_written: _,
            clock: Clock { start, base },
            served,
            partial,
            output,
            input,
            // It belongs to the computer.
            speaker: _,
        } = self;
        to.section("screamer", 1, |to| {
            to.u32(*control);
            to.u16s(codec);
            to.u32(*codec_control);
            to.u32(*byte_swap);
            to.u32(*counter_offset);
            for value in [start, base, served] {
                to.u64(*value);
            }
            to.count(partial.len());
            partial.iter().for_each(|byte| to.u8(*byte));
            output.save(to);
            input.save(to);
        });
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        from.section("screamer", 1, |from, _| {
            self.control = from.u32()?;
            self.codec = from.u16s()?;
            self.codec_control = from.u32()?;
            self.byte_swap = from.u32()?;
            self.counter_offset = from.u32()?;
            self.counter_written = None;
            for value in [
                &mut self.clock.start,
                &mut self.clock.base,
                &mut self.served,
            ] {
                *value = from.u64()?;
            }
            // Otherwise the next deadline would be far away or long ago.
            from.check(self.served >= self.clock.base, "number of played frames")?;
            let length = from.count(FRAME_BYTES - 1)?;
            self.partial = (0..length).map(|_| from.u8()).collect::<Result<_, _>>()?;
            self.output.restore(from)?;
            self.input.restore(from)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use vblub_ppc::Ram;
    use vblub_state::testing;

    const LIST: u32 = 0x100;
    const SOUND: u32 = 0x1000;
    const BYTES: u32 = 0x4000;
    /// Runs one command after the other, with an interrupt and a jump back to
    /// the start after the last
    const LOOP: u16 = 0x3c;

    /// Each frame with the rate
    type Frames = Vec<([i16; 2], u32)>;

    #[derive(Clone, Default)]
    struct Recorder(Arc<Mutex<Frames>>);

    impl Speaker for Recorder {
        fn play(&mut self, frames: &[[i16; 2]], rate: u32) {
            let frames = frames.iter().map(|frame| (*frame, rate));
            self.0.lock().unwrap().extend(frames);
        }
    }

    struct Setup {
        ram: Ram,
        chip: Screamer,
        recorder: Recorder,
        now: u64,
    }

    impl Setup {
        /// Commands as (command, count); their data follow each other from
        /// `SOUND`, where frame n is [n, -n].
        fn new(list: &[(u16, u16)]) -> Self {
            let ram = Ram::new(BYTES as usize);
            let mut address = SOUND;
            for (n, &(command, count)) in list.iter().enumerate() {
                let mut bytes = count.to_le_bytes().to_vec();
                bytes.extend(command.to_le_bytes());
                bytes.extend(address.to_le_bytes());
                bytes.extend(LIST.to_le_bytes());
                ram.load(LIST + 16 * n as u32, &bytes).unwrap();
                address += u32::from(count);
            }
            for n in 0..0x400 {
                let frame = [n as i16, -(n as i16)].map(i16::to_be_bytes);
                ram.load(SOUND + 4 * n, frame.as_flattened()).unwrap();
            }
            let recorder = Recorder::default();
            let mut chip = Screamer::default();
            chip.connect(Box::new(recorder.clone()));
            Self {
                ram,
                chip,
                recorder,
                now: 0,
            }
        }

        fn update(&mut self, now: u64) {
            self.now = now;
            let memory = Memory {
                ram: &self.ram,
                bytes: BYTES,
            };
            self.chip.update(now, &memory);
        }

        /// Goes from one deadline to the next, and returns the times of the
        /// interrupts of the output.
        fn run_until(&mut self, end: u64) -> Vec<u64> {
            let mut interrupts = vec![];
            while let Some(time) = self.chip.deadline().filter(|time| *time <= end) {
                assert!(time > self.now, "deadline in the past");
                self.update(time);
                if self.chip.take_interrupts()[0] {
                    interrupts.push(time);
                }
            }
            self.update(end);
            interrupts
        }

        fn set(&mut self, offset: u32, value: u32) {
            let access = Access::Write(&value.to_le_bytes());
            assert!(self.chip.access(offset, access, self.now));
        }

        fn set_codec(&mut self, register: u32, value: u32) {
            self.set(CODEC_CONTROL, register << 12 | value);
        }

        fn get(&mut self, offset: u32) -> u32 {
            let mut data = [0; 4];
            assert!(self.chip.access(offset, Access::Read(&mut data), self.now));
            u32::from_le_bytes(data)
        }

        fn start(&mut self, input: bool) {
            self.set_channel(input, 0x0c, LIST);
            self.set_channel(input, 0, 0x8000_8000);
        }

        fn stop_output(&mut self) {
            self.set_channel(false, 0, 0x8000_0000);
        }

        fn set_channel(&mut self, input: bool, offset: u32, value: u32) {
            let memory = Memory {
                ram: &self.ram,
                bytes: BYTES,
            };
            let access = Access::Write(&value.to_le_bytes());
            assert!(self.chip.access_channel(input, offset, access, &memory));
        }

        fn played(&self) -> Vec<[i16; 2]> {
            let frames = self.recorder.0.lock().unwrap();
            frames.iter().map(|(frame, _)| *frame).collect()
        }
    }

    fn after(frames: u64, rate: u64) -> u64 {
        (frames * u64::from(TIME_BASE_HZ)).div_ceil(rate)
    }

    #[test]
    fn sound_is_played_in_time() {
        // 40 frames again and again
        let mut setup = Setup::new(&[(0, 64), (LOOP, 96)]);
        setup.start(false);
        assert!(setup.played().is_empty());
        let interrupts = setup.run_until(after(100, 44100));
        assert_eq!(interrupts, [40, 80].map(|frames| after(frames, 44100)));
        let expected: Vec<_> = (0..100).map(|n| [n % 40, -(n % 40)]).collect();
        assert_eq!(setup.played(), expected);
        // Without a channel that runs, nothing has to be done.
        let stopped = Setup::new(&[]);
        assert_eq!(stopped.chip.deadline(), None);
    }

    #[test]
    fn rate_can_change() {
        let mut setup = Setup::new(&[(LOOP, 400)]);
        setup.start(false);
        setup.run_until(after(10, 44100));
        setup.set(CONTROL, 2 << 8);
        let start = setup.now;
        setup.run_until(start + after(10, 22050));
        let frames = setup.recorder.0.lock().unwrap();
        let rates: Vec<_> = frames.iter().map(|(_, rate)| *rate).collect();
        assert_eq!(rates, [[44100; 10], [22050; 10]].concat());
        drop(frames);
    }

    #[test]
    fn frames_can_be_split_between_commands() {
        let mut setup = Setup::new(&[(0, 5), (0, 1), (LOOP, 34)]);
        setup.start(false);
        setup.run_until(after(10, 44100));
        let expected: Vec<_> = (0..10).map(|n| [n, -n]).collect();
        assert_eq!(setup.played(), expected);
    }

    #[test]
    fn frames_are_counted() {
        let mut setup = Setup::new(&[]);
        setup.update(after(100, 44100));
        assert_eq!(setup.get(FRAME_COUNT), 100);
        setup.set(FRAME_COUNT, 0);
        setup.update(after(130, 44100));
        assert_eq!(setup.get(FRAME_COUNT), 30);
    }

    /// Mac OS X clears its buffer up to the frame that the counter names. If that was
    /// not read yet, there is a gap in the sound.
    #[test]
    fn counter_names_no_frame_that_was_not_read() {
        let ahead = |is_counter_first: bool, between: u64| {
            let mut setup = Setup::new(&[(LOOP, 0x1000)]);
            // Shortly before the next frame begins
            let first = after(101, 44100) - 1;
            for (n, time) in [first, first + between].into_iter().enumerate() {
                setup.update(time);
                if is_counter_first == (n == 0) {
                    setup.set(FRAME_COUNT, 0);
                } else {
                    setup.start(false);
                }
            }
            let differences = (1..200).map(|n| {
                setup.update(first + between + n * 1000);
                i64::from(setup.get(FRAME_COUNT)) - setup.played().len() as i64
            });
            let differences: Vec<_> = differences.collect();
            assert!(differences.iter().all(|one| *one == differences[0]));
            differences[0]
        };
        let times = [0, 1, 1000, 10_000, u64::from(TIME_BASE_HZ) / 10];
        assert_eq!(times.map(|between| ahead(true, between)), [0; 5]);
        // The guest wants to count from later on.
        let expected = [0, -1, -2, -18, -4410];
        assert_eq!(times.map(|between| ahead(false, between)), expected);
        // The two do not belong together.
        let long = u64::from(TIME_BASE_HZ) / 5;
        assert_eq!(ahead(true, long), 8820);
    }

    #[test]
    fn count_changes_neither_sound_nor_interrupts() {
        let run = |writes_counter: bool| {
            let mut setup = Setup::new(&[(0, 64), (LOOP, 96)]);
            setup.update(after(100, 44100));
            if writes_counter {
                setup.set(FRAME_COUNT, 0);
            }
            setup.update(after(103, 44100) + 5);
            setup.start(false);
            let interrupts = setup.run_until(after(1000, 44100));
            (interrupts, setup.played(), setup.get(FRAME_COUNT))
        };
        let (with, without) = (run(true), run(false));
        assert_eq!(with.1.len(), 897);
        assert_eq!((with.0, with.1), (without.0, without.1));
        assert_eq!((with.2, without.2), (897, 1000));
    }

    #[test]
    fn count_that_a_recording_uses_does_not_jump() {
        let start_recording = || {
            let mut setup = Setup::new(&[(0x2000 | LOOP, 400)]);
            setup.start(true);
            setup.set(FRAME_COUNT, 0);
            setup.update(after(1, 44100));
            setup
        };
        let mut setup = start_recording();
        assert_eq!(setup.get(FRAME_COUNT), 1);
        setup.update(after(2, 44100));
        setup.start(false);
        assert_eq!(setup.get(FRAME_COUNT), 2);
        // Mac OS X starts the recording first, too. If nobody has read the counter,
        // the output may still decide where it begins. The recording goes on.
        let mut setup = start_recording();
        setup.start(false);
        assert_eq!(setup.get(FRAME_COUNT), 0);
        setup.update(after(5, 44100));
        assert_eq!(setup.get(FRAME_COUNT), 4);
        let mut data = [1; 24];
        setup.ram.copy_to(SOUND, &mut data).unwrap();
        assert_eq!(data[..20], [0; 20]);
        assert_ne!(data[20..], [0; 4]);
    }

    #[test]
    fn only_the_last_write_before_a_start_counts() {
        let mut setup = Setup::new(&[(LOOP, 0x1000)]);
        for (time, value) in [(10, 0), (12, 700)] {
            setup.update(after(time, 44100));
            setup.set(FRAME_COUNT, value);
        }
        setup.update(after(15, 44100));
        setup.start(false);
        assert_eq!(setup.get(FRAME_COUNT), 700);
        // Without a new write, the count goes on through breaks of both kinds.
        setup.update(after(20, 44100));
        setup.stop_output();
        setup.update(after(23, 44100));
        setup.start(false);
        assert_eq!(setup.get(FRAME_COUNT), 708);
        for (time, value) in [(24, 0x4000_4000), (26, 0x4000_0000)] {
            setup.update(after(time, 44100));
            setup.set_channel(false, 0, value);
        }
        assert_eq!(setup.get(FRAME_COUNT), 711);
        // Neither does a write matter that came while the output ran.
        setup.set(FRAME_COUNT, 0);
        setup.update(after(28, 44100));
        setup.stop_output();
        setup.update(after(29, 44100));
        setup.start(false);
        assert_eq!(setup.get(FRAME_COUNT), 3);
        assert_eq!(setup.played().len(), 5 + 1 + 2);
    }

    /// The moment of the write is not saved: then the count begins with the write.
    #[test]
    fn chip_that_is_restored_before_the_start_counts_on() {
        let written = || {
            let mut setup = Setup::new(&[(LOOP, 0x1000)]);
            setup.set(FRAME_COUNT, 0);
            setup.update(after(1, 44100));
            setup
        };
        let (setup, mut other) = (written(), written());
        testing::transfer(&setup.chip, &mut other.chip);
        for (mut setup, ahead) in [(setup, 0), (other, 1)] {
            setup.start(false);
            assert_eq!(setup.get(FRAME_COUNT), ahead);
            let interrupts = setup.run_until(after(1100, 44100));
            assert_eq!(interrupts, [after(1025, 44100)]);
            assert_eq!(setup.played().len(), 1099);
            assert_eq!(setup.get(FRAME_COUNT), 1099 + ahead);
        }
    }

    #[test]
    fn commands_and_processor_see_the_same_count() {
        const LOAD: u16 = 0x5600;
        let mut setup = Setup::new(&[(LOAD, 4), (0, 40), (LOAD, 4), (LOOP, 400)]);
        for n in [0, 2] {
            let address: u32 = 0x8209_4050;
            let place = LIST + 16 * n + 4;
            setup.ram.load(place, &address.to_le_bytes()).unwrap();
        }
        let loaded = |setup: &Setup, n: u32| {
            use vblub_ppc::Bus;
            let word = setup.ram.read_u32(LIST + 16 * n + 8).unwrap();
            word.swap_bytes()
        };
        setup.set(FRAME_COUNT, 50);
        setup.update(after(3, 44100));
        setup.start(false);
        assert_eq!((loaded(&setup, 0), setup.get(FRAME_COUNT)), (50, 50));
        setup.update(after(13, 44100));
        assert_eq!((loaded(&setup, 2), setup.get(FRAME_COUNT)), (60, 60));

        // What a command has read counts as seen, too.
        let mut setup = Setup::new(&[(LOAD, 4), (7 << 12, 0)]);
        let address: u32 = 0x8209_4050;
        setup.ram.load(LIST + 4, &address.to_le_bytes()).unwrap();
        setup.set(FRAME_COUNT, 0);
        setup.update(after(3, 44100));
        setup.start(true);
        assert_eq!(loaded(&setup, 0), 3);
        setup.update(after(4, 44100));
        setup.start(false);
        assert_eq!((loaded(&setup, 0), setup.get(FRAME_COUNT)), (4, 4));
    }

    #[test]
    fn commands_can_load_the_frame_counter() {
        const LOAD: u16 = 0x5600;
        let mut setup = Setup::new(&[(LOAD, 4), (0, 40), (LOAD, 4), (LOOP, 400)]);
        for n in [0, 2] {
            let address: u32 = 0x8209_4050;
            let place = LIST + 16 * n + 4;
            setup.ram.load(place, &address.to_le_bytes()).unwrap();
        }
        let loaded = |setup: &Setup, n: u32| {
            use vblub_ppc::Bus;
            let word = setup.ram.read_u32(LIST + 16 * n + 8).unwrap();
            word.swap_bytes()
        };
        setup.update(after(100, 44100));
        setup.set(FRAME_COUNT, 0);
        setup.start(false);
        assert_eq!(loaded(&setup, 0), 0);
        // Exact, though more than that is due at once
        setup.update(after(125, 44100));
        assert_eq!((loaded(&setup, 0), loaded(&setup, 2)), (0, 10));
        assert_eq!(setup.played().len(), 25);
    }

    #[test]
    fn microphone_records_silence() {
        let mut setup = Setup::new(&[(0x2000 | LOOP, 40)]);
        setup.start(true);
        setup.run_until(after(5, 44100));
        let mut data = [1; 40];
        setup.ram.copy_to(SOUND, &mut data).unwrap();
        assert_eq!(data[..20], [0; 20]);
        assert_ne!(data[20..], [0; 20]);
        setup.run_until(after(9, 44100));
        assert_eq!(setup.chip.take_interrupts(), [false; 2]);
        setup.run_until(after(10, 44100));
        assert!(setup.played().is_empty());
    }

    #[test]
    fn codec_changes_the_volume() {
        let volume = |settings: &[(u32, u32)]| {
            let mut setup = Setup::new(&[(LOOP, 400)]);
            setup.ram.load(SOUND, &[0x27, 0x10, 0x27, 0x10]).unwrap();
            for &(register, value) in settings {
                setup.set_codec(register, value);
            }
            setup.start(false);
            setup.run_until(after(1, 44100));
            setup.played()[0]
        };
        let quiet = (4, 15 << 6 | 15);
        assert_eq!(volume(&[]), [10000; 2]);
        // 6 dB less at the left
        assert_eq!(volume(&[quiet, (2, 4 << 6)]), [5012, 10000]);
        assert_eq!(volume(&[(1, 0x200), quiet]), [750; 2]);
        assert_eq!(volume(&[(1, 0x280)]), [0; 2]);
    }

    #[test]
    fn codec_registers_are_read_back() {
        let mut setup = Setup::new(&[]);
        assert_eq!(setup.get(CODEC_STATUS), 0x40_3104);
        setup.set_codec(2, 0x3cf);
        setup.set_codec(7, 2 << 1 | 1);
        assert_eq!(setup.get(CODEC_CONTROL) & CODEC_BUSY, 0);
        assert_eq!(setup.get(CODEC_STATUS), 0x40_3cf0);
        setup.set_codec(7, 0);
        assert_eq!(setup.get(CODEC_STATUS), 0x40_3104);
    }

    #[test]
    fn samples_can_be_little_endian() {
        let mut setup = Setup::new(&[(LOOP, 400)]);
        setup.set(BYTE_SWAP, 1);
        setup.start(false);
        setup.run_until(after(2, 44100));
        assert_eq!(setup.played(), [[0, 0], [0x100, -1]]);
    }

    fn example() -> Setup {
        let mut setup = Setup::new(&[(0, 5), (LOOP, 35)]);
        setup.set(CONTROL, 1 << 8);
        setup.set_codec(2, 0x41);
        setup.set(FRAME_COUNT, 7);
        setup.start(false);
        setup.start(true);
        setup.run_until(after(4, 29400));
        setup
    }

    #[test]
    fn restored_chip_plays_on() {
        let mut setup = example();
        // In the middle of a frame
        setup.chip.partial = vec![0; 3];
        let mut other = example();
        other.chip.partial.clear();
        testing::transfer(&setup.chip, &mut other.chip);
        for setup in [&mut setup, &mut other] {
            setup.run_until(after(1000, 29400));
        }
        assert_eq!(setup.played(), other.played());
        assert_eq!(setup.get(FRAME_COUNT), other.get(FRAME_COUNT));
        assert_eq!(setup.chip.deadline(), other.chip.deadline());
    }

    /// The guest writes the list. With many commands that do nothing between single bytes,
    /// a second of sound would take longer than anybody waits.
    #[test]
    fn a_second_of_sound_does_not_take_long() {
        const RAM: usize = 1 << 21;
        const COMMANDS: u32 = 90_000;
        let ram = Ram::new(RAM);
        let put = |n: u32, [command, count]: [u16; 2], argument: u32| {
            let mut bytes = [count, command].map(u16::to_le_bytes).concat();
            bytes.extend([0; 4]);
            bytes.extend(argument.to_le_bytes());
            ram.load(LIST + 16 * n, &bytes).unwrap();
        };
        const NOTHING: u16 = 6 << 12;
        put(0, [0, 1], 0);
        (1..COMMANDS).for_each(|n| put(n, [NOTHING, 0], 0));
        put(COMMANDS, [NOTHING | 3 << 2, 0], LIST);
        let memory = Memory {
            ram: &ram,
            bytes: RAM as u32,
        };
        let mut chip = Screamer::default();
        for (offset, value) in [(0x0c, LIST), (0, 0x8000_8000)] {
            let access = Access::Write(&value.to_le_bytes());
            assert!(chip.access_channel(false, offset, access, &memory));
        }
        let start = std::time::Instant::now();
        chip.update(TIME_BASE_HZ.into(), &memory);
        assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
    }

    #[test]
    fn damaged_state_is_refused() {
        let setup = example();
        let memory = Memory {
            ram: &setup.ram,
            bytes: BYTES,
        };
        testing::damage(&setup.chip, Screamer::default, |chip| {
            for now in [0, u64::MAX / 4] {
                chip.update(now, &memory);
                chip.deadline();
                chip.take_interrupts();
                chip.access(FRAME_COUNT, Access::Read(&mut [0; 4]), now);
            }
        });
    }
}
