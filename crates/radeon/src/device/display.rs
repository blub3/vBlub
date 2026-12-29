//! What the card sends to its monitors: two *heads* ("CRTC"), each with its own
//! timing, palette and cursor
//!
//! Nothing here runs by itself. When something happens follows from the time at
//! which a mode was set.

use vblub_state::{Reader, State, StateError, Writer};

use super::bank::Bank;
use super::monitor::Monitor;
use super::shot::CURSOR_KINDS;
use super::{Host, Missing, Parts, registers as r};

/// Distance of the second head's registers from those of the first
const SECOND: u32 = 0x100;

/// The crystal that all clocks come from. Guess: as on other Radeons.
const REFERENCE_KHZ: u64 = 27_000;

/// Limits for the time of a frame, against nonsense
const FRAME_NS: std::ops::RangeInclusive<u64> = 1_000_000..=1_000_000_000;
/// If the clock is not set up: 60 Hz
const USUAL_FRAME_NS: u64 = 16_666_667;

/// Numbers of the registers behind `CLOCK_CNTL_INDEX`, from the X driver's
/// header
pub mod clock {
    pub const CLK_PIN_CNTL: u32 = 0x01;
    pub const PPLL_CNTL: u32 = 0x02;
    pub const PPLL_REF_DIV: u32 = 0x03;
    pub const PPLL_DIV_0: u32 = 0x04;
    pub const VCLK_ECP_CNTL: u32 = 0x08;
    pub const M_SPLL_REF_FB_DIV: u32 = 0x0a;
    pub const MCLK_CNTL: u32 = 0x12;
    pub const CLK_PWRMGT_CNTL: u32 = 0x14;
    pub const PLL_PWRMGT_CNTL: u32 = 0x15;
    pub const SCLK_CNTL2: u32 = 0x1e;
    pub const MCLK_MISC: u32 = 0x1f;
    pub const P2PLL_CNTL: u32 = 0x2a;
    pub const P2PLL_REF_DIV: u32 = 0x2b;
    pub const P2PLL_DIV_0: u32 = 0x2c;
    pub const PIXCLKS_CNTL: u32 = 0x2d;
    pub const HTOTAL2_CNTL: u32 = 0x2e;
    pub const SCLK_MORE_CNTL: u32 = 0x35;

    pub(in crate::device) fn is_known(n: u32) -> bool {
        matches!(
            n,
            CLK_PIN_CNTL..=0x0e
                | MCLK_CNTL..=PLL_PWRMGT_CNTL
                | SCLK_CNTL2
                | MCLK_MISC
                | P2PLL_CNTL..=HTOTAL2_CNTL
                | SCLK_MORE_CNTL
        )
    }
}

/// When a head is where, from its registers
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Timing {
    frame_ns: u64,
    /// Lines of a frame, and those that show something
    lines: u32,
    shown: u32,
}

#[derive(Debug, Default)]
struct Head {
    /// `None` while the head is off. Follows from the registers.
    timing: Option<Timing>,
    /// When the first frame of this timing began
    start: u64,
    /// Vertical blanks since then that were noticed
    noticed: u64,
    /// `CRTC_CRNT_FRAME`
    frames: u32,
    /// Whether there was a vertical blank since the driver last asked
    saved: bool,
    /// The picture's offset that is in use
    offset: u32,
    /// Whether another one waits for the vertical blank
    flips: bool,
}

/// 256 entries with 10 bits per color
pub(super) type Palette = [u32; 256];

pub(super) struct Display {
    heads: [Head; 2],
    palettes: Box<[Palette; 2]>,
    /// Behind `CLOCK_CNTL_INDEX`
    clocks: [u32; 64],
    monitor: Monitor,
    /// `WAIT_UNTIL`, while the commands wait
    waiting: u32,
}

impl Display {
    /// Where the picture of a head starts
    pub fn offset(&self, head: usize) -> u32 {
        self.heads[head].offset
    }

    pub fn palette(&self, head: usize) -> &Palette {
        &self.palettes[head]
    }
}

