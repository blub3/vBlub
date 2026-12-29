//! Recording command streams and replaying them

mod stream;

use stream::*;
use vblub_radeon::card::{Board, Event};
use vblub_radeon::r300::Card;
use vblub_radeon::r300::registers as r;
use vblub_radeon::recording::{Recorder, Recording, ReplayError};
use vblub_state::testing::damage;
use vblub_state::{Reader, State, StateError, Writer};

const TEXTURE: u32 = 0x5000;

/// Changes a texture at each draw, as if it was also the target.
#[derive(Default)]
struct Painting {
    board: TestBoard,
    /// First byte of the texture at each draw
    seen: Vec<u8>,
    /// Wants a break after each draw
    breaks: bool,
    /// Wants one after each write to this register
    waits_for: Option<u32>,
    tired: bool,
}

impl Board for Painting {
    fn read(&mut self, address: u32, to: &mut [u8]) {
        self.board.read(address, to);
    }

    fn paused(&mut self) -> bool {
        self.tired
    }

    fn event(&mut self, event: Event) {
        if let Event::Register { address, .. } = event {
            self.tired |= self.waits_for == Some(address);
        }
        if matches!(event, Event::Draw(_)) {
            let texel = &mut self.board.memory[TEXTURE as usize];
            self.seen.push(*texel);
            self.tired = self.breaks;
            // Only every other draw changes something.
            *texel += (self.seen.len() % 2) as u8;
        }
        self.board.event(event);
    }
}

/// A texture of 4 by 4 texels with 8 bits, loaded into the output's register
fn textured() -> Vec<u32> {
    [
        set(r::US_CONFIG, &[1 << 3]),
        set(r::US_TEX_INST, &[1 << 15]),
        set(r::TX_ENABLE, &[1]),
        set(r::TX_FORMAT0, &[3 | 3 << 11]),
        set(r::TX_OFFSET, &[TEXTURE]),
    ]
    .concat()
}

/// A card that already has a state, and what is recorded from then on: vertices
/// from memory, an indirect buffer and register writes
fn record() -> (Recording, Painting) {
    let mut card = Card::default();
    let mut painting = Painting::default();
    let memory = &mut painting.board;
    memory.store(0x1000, &vertices(4));
    let draw = operation(0x34, &[control(TRIANGLES, FROM_ARRAYS, 3)]);
    memory.store(0x3000, &[draw.clone(), draw.clone()].concat());
    card.run(&[setup(), textured()].concat(), &mut painting);

    let mut recorder = Recorder::new(&card);
    let arrays = operation(0x2f, &[1, 8 | 8 << 8, 0x1000]);
    let inline = embedded(TRIANGLES, 3);
    let stream = [arrays, draw, inline.clone(), inline].concat();
    let (first, second) = stream.split_at(7);
    recorder.run(&mut card, first, &mut painting);
    recorder.run(&mut card, second, &mut painting);
    recorder.write_register(&mut card, r::CP_IB_BASE, 0x3000, &mut painting);
    recorder.write_register(&mut card, r::CP_IB_BUFSZ, 4, &mut painting);
    recorder.run(&mut card, &set(0x1720, &[1]), &mut painting);
    (recorder.finish(), painting)
}

fn replay(recording: &Recording) -> Result<(Vec<Event>, Vec<u8>), ReplayError> {
    let (mut events, mut seen) = (Vec::new(), Vec::new());
    recording.replay(&mut |event, textures| {
        if let Event::Draw(draw) = &event {
            seen.push(textures.get(&draw.textures[0]).unwrap()[0]);
        }
        events.push(event);
    })?;
    Ok((events, seen))
}

#[test]
fn replays_the_same() {
    let (recording, painting) = record();
    assert_eq!(painting.board.events.len(), 6);
    assert_eq!(painting.seen, [0, 1, 1, 2, 2]);
    let saved = recording.to_bytes();
    let loaded = Recording::from_bytes(&saved).unwrap();
    assert_eq!(loaded, recording);
    let expected = Ok((painting.board.events, painting.seen));
    assert_eq!(replay(&loaded), expected);
    assert_eq!(replay(&loaded), expected);
}

