//! Command packets: how they reach registers and become primitives

mod stream;

use stream::*;
use vblub_radeon::card::{Board, Broken, Event};
use vblub_radeon::draw::{DrawError, Swap, Topology};
use vblub_radeon::r300::Card;
use vblub_radeon::r300::registers as r;
use vblub_radeon::shader::{Place, Problem};
use vblub_state::testing::{damage, transfer};

/// Indices of a draw
fn indices(mut board: TestBoard) -> Vec<u32> {
    board.draw().indices
}

#[test]
fn packets_of_type_0_1_and_2_write_registers() {
    let mut card = Card::default();
    let mut board = TestBoard::default();
    let stream = [
        set(r::GA_POINT_S0, &[1, 2, 3]),
        feed(r::GB_SELECT, &[4, 5]),
        vec![2 << 30],
        // Reaches only the first 8 KB
        vec![1 << 30 | ((0x1d9c / 4) << 11) | (0x1d98 / 4), 6, 7],
        operation(0x10, &[r::GB_SELECT / 4, 0]),
    ];
    card.run(&stream.concat(), &mut board);
    assert_eq!(board.events, []);
    let read = |address| card.read_register(address).unwrap();
    assert_eq!([0, 4, 8].map(|n| read(r::GA_POINT_S0 + n)), [1, 2, 3]);
    assert_eq!(read(r::GB_SELECT), 5);
    assert_eq!(read(0x2098), 6);
    assert_eq!(read(0x209c), 7);
}

#[test]
fn viewport_registers_have_two_addresses() {
    let mut card = Card::default();
    card.write_register(0x1dac, 5, &mut TestBoard::default());
    assert_eq!(card.read_register(0x20ac), Some(5));
    assert_eq!(card.read_register(0x1dac), Some(5));
    assert_eq!(card.read_register(0x1db0), None);
}

/// The packet for index buffers can fill any registers.
#[test]
fn registers_from_memory() {
    let mut card = Card::default();
    let mut board = TestBoard::default();
    board.store(0x3000, &[1, 2, 3, 4, 5, 6]);
    let target = (r::GA_POINT_S0 / 4) | (2 << 16);
    card.run(&operation(0x33, &[target, 0x3000, 5]), &mut board);
    let values = [0, 4, 8, 12].map(|n| card.read_register(r::GA_POINT_S0 + n));
    assert_eq!(values, [3, 4, 5, 0].map(Some));
    assert_eq!(card.read_register(r::CP_IB2_BASE), Some(0x3000));
    assert_eq!(card.read_register(r::CP_IB2_BUFSZ), Some(5));
}

/// 2D commands and registers are for the board, and so is what tells it to
/// write to memory.
#[test]
fn the_rest_goes_to_the_board() {
    let board = run(&[
        set(0x1720, &[1]),
        operation(0x9b, &[2, 3]),
        set(r::ZB_ZPASS_DATA, &[0]),
        set(r::ZB_DEPTHPITCH, &[2 << 19]),
        set(r::ZB_ZPASS_ADDR, &[4]),
        set(r::SU_REG_DEST, &[1 << 3]),
        set(r::ZB_ZPASS_ADDR, &[8]),
        set(r::TX_INVALTAGS, &[0]),
    ]
    .concat());
    let register = |address, value| Event::Register { address, value };
    let count = |address, is_first_pipe| Event::PixelCount {
        address,
        is_first_pipe,
        swap: Swap::Bytes32,
    };
    let packet = Event::Packet {
        opcode: 0x9b,
        body: vec![2, 3],
    };
    assert_eq!(
        board.events,
        [
            register(0x1720, 1),
            packet,
            Event::CountPixels,
            count(4, true),
            count(8, false),
            register(r::TX_INVALTAGS, 0),
        ]
    );
}