impl Default for Display {
    fn default() -> Self {
        let mut clocks = [0; 64];
        // Guess at what the card's firmware sets up: 324 MHz for the core and
        // 310.5 MHz for the memory
        clocks[clock::M_SPLL_REF_FB_DIV as usize] = 72 << 16 | 69 << 8 | 12;
        // Guess: until a driver loads one, the palette changes nothing.
        let palette = std::array::from_fn(|n| widen(n as u32 * 0x01_0101));
        Self {
            heads: Default::default(),
            palettes: Box::new([palette; 2]),
            clocks,
            monitor: Monitor::default(),
            waiting: 0,
        }
    }
}

/// From 8 to 10 bits per color
fn widen(color: u32) -> u32 {
    [16, 8, 0].into_iter().fold(0, |all, shift| {
        let value = color >> shift & 0xff;
        all << 10 | value << 2 | value >> 6
    })
}

/// From 10 to 8 bits per color
pub(super) fn narrow(color: u32) -> u32 {
    (color >> 22 & 0xff) << 16 | (color >> 12 & 0xff) << 8 | color >> 2 & 0xff
}

/// The register of a head
pub(super) fn of(head: usize, first: u32) -> u32 {
    match (head, first) {
        (0, _) => first,
        (_, r::CRTC_GEN_CNTL) => r::CRTC2_GEN_CNTL,
        (_, r::CRTC_STATUS) => r::CRTC2_STATUS,
        (_, r::CRTC_TILE_X0_Y0) => r::CRTC2_TILE_X0_Y0,
        _ => first + SECOND,
    }
}

impl Timing {
    fn new(head: usize, bank: &Bank, clocks: &[u32; 64]) -> Option<Self> {
        if bank.get(of(head, r::CRTC_GEN_CNTL)) >> 25 & 1 == 0 {
            return None;
        }
        let across = bank.get(of(head, r::CRTC_H_TOTAL_DISP));
        let down = bank.get(of(head, r::CRTC_V_TOTAL_DISP));
        let pixels = u64::from((across & 0x3ff) + 1) * 8;
        let lines = (down & 0x7ff) + 1;
        let shown = ((down >> 16 & 0x7ff) + 1).min(lines);

        let get = |n: u32| clocks[n as usize];
        let (source, reference, divider) = if head == 0 {
            let selected = bank.get(r::CLOCK_CNTL_INDEX) >> 8 & 3;
            (
                get(clock::VCLK_ECP_CNTL),
                // The R300 has this divider in another place than others.
                get(clock::PPLL_REF_DIV) >> 18 & 0x3ff,
                get(clock::PPLL_DIV_0 + selected),
            )
        } else {
            (
                get(clock::PIXCLKS_CNTL),
                get(clock::P2PLL_REF_DIV) & 0x3ff,
                get(clock::P2PLL_DIV_0),
            )
        };
        let after = [1, 2, 4, 8, 3, 16, 6, 12][divider as usize >> 16 & 7];
        let multiplier = u64::from(divider & 0x7ff);
        let frame_ns = if source & 3 == 3 && multiplier != 0 && reference != 0 {
            let clocks = pixels * u64::from(lines) * u64::from(reference) * after;
            clocks * 1_000_000 / (REFERENCE_KHZ * multiplier)
        } else {
            USUAL_FRAME_NS
        };
        Some(Self {
            frame_ns: frame_ns.clamp(*FRAME_NS.start(), *FRAME_NS.end()),
            lines,
            shown,
        })
    }

    /// Time from the start of a frame to that of a line, rounded up
    fn line_ns(self, line: u32) -> u64 {
        (self.frame_ns * u64::from(line)).div_ceil(u64::from(self.lines))
    }

    fn line(self, since_start: u64) -> u32 {
        let within = since_start % self.frame_ns;
        (within * u64::from(self.lines) / self.frame_ns) as u32
    }
}

impl Head {
    fn line(&self, now: u64) -> u32 {
        let since = now.saturating_sub(self.start);
        self.timing.map_or(0, |timing| timing.line(since))
    }

    /// The vertical blanks up to now
    fn blanks(&self, now: u64) -> u64 {
        let Some(timing) = self.timing else {
            return 0;
        };
        let since = now.saturating_sub(self.start);
        match since.checked_sub(timing.line_ns(timing.shown)) {
            Some(rest) => rest / timing.frame_ns + 1,
            None => 0,
        }
    }

    fn next_blank(&self) -> Option<u64> {
        let timing = self.timing?;
        let frames = self.noticed.saturating_mul(timing.frame_ns);
        let within = frames.saturating_add(timing.line_ns(timing.shown));
        Some(self.start.saturating_add(within))
    }