#[test]
fn breaks_are_recorded() {
    let mut card = Card::default();
    let mut painting = Painting::default();
    let draw = embedded(TRIANGLES, 3);
    painting.board.store(0x3000, &[draw.clone(), draw].concat());
    card.run(&[setup(), textured()].concat(), &mut painting);
    painting.breaks = true;
    let mut recorder = Recorder::new(&card);
    let size = 2 * embedded(TRIANGLES, 3).len() as u32;
    let stream = [set(r::CP_IB_BASE, &[0x3000, size]), set(0x1720, &[1])].concat();
    let taken = recorder.run(&mut card, &stream, &mut painting);
    assert_eq!((taken, card.is_running()), (3, true));
    assert_eq!(painting.seen.len(), 1);
    let mut rest = &stream[taken..];
    while !rest.is_empty() || card.is_running() {
        painting.tired = false;
        rest = &rest[recorder.run(&mut card, rest, &mut painting)..];
    }
    let recording = Recording::from_bytes(&recorder.finish().to_bytes()).unwrap();
    assert_eq!(painting.seen.len(), 2);
    let expected = Ok((painting.board.events, painting.seen));
    assert_eq!(replay(&recording), expected);
}

/// A driver lets the card wait for the screen between commands that neither read
/// nor draw, so nothing but the break itself says where that was.
#[test]
fn breaks_are_replayed_where_they_were() {
    const WAIT_UNTIL: u32 = 0x1720;
    const SCRATCH: u32 = 0x15e0;
    let mut card = Card::default();
    let mut painting = Painting::default();
    let wait = set(WAIT_UNTIL, &[1]);
    let [before, after] = [2, 3].map(|n| set(SCRATCH, &[n]));
    let draw = embedded(TRIANGLES, 3);
    let buffer = [&before, &before, &wait, &after, &wait, &wait, &draw, &after].map(|c| &c[..]);
    let buffer = buffer.concat();
    painting.board.store(0x3000, &buffer);
    card.run(&[setup(), textured()].concat(), &mut painting);
    painting.waits_for = Some(WAIT_UNTIL);
    let mut recorder = Recorder::new(&card);
    let start = set(r::CP_IB_BASE, &[0x3000, buffer.len() as u32]);
    // Outside of buffers, too
    let stream = [&before, &wait, &start, &after].map(|c| &c[..]).concat();
    let mut rest = &stream[..];
    let mut breaks = 0;
    while !rest.is_empty() || card.is_running() {
        rest = &rest[recorder.run(&mut card, rest, &mut painting)..];
        breaks += usize::from(painting.tired);
        painting.tired = false;
    }
    assert_eq!((breaks, painting.seen.len()), (4, 1));
    let recording = Recording::from_bytes(&recorder.finish().to_bytes()).unwrap();
    let expected = Ok((painting.board.events, painting.seen));
    assert_eq!(replay(&recording), expected);
}

/// Before version 5, breaks did not say where they were. They still are where the card
/// first asks for one, here right after a draw.
#[test]
fn older_recordings_can_be_read() {
    struct Old {
        card: Vec<u8>,
        commands: [Vec<u32>; 2],
    }
    impl State for Old {
        fn save(&self, to: &mut Writer) {
            to.section("radeon recording", 4, |to| {
                // For the 9700
                to.u8(0);
                to.bytes(&self.card);
                to.count(4);
                for (n, words) in self.commands.iter().enumerate() {
                    to.u8(0);
                    to.count(words.len());
                    words.iter().for_each(|word| to.u32(*word));
                    if n == 0 {
                        // A draw without textures, and the break
                        to.u8(4);
                        to.count(0);
                        to.u8(5);
                    }
                }
            });
        }

        fn restore(&mut self, _: &mut Reader) -> Result<(), StateError> {
            unreachable!()
        }
    }

    let mut card = Card::default();
    card.run(&setup(), &mut Painting::default());
    let after = set(0x15e0, &[3]);
    let old = Old {
        card: vblub_state::save(&card),
        commands: [[embedded(TRIANGLES, 3), after.clone()].concat(), after],
    };
    let recording = Recording::from_bytes(&vblub_state::save(&old)).unwrap();
    let mut events = Vec::new();
    let result = recording.replay(&mut |event, _| events.push(event));
    result.unwrap();
    assert!(matches!(
        events[..],
        [Event::Draw(_), Event::Register { value: 3, .. }]
    ));
}

#[test]
fn damaged_recordings() {
    let (recording, _) = record();
    let mut diverged = 0;
    damage(&recording, Recording::default, |recording| {
        diverged += usize::from(recording.replay(&mut |_, _| {}).is_err());
    });
    assert!(diverged > 0);
    assert!(Recording::from_bytes(b"something else").is_err());
}