#[test]
fn commands_can_be_split_anywhere() {
    let stream = [setup(), embedded(TRIANGLES, 3), embedded(6, 4)].concat();
    let whole = run(&stream).events;
    assert_eq!(whole.len(), 2);
    let mut card = Card::default();
    let mut board = TestBoard::default();
    for word in stream {
        card.run(&[word], &mut board);
    }
    assert_eq!(board.events, whole);
}

#[test]
fn indirect_buffers() {
    let direct = run(&[setup(), embedded(TRIANGLES, 3)].concat()).events;
    let mut board = TestBoard::default();
    let (setup, draw) = (setup(), embedded(TRIANGLES, 3));
    // The first buffer starts the second one between its own commands.
    let second = set(r::CP_IB2_BASE, &[0x4000, setup.len() as u32]);
    let first = [second, draw].concat();
    board.store(0x1000, &first);
    board.store(0x4000, &setup);
    let start = set(r::CP_IB_BASE, &[0x1000, first.len() as u32]);
    Card::default().run(&start, &mut board);
    assert_eq!(board.events, direct);
}

/// Wants a break after so many commands.
struct Lazy {
    board: TestBoard,
    work: u32,
}

impl Board for Lazy {
    fn read(&mut self, address: u32, to: &mut [u8]) {
        self.board.read(address, to);
    }

    fn paused(&mut self) -> bool {
        // Asked before every command
        self.work = self.work.saturating_sub(1);
        self.work == 0
    }

    fn event(&mut self, event: Event) {
        self.board.event(event);
    }
}

/// Buffers in buffers, one of them started again and again, and registers from
/// memory that draw
fn buffers_in_buffers() -> (TestBoard, Vec<u32>) {
    let mut board = TestBoard::default();
    let arrays = operation(0x2f, &[1, 8 | 8 << 8, 0x6000]);
    board.store(0x6000, &vertices(1));
    let points = control(1, FROM_ARRAYS, 1);
    board.store(0x5000, &[points; 5]);
    let same = 1 << 31;
    let fill = operation(0x33, &[same | (r::VAP_VF_CNTL / 4), 0x5000, 5]);
    let inner = [embedded(TRIANGLES, 3), fill, set(0x1720, &[1])].concat();
    board.store(0x4000, &inner);
    let again = set(r::CP_IB2_BASE, &[0x4000, inner.len() as u32]);
    let outer = [again.clone(), again.clone(), set(0x1720, &[2]), again].concat();
    board.store(0x1000, &outer);
    let start = set(r::CP_IB_BASE, &[0x1000, outer.len() as u32]);
    (board, [setup(), arrays, start, set(0x1720, &[3])].concat())
}

#[test]
fn breaks_change_nothing() {
    let (mut board, stream) = buffers_in_buffers();
    let mut card = Card::default();
    assert_eq!(card.run(&stream, &mut board), stream.len());
    let expected = board.events;
    let draws = |event: &&Event| matches!(event, Event::Draw(_));
    assert_eq!(expected.iter().filter(draws).count(), 3 * (1 + 5));

    for work in [2, 3, 7, 20] {
        let (board, stream) = buffers_in_buffers();
        let mut lazy = Lazy { board, work: 0 };
        let mut card = Card::default();
        let mut rest = &stream[..];
        let mut breaks = 0;
        while !rest.is_empty() || card.is_running() {
            lazy.work = work;
            rest = &rest[card.run(rest, &mut lazy)..];
            // Another card goes on after each break.
            let mut other = Card::default();
            transfer(&card, &mut other);
            card = other;
            breaks += 1;
            assert!(breaks < 1000);
        }
        assert!(breaks > 3, "{breaks}");
        assert_eq!(lazy.board.events, expected, "{work}");
    }
}

#[test]
fn broken_buffers() {
    let mut board = TestBoard::default();
    // Starts itself, then ends within a packet
    let start = set(r::CP_IB_BASE, &[0x1000, 4]);
    board.store(0x1000, &[start.clone(), vec![0]].concat());
    Card::default().run(&start, &mut board);
    let [incomplete, nested] = [Broken::IncompletePacket, Broken::NestedBuffers].map(Event::Broken);
    assert_eq!(board.events, [nested, incomplete.clone(), incomplete]);
    let short = Broken::ShortPacket { opcode: 0x28 };
    let board = run(&operation(0x28, &[0]));
    assert_eq!(board.events, [Event::Broken(short)]);
}