    fn is_blank(&self, now: u64) -> bool {
        let line = self.line(now);
        self.timing.is_none_or(|timing| line >= timing.shown)
    }
}

/// Bits in `GEN_INT_STATUS`: vertical blank and vertical sync of each head
const BLANK: [u32; 2] = [1 << 0 | 1 << 2, 1 << 9 | 1 << 6];

/// Bit of `CRTC_OFFSET_CNTL`: another picture is shown from the next line on
/// instead of from the next vertical blank. Here that is at once.
const FLIP_AT_LINE: u32 = 1 << 16;

/// Bits of `WAIT_UNTIL` that this model waits for
const WAIT_FLIP: u32 = 1 << 0;
const WAIT_LINES: u32 = 1 << 1 | 1 << 3;

impl Parts {
    /// Notices what happened up to now.
    pub fn update_display(&mut self) {
        for n in 0..2 {
            let head = &mut self.display.heads[n];
            let blanks = head.blanks(self.now);
            if blanks <= head.noticed {
                continue;
            }
            head.frames = head.frames.wrapping_add((blanks - head.noticed) as u32);
            head.noticed = blanks;
            head.saved = true;
            if std::mem::take(&mut head.flips) {
                head.offset = self.bank.get(of(n, r::CRTC_OFFSET));
            }
            self.raise(BLANK[n]);
        }
    }

    /// When the display does something that others notice
    pub fn display_deadline(&self) -> Option<u64> {
        let enabled = self.bank.get(r::GEN_INT_CNTL);
        let heads = self.display.heads.iter().zip(BLANK);
        let heads = heads.filter(|(head, bits)| head.flips || enabled & bits != 0);
        let blanks = heads.filter_map(|(head, _)| head.next_blank());
        let wait = Some(self.display.waiting).filter(|wait| *wait != 0);
        blanks
            .chain(wait.and_then(|wait| self.wait_ends(wait)))
            .min()
    }

    pub fn commands_wait(&self) -> bool {
        self.display.waiting != 0
    }

    /// Lets the commands go on if there is no reason to wait any more.
    pub fn check_wait(&mut self) {
        if self.commands_wait() && self.wait_ends(self.display.waiting).is_none() {
            self.display.waiting = 0;
        }
    }

    /// `WAIT_UNTIL` as a command. Everything else than the display is always
    /// ready.
    pub fn wait_until(&mut self, value: u32) {
        let value = value & (WAIT_FLIP | WAIT_LINES | 1 << 31);
        if self.wait_ends(value).is_some() {
            self.display.waiting = value;
        }
    }

    /// When a wait ends, if not now
    fn wait_ends(&self, value: u32) -> Option<u64> {
        let n = value as usize >> 31;
        let head = &self.display.heads[n];
        let timing = head.timing?;
        if value & WAIT_FLIP != 0 && head.flips {
            return head.next_blank();
        }
        let lines = self.bank.get(of(n, r::CRTC_GUI_TRIG_VLINE));
        // The first line and that behind the last one
        let [first, end] = [lines & 0x7ff, (lines >> 16 & 0x7ff) + 1];
        if value & WAIT_LINES == 0 || first >= end || first >= timing.lines {
            return None;
        }
        let outside = lines >> 15 & 1 != 0;
        let line = head.line(self.now);
        if (first..end).contains(&line) != outside {
            return None;
        }
        let target = if !outside {
            first
        } else if end < timing.lines {
            end
        } else if first > 0 {
            // The next frame starts outside.
            timing.lines
        } else {
            return None;
        };
        let since = self.now.saturating_sub(head.start);
        let mut frame = since / timing.frame_ns;
        if target <= line {
            frame += 1;
        }
        let at = frame.saturating_mul(timing.frame_ns);
        let at = at.saturating_add(timing.line_ns(target));
        Some(
            head.start
                .saturating_add(at)
                .max(self.now.saturating_add(1)),
        )
    }

    /// Follows a change of registers that the timing depends on.
    fn update_timing(&mut self) {
        for (n, head) in self.display.heads.iter_mut().enumerate() {
            let timing = Timing::new(n, &self.bank, &self.display.clocks);
            if timing != head.timing {
                head.timing = timing;
                head.start = self.now;
                head.noticed = 0;
                if timing.is_none() {
                    // No vertical blank will come.
                    head.flips = false;
                    head.offset = self.bank.get(of(n, r::CRTC_OFFSET));
                }
            }
        }
    }