/// Four vertices in memory at 0x1000, position and color in different arrays
fn arrays() -> (TestBoard, Vec<u32>) {
    let mut board = TestBoard::default();
    for n in 0..4 {
        board.store(0x1000 + n * 20, &floats([n as f32, 0.0, 0.0, 1.0]));
        board.store(0x2000 + n * 16, &floats([0.0, n as f32, 0.0, 1.0]));
    }
    let sizes = 4 | 5 << 8 | 4 << 16 | 4 << 24;
    let load = operation(0x2f, &[2, sizes, 0x1000, 0x2000]);
    (board, [setup(), load].concat())
}

#[test]
fn vertices_from_arrays() {
    let (mut board, stream) = arrays();
    let mut card = Card::default();
    card.run(&stream, &mut board);
    let list = [0, control(TRIANGLES, FROM_ARRAYS, 3)];
    for packet in [operation(0x28, &list), operation(0x34, &list[1..])] {
        card.run(&packet, &mut board);
        let draw = board.draw();
        assert_eq!(draw.vertex_count, 3);
        assert_eq!(draw.indices, [2, 0, 1]);
        let [position, color] = &draw.inputs[..] else {
            panic!("{:?}", draw.inputs)
        };
        assert_eq!((position.index, color.index), (0, 1));
        for n in 0..3 {
            assert_eq!(position.values[n], [n as f32, 0.0, 0.0, 1.0]);
            assert_eq!(color.values[n], [0.0, n as f32, 0.0, 1.0]);
        }
    }
}

#[test]
fn indices_from_commands_and_memory() {
    let (mut board, stream) = arrays();
    let mut card = Card::default();
    card.run(&stream, &mut board);
    let small = control(TRIANGLES, FROM_INDICES, 3);
    let large = small | 1 << 11;
    board.store(0x3000, &[9, 3 | 1 << 16, 3]);
    let indirect = |target, skip: u32| {
        let start = operation(0x36, &[small]);
        let fetch = operation(0x33, &[target | skip << 16, 0x3000, 2 + skip]);
        [start, fetch].concat()
    };
    for packets in [
        operation(0x2a, &[0, small, 3 | 1 << 16, 3]),
        operation(0x36, &[large, 3, 1, 3]),
        // To the same register again and again, or to all in turn
        indirect((1 << 31) | (r::VAP_PORT_IDX / 4), 1),
        indirect(r::VAP_PORT_IDX / 4, 1),
        // Without any packet for drawing
        [
            set(r::VAP_VF_CNTL, &[small]),
            set(r::VAP_PORT_IDX, &[3 | 1 << 16, 3]),
        ]
        .concat(),
    ] {
        card.run(&packets, &mut board);
        let draw = board.draw();
        // Vertices 3 and 1, of which only those two are read
        assert_eq!(draw.vertex_count, 2);
        assert_eq!(
            draw.inputs[0].values,
            [[3.0, 0.0, 0.0, 1.0], [1.0, 0.0, 0.0, 1.0]]
        );
        assert_eq!(draw.indices, [0, 0, 1]);
    }
    // Limits for the indices
    let limits = set(r::VAP_VF_MAX_VTX_INDX, &[2, 1]);
    let draw = operation(0x36, &[large, 0, 3, u32::MAX]);
    card.run(&[limits, draw].concat(), &mut board);
    let draw = board.draw();
    assert_eq!(draw.inputs[0].values.len(), 2);
    assert_eq!(draw.inputs[0].values.map_first(), [1.0, 2.0]);
}