    pub fn read_display(&mut self, address: u32, host: &mut dyn Host) -> Option<u32> {
        let head = &self.display.heads[usize::from(is_second(address))];
        Some(match address {
            r::CRTC_STATUS | r::CRTC2_STATUS => {
                u32::from(head.is_blank(self.now)) | u32::from(head.saved) << 1
            }
            r::CRTC_VLINE_CRNT_VLINE | r::CRTC2_VLINE_CRNT_VLINE => {
                self.bank.get(address) | head.line(self.now) << 16
            }
            r::CRTC_CRNT_FRAME | r::CRTC2_CRNT_FRAME => head.frames & 0x1f_ffff,
            r::CRTC_OFFSET | r::CRTC2_OFFSET => {
                self.bank.get(address) | u32::from(head.flips) << 30
            }
            r::CLOCK_CNTL_DATA => {
                let n = self.bank.get(r::CLOCK_CNTL_INDEX) & 0x3f;
                self.know_clock(n, None, host);
                let value = self.display.clocks[n as usize];
                match n {
                    // New dividers are always taken over already.
                    clock::PPLL_REF_DIV | clock::P2PLL_REF_DIV => value & !(1 << 15),
                    // The memory controller is idle, its delays are locked.
                    clock::CLK_PWRMGT_CNTL => value & !(1 << 16) | 1 << 19,
                    _ => value,
                }
            }
            r::PALETTE_DATA | r::PALETTE_30_DATA => {
                let index = self.bank.get(r::PALETTE_INDEX);
                let color = self.palette()[index as usize >> 16 & 0xff];
                let next = index.wrapping_add(1 << 16) & 0x00ff_00ff;
                self.bank.set(r::PALETTE_INDEX, next);
                if address == r::PALETTE_DATA {
                    narrow(color)
                } else {
                    color
                }
            }
            // The monitor is on the DVI connector. Guess: that one has this pair
            // of lines, as on most cards.
            r::GPIO_DVI_DDC => self.gpio(address, self.display.monitor.lines()),
            r::GPIO_VGA_DDC | r::GPIO_MONID | r::GPIO_CRT2_DDC => {
                let value = self.bank.get(address);
                self.gpio(address, driven(value))
            }
            // A monitor is connected.
            r::FP_GEN_CNTL => self.bank.get(address) | 1 << 8,
            // Transfers end at once and find nobody.
            r::I2C_CNTL_0 | r::DVI_I2C_CNTL_0 => {
                let value = self.bank.get(address);
                if value & I2C_GO != 0 {
                    value & !I2C_GO | I2C_DONE | I2C_NACK
                } else {
                    value
                }
            }
            _ => return None,
        })
    }

    fn gpio(&self, address: u32, lines: [bool; 2]) -> u32 {
        let [data, clock] = lines.map(u32::from);
        self.bank.get(address) | data << 8 | clock << 9
    }

    /// The palette that `DAC_CNTL2` selects
    fn palette(&mut self) -> &mut Palette {
        let n = self.bank.get(r::DAC_CNTL2) >> 5 & 1;
        &mut self.display.palettes[n as usize]
    }

    /// Follows writes to registers, which already have their values.
    pub fn write_display(&mut self, address: u32, value: u32, mask: u32, host: &mut dyn Host) {
        let n = usize::from(is_second(address));
        match address {
            r::CRTC_STATUS | r::CRTC2_STATUS if value & mask & 2 != 0 => {
                self.display.heads[n].saved = false;
            }
            r::CRTC_GEN_CNTL
            | r::CRTC2_GEN_CNTL
            | r::CRTC_H_TOTAL_DISP
            | r::CRTC2_H_TOTAL_DISP
            | r::CRTC_V_TOTAL_DISP
            | r::CRTC2_V_TOTAL_DISP
            | r::CLOCK_CNTL_INDEX => {
                if matches!(address, r::CRTC_GEN_CNTL | r::CRTC2_GEN_CNTL) {
                    self.check_control(self.bank.get(address), host);
                }
                self.update_timing();
            }
            r::CLOCK_CNTL_DATA => {
                let index = self.bank.get(r::CLOCK_CNTL_INDEX);
                // Writing has to be allowed.
                if index >> 7 & 1 != 0 {
                    self.know_clock(index & 0x3f, Some(value), host);
                    let register = &mut self.display.clocks[index as usize & 0x3f];
                    *register = *register & !mask | value & mask;
                    self.update_timing();
                }
            }
            r::CRTC_OFFSET | r::CRTC2_OFFSET => {
                let control = self.bank.get(of(n, r::CRTC_OFFSET_CNTL));
                let head = &mut self.display.heads[n];
                head.flips = control & FLIP_AT_LINE == 0 && head.timing.is_some();
                if !head.flips {
                    head.offset = self.bank.get(address);
                }
            }
            r::PALETTE_DATA | r::PALETTE_30_DATA => {
                let index = self.bank.get(r::PALETTE_INDEX);
                let color = if address == r::PALETTE_DATA {
                    widen(value)
                } else {
                    value & 0x3fff_ffff
                };
                self.palette()[index as usize & 0xff] = color;
                let next = index & !0xff | index.wrapping_add(1) & 0xff;
                self.bank.set(r::PALETTE_INDEX, next);
            }
            r::GPIO_DVI_DDC => {
                let [data, clock] = driven(self.bank.get(address));
                self.display.monitor.drive(data, clock);
            }
            _ => {}
        }
    }

    /// Width and height of what a head shows, if it is on
    pub fn size(&self, n: usize) -> Option<[u32; 2]> {
        let height = self.display.heads.get(n)?.timing?.shown;
        let total = self.bank.get(of(n, r::CRTC_H_TOTAL_DISP));
        Some([((total >> 16 & 0x1ff) + 1) * 8, height])
    }

    fn know_clock(&mut self, n: u32, written: Option<u32>, host: &mut dyn Host) {
        if !clock::is_known(n) {
            self.report(super::Space::Clock, n, written, host);
        }
    }

    /// Reports what we show differently.
    fn check_control(&mut self, value: u32, host: &mut dyn Host) {
        if value >> 16 & 1 != 0 && !CURSOR_KINDS.contains(&(value >> 20 & 7)) {
            self.miss(Missing::CursorKind, host);
        }
        if value >> 25 & 1 != 0 && !(1..=6).contains(&(value >> 8 & 0xf)) {
            self.miss(Missing::DisplayedPixels, host);
        }
    }
}

const I2C_DONE: u32 = 1 << 0;
const I2C_NACK: u32 = 1 << 1;
const I2C_GO: u32 = 1 << 12;

/// Data and clock as the card drives them. Only enabled lines are driven.
fn driven(value: u32) -> [bool; 2] {
    [0, 1].map(|line| value >> (16 + line) & 1 == 0 || value >> line & 1 != 0)
}

fn is_second(address: u32) -> bool {
    (0x300..0x400).contains(&address)
}

impl State for Display {
    fn save(&self, to: &mut Writer) {
        let Self {
            heads,
            palettes,
            clocks,
            monitor,
            waiting,
        } = self;
        to.section("radeon display", 1, |to| {
            for head in heads {
                let Head {
                    timing: _,
                    start,
                    noticed,
                    frames,
                    saved,
                    offset,
                    flips,
                } = head;
                to.u64s(&[*start, *noticed]);
                to.u32(*frames);
                to.bool(*saved);
                to.u32(*offset);
                to.bool(*flips);
            }
            palettes.iter().for_each(|palette| to.u32s(palette));
            to.u32s(clocks);
            monitor.save(to);
            to.u32(*waiting);
        });
    }

    /// Needs [`Display::follow`] afterwards.
    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        from.section("radeon display", 1, |from, _version| {
            for head in &mut self.heads {
                [head.start, head.noticed] = from.u64s()?;
                head.frames = from.u32()?;
                head.saved = from.bool()?;
                head.offset = from.u32()?;
                head.flips = from.bool()?;
            }
            for palette in self.palettes.iter_mut() {
                *palette = from.u32s()?;
            }
            self.clocks = from.u32s()?;
            self.monitor.restore(from)?;
            self.waiting = from.u32()?;
            Ok(())
        })
    }
}

impl Display {
    /// Sets what follows from the registers.
    pub fn follow(&mut self, bank: &Bank) {
        for (n, head) in self.heads.iter_mut().enumerate() {
            head.timing = Timing::new(n, bank, &self.clocks);
        }
    }
}