/// Numbers next to each other and far apart are looked up in different ways.
#[test]
fn vertices_far_apart_are_read_once_each() {
    let (mut board, stream) = arrays();
    let mut card = Card::default();
    card.run(&stream, &mut board);
    for far in [3, 200, 5000] {
        board.store(0x1000 + far * 20, &floats([far as f32, 0.0, 0.0, 1.0]));
        let large = control(TRIANGLES, FROM_INDICES, 6) | 1 << 11;
        let indices = operation(0x36, &[large, far, 1, 2, 2, 1, far]);
        card.run(&indices, &mut board);
        let draw = board.draw();
        assert_eq!(draw.vertex_count, 3);
        assert_eq!(draw.inputs[0].values.map_first(), [far as f32, 1.0, 2.0]);
        assert_eq!(draw.indices, [2, 0, 1, 0, 2, 1]);
    }
}

trait First {
    fn map_first(&self) -> Vec<f32>;
}

impl First for Vec<[f32; 4]> {
    fn map_first(&self) -> Vec<f32> {
        self.iter().map(|v| v[0]).collect()
    }
}

#[test]
fn swapped_vertices() {
    for (mode, stored) in [
        (0, 0x1122_3344),
        (1, 0x2211_4433),
        (2, 0x4433_2211),
        (3, 0x3344_1122),
    ] {
        let mut board = TestBoard::default();
        board.store(0x1000, &[stored]);
        let stream = [
            setup(),
            set(r::VAP_CNTL_STATUS, &[mode]),
            set(r::VAP_PROG_STREAM_CNTL, &[LAST]),
            operation(0x2f, &[1, 1, 0x1000]),
            operation(0x34, &[control(1, FROM_ARRAYS, 1)]),
        ];
        Card::default().run(&stream.concat(), &mut board);
        let value = board.draw().inputs[0].values[0][0];
        assert_eq!(value.to_bits(), 0x1122_3344, "mode {mode}");
    }
}

/// Vertices for each provoking vertex setting: first, second, third, last
#[test]
fn every_primitive() {
    use Topology::{Lines, Points, Triangles};
    let cases: [(u32, u32, Topology, [&[u32]; 4]); 11] = [
        (1, 2, Points, [&[0, 1]; 4]),
        // The fifth vertex is no line.
        (
            2,
            5,
            Lines,
            [&[0, 1, 2, 3], &[1, 0, 3, 2], &[1, 0, 3, 2], &[1, 0, 3, 2]],
        ),
        (
            3,
            3,
            Lines,
            [&[0, 1, 1, 2], &[1, 0, 2, 1], &[1, 0, 2, 1], &[1, 0, 2, 1]],
        ),
        (
            12,
            3,
            Lines,
            [
                &[0, 1, 1, 2, 2, 0],
                &[1, 0, 2, 1, 0, 2],
                &[1, 0, 2, 1, 0, 2],
                &[1, 0, 2, 1, 0, 2],
            ],
        ),
        (
            4,
            7,
            Triangles,
            [
                &[0, 1, 2, 3, 4, 5],
                &[1, 2, 0, 4, 5, 3],
                &[2, 0, 1, 5, 3, 4],
                &[2, 0, 1, 5, 3, 4],
            ],
        ),
        (
            5,
            4,
            Triangles,
            [
                &[0, 1, 2, 0, 2, 3],
                &[1, 2, 0, 2, 3, 0],
                &[2, 0, 1, 3, 0, 2],
                &[2, 0, 1, 3, 0, 2],
            ],
        ),
        // The second triangle is 2, 1, 3.
        (
            6,
            4,
            Triangles,
            [
                &[0, 1, 2, 1, 3, 2],
                &[1, 2, 0, 2, 1, 3],
                &[2, 0, 1, 3, 2, 1],
                &[2, 0, 1, 3, 2, 1],
            ],
        ),
        (
            13,
            5,
            Triangles,
            [
                &[1, 2, 3, 1, 3, 0],
                &[2, 3, 0, 2, 0, 1],
                &[3, 0, 1, 3, 1, 2],
                &[3, 0, 1, 3, 1, 2],
            ],
        ),
        // Around each quad are 0, 1, 3, 2 and 2, 3, 5, 4.
        (
            14,
            6,
            Triangles,
            [
                &[1, 3, 2, 1, 2, 0, 3, 5, 4, 3, 4, 2],
                &[3, 2, 0, 3, 0, 1, 5, 4, 2, 5, 2, 3],
                &[2, 0, 1, 2, 1, 3, 4, 2, 3, 4, 3, 5],
                &[2, 0, 1, 2, 1, 3, 4, 2, 3, 4, 3, 5],
            ],
        ),
        (
            15,
            4,
            Triangles,
            [
                &[1, 2, 3, 1, 3, 0],
                &[2, 3, 0, 2, 0, 1],
                &[3, 0, 1, 3, 1, 2],
                &[0, 1, 2, 0, 2, 3],
            ],
        ),
        // Too few vertices for anything
        (6, 2, Triangles, [&[]; 4]),
    ];
    for (kind, count, topology, expected) in cases {
        for (provoking, expected) in expected.into_iter().enumerate() {
            let shading = set(r::GA_COLOR_CONTROL, &[0xaaaa | (provoking as u32) << 16]);
            let mut board = run(&[setup(), shading, embedded(kind, count)].concat());
            let draw = board.draw();
            assert_eq!(draw.topology, topology);
            assert_eq!(draw.indices, expected, "kind {kind}, provoking {provoking}");
        }
    }
}

#[test]
fn primitives_that_draw_nothing() {
    assert_eq!(run(&[setup(), embedded(0, 3)].concat()).events, []);
    assert_eq!(
        indices(run(&[setup(), embedded(TRIANGLES, 0)].concat())),
        []
    );
    let mut board = run(&[setup(), embedded(8, 3)].concat());
    let register = "VAP_VF_CNTL";
    assert_eq!(board.error(), DrawError::Reserved { register, value: 8 });
}

#[test]
fn primitives_without_all_their_data() {
    let start = operation(0x35, &[control(TRIANGLES, EMBEDDED, 3), 1, 2]);
    let mut board = run(&[setup(), start, embedded(TRIANGLES, 3)].concat());
    assert_eq!(
        board.events.remove(0),
        Event::Broken(Broken::IncompletePrimitive)
    );
    assert_eq!(board.draw().indices, [2, 0, 1]);

    let size = set(r::VAP_VTX_SIZE, &[7]);
    let mut board = run(&[setup(), size, embedded(TRIANGLES, 3)].concat());
    assert_eq!(board.error(), DrawError::ShortVertex);

    // The size of the vertices changes when some are already there.
    let parts = [
        setup(),
        set(r::VAP_VF_CNTL, &[control(TRIANGLES, EMBEDDED, 3)]),
        set(r::VAP_VTX_SIZE, &[12]),
        feed(r::VAP_PORT_DATA, &vertices(3)),
    ];
    assert_eq!(run(&parts.concat()).error(), DrawError::ShortVertex);
}

/// A program that cannot be decoded costs only the draws that use it.
#[test]
fn unknown_programs_do_not_stop_the_card() {
    let draw = || embedded(TRIANGLES, 3);
    let good = setup();
    let bad_vertex = vertex_program(&[[0x00f0_021f, 0, 0, 0]]);
    let bad_fragment = set(r::US_ALU_RGB_INST, &[15 << 23]);
    let stream = [
        good.clone(),
        bad_vertex,
        draw(),
        draw(),
        good.clone(),
        draw(),
    ];
    let mut board = run(&[&stream.concat()[..], &bad_fragment, &draw(), &good, &draw()].concat());
    let kinds: Vec<_> = board
        .events
        .iter()
        .map(|event| match event {
            Event::Draw(_) => "draw",
            Event::Undrawable(DrawError::VertexProgram(error)) => {
                assert_eq!(error.place, Place::Vertex(0));
                assert!(matches!(error.problem, Problem::Reserved { .. }));
                "vertex"
            }
            Event::Undrawable(DrawError::FragmentProgram(_)) => "fragment",
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(kinds, ["vertex", "vertex", "draw", "fragment", "draw"]);
    // The message names the program and what is wrong.
    let Event::Undrawable(error) = board.events.swap_remove(0) else {
        panic!()
    };
    let text = error.to_string();
    assert!(text.starts_with("vertex program: "), "{text}");
}

/// Everything in the state at once: a packet and a primitive are incomplete, and
/// vectors are half written.
fn interrupted() -> (Card, Vec<u32>) {
    let mut card = Card::default();
    let mut board = TestBoard::default();
    let primitive = embedded(TRIANGLES, 3);
    let (first, second) = primitive.split_at(10);
    card.run(&setup(), &mut board);
    card.run(&set(r::VAP_PVS_VECTOR_INDX, &[512, 7, 8]), &mut board);
    let control = first[1];
    card.write_register(r::VAP_VF_CNTL, control, &mut board);
    for &word in &first[2..] {
        card.write_register(r::VAP_PORT_DATA, word, &mut board);
    }
    // The rest of the vertices, but not all words of the packet
    let rest = feed(r::VAP_PORT_DATA, second);
    let (now, later) = rest.split_at(4);
    card.run(now, &mut board);
    assert_eq!(board.events, []);
    let mut later = later.to_vec();
    later.extend(set(r::VAP_PVS_VECTOR_DATA, &[9]));
    later.extend(embedded(TRIANGLES, 3));
    (card, later)
}

#[test]
fn state_can_be_transferred() {
    let (mut card, rest) = interrupted();
    let mut other = Card::default();
    // Its programs are decoded and must be forgotten.
    let different = [setup(), fragment_copy(3), embedded(TRIANGLES, 3)].concat();
    other.run(&different, &mut TestBoard::default());
    transfer(&card, &mut other);
    let [mut a, mut b] = [TestBoard::default(), TestBoard::default()];
    card.run(&rest, &mut a);
    other.run(&rest, &mut b);
    assert_eq!(a.events, b.events);
    let [Event::Draw(_), Event::Draw(draw)] = &a.events[..] else {
        panic!("{:?}", a.events)
    };
    assert_eq!(draw.vertex_block[0].map(f32::to_bits), [7, 8, 9, 0]);
}

/// The mask for clearing colors waits for a draw that uses it.
#[test]
fn clears_wait_in_the_state() {
    let mut card = Card::default();
    let clear = [
        setup(),
        operation(0x38, &[0, 40, 0]),
        operation(0x32, &[0, 20, 0]),
    ]
    .concat();
    let mut board = TestBoard::default();
    card.run(&clear, &mut board);
    assert_eq!(board.events, []);
    let mut other = Card::default();
    transfer(&card, &mut other);
    let rest = [
        // Not in use yet
        embedded(TRIANGLES, 3),
        set(r::GB_AA_CONFIG, &[1]),
        set(r::RB3D_CMASK_PITCH, &[64]),
        set(r::RB3D_CCTL, &[1 << 10]),
        embedded(TRIANGLES, 3),
        embedded(TRIANGLES, 3),
        // The mask for depths, which was not in use until now
        set(r::GB_AA_CONFIG, &[0]),
        set(r::ZB_CNTL, &[2]),
        set(r::ZB_FORMAT, &[2]),
        set(r::ZB_ZMASK_PITCH, &[64]),
        set(r::ZB_BW_CNTL, &[1 << 2]),
        embedded(TRIANGLES, 3),
    ];
    other.run(&rest.concat(), &mut board);
    let corners = board.events.iter().map(|event| match event {
        Event::Draw(draw) => (draw.vertex_count, draw.areas[0].bottom),
        event => panic!("{event:?}"),
    });
    let corners: Vec<_> = corners.collect();
    assert_eq!(corners.len(), 6);
    assert_eq!(corners[1], (4, 40 * 512 / 64));
    assert_eq!(corners[4], (4, 20 * 512 / 64));
    // Another value, which nobody has documented
    for opcode in [0x38, 0x32] {
        let body = [0, 40, 1];
        card.run(&operation(opcode, &body), &mut board);
        let body = body.to_vec();
        assert_eq!(board.events.pop(), Some(Event::Packet { opcode, body }));
    }
}

/// Leopard's driver gives each window its own part of the mask.
#[test]
fn windows_share_the_mask_for_depths() {
    let window = |mask: u32, words: u32, depths: u32| {
        let state = [
            set(r::ZB_ZMASK_OFFSET, &[mask]),
            set(r::ZB_DEPTHOFFSET, &[depths]),
        ];
        (operation(0x32, &[mask, words, 0]), state.concat())
    };
    let (first, use_first) = window(0, 20, 0x10_0000);
    let (second, use_second) = window(20 * 32, 40, 0x20_0000);
    let setup = [
        setup(),
        set(r::ZB_CNTL, &[2]),
        set(r::ZB_FORMAT, &[2]),
        set(r::ZB_ZMASK_PITCH, &[64]),
        set(r::ZB_BW_CNTL, &[1 << 2]),
    ];
    // What is filled, by address and lines, among triangles
    let fills = |stream: &[&[u32]]| {
        let mut board = TestBoard::default();
        Card::default().run(&[setup.concat(), stream.concat()].concat(), &mut board);
        let draws = board.events.iter().map(|event| match event {
            Event::Draw(draw) => draw,
            event => panic!("{event:?}"),
        });
        draws
            .filter(|draw| draw.vertex_count == 4)
            .map(|draw| (draw.depth.unwrap().address, draw.areas[0].bottom / 8))
            .collect::<Vec<_>>()
    };
    let draw = embedded(TRIANGLES, 3);
    let both = [
        &*first,
        &second,
        &use_second,
        &draw,
        &use_first,
        &draw,
        &draw,
    ];
    assert_eq!(fills(&both), [(0x20_0000, 40), (0x10_0000, 20)]);
    // Clears of others wait.
    assert_eq!(fills(&[&second, &use_first, &draw]), []);
    // A larger window took the place of both.
    let (large, _) = window(0, 60, 0x10_0000);
    let all = [&*second, &large, &use_second, &draw, &use_first, &draw];
    assert_eq!(fills(&all), [(0x10_0000, 60)]);
}

#[test]
fn damaged_state() {
    let (card, rest) = interrupted();
    damage(&card, Card::default, |card| {
        card.run(&rest, &mut TestBoard::default());
    });
}

/// Any commands do something without a panic.
#[test]
fn random_commands() {
    let mut random = Random(1);
    let setup = setup();
    let mut counts = [0; 2];
    for _ in 0..400 {
        let mut card = Card::default();
        let mut board = TestBoard::default();
        card.run(&setup, &mut board);
        for _ in 0..40 {
            let address = 0x2000 + random.next() % 0x3000;
            // Mostly values with few bits, which more often mean something
            let value = random.next() & random.next() & random.next();
            // No huge primitives from here
            if !(r::VAP_VF_CNTL..r::VAP_VF_CNTL + 4).contains(&address) {
                card.write_register(address, value, &mut board);
            }
        }
        let kind = 1 + random.next() % 6;
        card.run(&embedded(kind, 6), &mut board);
        card.run(
            &operation(0x34, &[control(kind, FROM_ARRAYS, 6)]),
            &mut board,
        );
        for event in board.events {
            match event {
                Event::Draw(_) => counts[0] += 1,
                Event::Undrawable(_) => counts[1] += 1,
                _ => {}
            }
        }
    }
    assert!(counts[0] > 50 && counts[1] > 50, "{counts:?}");
}

const POINTS: u32 = 1;
const QUADS: u32 = 13;
const POLYGON: u32 = 15;

/// A primitive from registers: the visibility of the edge after each vertex, and
/// a color and a position that end it
fn from_registers(kind: u32, edges: &[u32]) -> Vec<u32> {
    let mut stream = [
        // Position and first color
        set(r::VAP_VTX_ASSEMBLY, &[1 | 1 << 2]),
        set(r::VAP_VF_CNTL, &[kind]),
    ]
    .concat();
    for (n, &edge) in (0u8..).zip(edges) {
        let n = f32::from(n);
        stream.extend(set(r::VAP_VTX_ST_CLR_0_R, &floats([n, 0.5, 0.25, 1.0])));
        stream.extend(set(r::VAP_VTX_ST_EDGE_FLAGS, &[edge]));
        stream.extend(set(r::VAP_VTX_ST_POS_0_X_4, &floats([n, 2.0, 3.0, 4.0])));
    }
    stream.extend(set(r::VAP_VTX_ST_END_OF_PKT, &[0]));
    stream
}

#[test]
fn vertices_can_come_from_registers() {
    let mut board = TestBoard::default();
    let mut card = Card::default();
    card.run(&setup(), &mut board);
    // A break in the middle changes nothing.
    let stream = from_registers(TRIANGLES, &[1; 3]);
    let (first, rest) = stream.split_at(stream.len() / 2);
    card.run(first, &mut board);
    let mut other = Card::default();
    transfer(&card, &mut other);
    let mut card = other;
    card.run(rest, &mut board);
    let draw = board.draw();
    assert_eq!((draw.topology, draw.vertex_count), (Topology::Triangles, 3));
    // The last vertex gives flat colors.
    assert_eq!(draw.indices, [2, 0, 1]);
    let values = |n: usize| &draw.inputs[n].values;
    assert_eq!(values(0)[2], [2.0, 2.0, 3.0, 4.0]);
    assert_eq!(values(1)[2], [2.0, 0.5, 0.25, 1.0]);

    // Two and three components, and a color in one word
    for (address, words) in [(r::VAP_VTX_ST_POS_0_X_2, 2), (r::VAP_VTX_ST_POS_0_X_3, 3)] {
        let position = floats([5.0, 6.0, 7.0]);
        let mut stream = [
            set(r::VAP_VF_CNTL, &[POINTS]),
            set(r::VAP_VTX_ST_CLR_0_PKD, &[0xff00_00ff]),
        ]
        .concat();
        stream.extend(set(address, &position[..words]));
        stream.extend(set(r::VAP_VTX_ST_END_OF_PKT, &[0]));
        card.run(&stream, &mut board);
        let draw = board.draw();
        let z = if words == 3 { 7.0 } else { 0.0 };
        assert_eq!(draw.inputs[0].values, [[5.0, 6.0, z, 1.0]]);
        assert_eq!(draw.inputs[1].values, [[1.0, 0.0, 0.0, 1.0]]);
    }
}

/// Only the edges of a face are lines, and not where it is divided.
#[test]
fn outlines_have_no_diagonals() {
    let lines = [
        set(r::GA_POLY_MODE, &[1 | 1 << 4 | 1 << 7]),
        set(r::GA_COLOR_CONTROL, &[0xaaaa]),
    ]
    .concat();
    let quad = from_registers(QUADS, &[1; 4]);
    let polygon = from_registers(POLYGON, &[1, 0, 1, 1, 0]);
    let triangle = from_registers(TRIANGLES, &[1, 1, 0]);
    let cases: [(Vec<u32>, &[u32]); 4] = [
        (quad, &[0, 1, 1, 2, 2, 3, 3, 0]),
        (embedded(QUADS, 4), &[0, 1, 1, 2, 2, 3, 3, 0]),
        (polygon, &[0, 1, 2, 3, 3, 4]),
        (triangle, &[0, 1, 1, 2]),
    ];
    for (primitive, expected) in cases {
        let draw = run(&[setup(), lines.clone(), primitive].concat()).draw();
        assert_eq!(draw.topology, Topology::Lines);
        assert_eq!(draw.indices, expected);
    }
}
