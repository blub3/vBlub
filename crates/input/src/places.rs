//! Makes movements of what the mouse tells Windows.
//!
//! An ordinary mouse tells how far it moved. Remote Desktop, virtual machines, touch
//! screens and tablets tell where the pointer is instead. winit 0.30 takes both for
//! movements, so each place would throw the guest's pointer to the lower right.
//!
//! Places end at the edge of the screen, but the guest's mouse must not. So the pointer
//! jumps back to the middle of the window before. A remote client moves its own pointer
//! there, too, sometimes late. Others ignore the jump, and nothing says which of both it
//! is. So after a jump, the mouse has two possible tracks, from its old place and from the
//! middle, and each place goes on with the one that is nearer.
//!
//! Where the jump is ignored, a mouse that rests at the edge pushes on in that direction.
//! Otherwise it could never tell more: its way would only shrink if a part of the screen
//! already pushed, and nobody could rest there.

use std::time::{Duration, Instant};

/// Places go from 0 to here, over the whole area.
const LAST_PLACE: f64 = 65535.0;
/// After this time, a mouse on its old track has ignored the jump. More than a slow
/// connection needs there and back
const PATIENCE: Duration = Duration::from_secs(1);
/// Between jumps if the last one was not followed. Whoever follows two at once, very late,
/// would seem to be thrown.
const TIME_PER_JUMP: Duration = Duration::from_secs(2);
/// So many places from the middle show that the jump was followed.
const PROOF: u32 = 3;
/// A jump needs so many pixels to every side to be of use.
const LEAST_REACH: f64 = 20.0;
/// At the edge are the last pixels, however they are rounded. A client can show the screen
/// smaller than it is, and then it skips some.
const EDGE: f64 = 4.0;
/// So long the mouse rests at the edge before it pushes. It may only pass by.
const REST: Duration = Duration::from_millis(150);
/// Pixels in a second
const PUSH: f64 = 500.0;
/// Enough for the largest screen of a guest. Then it ends, because a pen that was lifted
/// there rests forever.
const LONGEST_PUSH: Duration = Duration::from_secs(5);
/// Between two steps of a push
const TIME_PER_STEP: Duration = Duration::from_millis(10);
/// If the window was busy, one step is not longer than this.
const LONGEST_STEP: Duration = Duration::from_millis(50);

/// What the places are on, in pixels
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Screens {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

impl Screens {
    /// The first and the last of the lines or columns
    fn sides(&self) -> [[f64; 2]; 2] {
        [(self.left, self.width), (self.top, self.height)]
            .map(|(start, size)| [f64::from(start), f64::from(start) + f64::from(size) - 1.0])
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Told {
    Movement([i32; 2]),
    Place {
        /// Which mouse it is
        device: usize,
        place: [i32; 2],
        screens: Screens,
    },
}

/// Where the pointer can be while a window has it
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Room {
    /// The screen that shows the window
    screen: Screens,
    /// Where the pointer jumps to
    pub middle: [i32; 2],
    /// How far from there it may go before it jumps, if that is of use
    reach: Option<[f64; 2]>,
}

impl Room {
    /// For the inside of a window
    pub fn new(window: Screens, screen: Screens) -> Self {
        let middle = [
            window.left + window.width / 2,
            window.top + window.height / 2,
        ];
        let [x, y] = [0, 1].map(|axis| {
            let [first, last] = screen.sides()[axis];
            let middle = f64::from(middle[axis]);
            let until_edge = (middle - first).min(last - middle);
            // What is left is for the time until the jump arrives.
            let reach = (until_edge / 2.0).min((last - first) / 4.0);
            // Inside of where the pointer is held: the system must not move it by itself.
            reach.min(f64::from([window.width, window.height][axis]) * 3.0 / 8.0)
        });
        Self {
            screen,
            middle,
            reach: (x.min(y) >= LEAST_REACH).then_some([x, y]),
        }
    }
}

/// Whether the mouse goes on from where the pointer jumps to
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Follows {
    #[default]
    Unknown,
    Yes,
    No,
}

/// What is known about the mouse. It stays while no window has the mouse.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Kind {
    #[default]
    Unknown,
    Movements,
    Places(Follows),
}

#[derive(Debug)]
struct Jump {
    time: Instant,
    /// The end of the track on which the mouse is not
    other: [f64; 2],
    /// So near to the middle, both tracks are one.
    near: f64,
    is_followed: bool,
    /// How many places went on with the present track
    count: u32,
}

/// The mouse rests at an edge.
#[derive(Debug)]
struct Rest {
    /// To the outside, for example [1, 0] at the right
    direction: [f64; 2],
    since: Instant,
    /// Until when it pushed
    pushed: Option<Instant>,
}

#[derive(Debug)]
struct Last {
    device: usize,
    place: [f64; 2],
    screens: Screens,
    time: Instant,
    /// [`Places::go_on`] does not know it yet.
    is_new: bool,
    /// No other mouse has told a movement since.
    is_latest: bool,
}

/// What the mouse told since the window has it
#[derive(Debug, Default)]
pub struct Places {
    has_told: bool,
    kind: Kind,
    last: Option<Last>,
    jump: Option<Jump>,
    rest: Option<Rest>,
    /// How far it moved since somebody asked
    way: [f64; 2],
}

fn distance(from: [f64; 2], to: [f64; 2]) -> f64 {
    (from[0] - to[0]).hypot(from[1] - to[1])
}

impl Places {
    pub fn new(kind: Kind) -> Self {
        Self {
            kind,
            ..Self::default()
        }
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    /// The last place, unless an ordinary mouse moved since
    fn latest(&self) -> Option<&Last> {
        self.last.as_ref().filter(|last| last.is_latest)
    }

    /// Whether [`Self::go_on`] has something to do. Never for ordinary mice
    pub fn has_place(&self) -> bool {
        self.latest().is_some()
    }

    fn follows(&self) -> Follows {
        match self.kind {
            Kind::Places(follows) => follows,
            _ => Follows::Unknown,
        }
    }

    pub fn tell(&mut self, told: Told, now: Instant) {
        self.has_told = true;
        let way = match told {
            Told::Movement(way) => {
                if way != [0; 2] {
                    match &mut self.last {
                        Some(last) => last.is_latest = false,
                        None => self.kind = Kind::Movements,
                    }
                }
                way.map(f64::from)
            }
            Told::Place {
                device,
                place: [x, y],
                screens,
            } => {
                let pixel = |place: i32, start: i32, size: i32| {
                    f64::from(start) + f64::from(place) * f64::from(size) / LAST_PLACE
                };
                let place = [
                    pixel(x, screens.left, screens.width),
                    pixel(y, screens.top, screens.height),
                ];
                self.go_to(device, place, screens, now)
            }
        };
        self.way = [self.way[0] + way[0], self.way[1] + way[1]];
    }

    /// Returns how far that is on its track.
    fn go_to(
        &mut self,
        device: usize,
        place: [f64; 2],
        screens: Screens,
        now: Instant,
    ) -> [f64; 2] {
        let mut follows = self.follows();
        let last = self.last.replace(Last {
            device,
            place,
            screens,
            time: now,
            is_new: true,
            is_latest: true,
        });
        let mut before = match last {
            Some(last) if last.device == device => last.place,
            Some(last) => {
                let is_echo = |jump: &Jump| !jump.is_followed && distance(jump.other, place) < 2.0;
                if self.jump.as_ref().is_some_and(is_echo) {
                    // The system itself told of the jump, not the mouse.
                    self.last = Some(last);
                    return [0.0; 2];
                }
                self.jump = None;
                place
            }
            // The first place only tells where it starts.
            None => {
                self.jump = None;
                place
            }
        };
        if let Some(jump) = &mut self.jump {
            // Whoever ignored jumps before could just pass by the middle.
            let strictness = match follows {
                Follows::No if !jump.is_followed => 4.0,
                _ => 1.0,
            };
            if !jump.is_followed && distance(before, jump.other) < jump.near {
                // It went there step by step, so it had not jumped.
                follows = Follows::No;
            } else if distance(place, jump.other) * strictness < distance(place, before) {
                std::mem::swap(&mut before, &mut jump.other);
                jump.is_followed = !jump.is_followed;
                jump.count = 0;
            }
            jump.count += 1;
            if jump.is_followed && jump.count >= PROOF {
                follows = Follows::Yes;
                self.jump = None;
            } else if !jump.is_followed && now.duration_since(jump.time) >= PATIENCE {
                follows = Follows::No;
            }
        }
        self.kind = Kind::Places(follows);
        [place[0] - before[0], place[1] - before[1]]
    }

    /// To be called after the mouse told something, and at [`Self::next_time`]. Returns
    /// whether the pointer should jump to the middle now; then [`Self::jump`] follows.
    pub fn go_on(&mut self, room: &Room, now: Instant) -> bool {
        self.push(room, now);
        let last = self.last.as_mut();
        let is_new = last.is_some_and(|last| std::mem::take(&mut last.is_new));
        let (Some(last), Some(reach)) = (self.latest(), room.reach) else {
            return false;
        };
        let is_far = (0..2).any(|axis| {
            let way = last.place[axis] - f64::from(room.middle[axis]);
            way.abs() > reach[axis]
        });
        let is_waiting = |jump: &Jump| now.duration_since(jump.time) < TIME_PER_JUMP;
        // While the mouse rests, one jump is enough.
        is_new && is_far && !self.jump.as_ref().is_some_and(is_waiting)
    }

    pub fn jump(&mut self, to: [i32; 2], now: Instant) {
        let to = to.map(f64::from);
        let way = self
            .last
            .as_ref()
            .map_or(0.0, |last| distance(last.place, to));
        self.jump = Some(Jump {
            time: now,
            other: to,
            near: way / 4.0,
            is_followed: false,
            count: 0,
        });
    }

    /// Moves the guest's mouse on if this one rests at an edge.
    fn push(&mut self, room: &Room, now: Instant) {
        let Some(last) = self.latest() else {
            self.rest = None;
            return;
        };
        let direction = [0, 1].map(|axis| {
            let place = last.place[axis];
            let is_at = |side: f64| (place - side).abs() <= EDGE;
            // A tablet can be for one screen only.
            let sides = [last.screens.sides()[axis], room.screen.sides()[axis]];
            match () {
                () if sides.iter().any(|[first, _]| is_at(*first)) => -1.0,
                () if sides.iter().any(|[_, end]| is_at(*end)) => 1.0,
                () => 0.0,
            }
        });
        if direction == [0.0; 2] {
            self.rest = None;
            return;
        }
        if self
            .rest
            .as_ref()
            .is_none_or(|it| it.direction != direction)
        {
            self.rest = Some(Rest {
                direction,
                since: now,
                pushed: None,
            });
        }
        let times = self.push_times();
        if let (Some((start, end)), Some(rest)) = (times, &mut self.rest) {
            let from = rest.pushed.unwrap_or(start).max(start);
            let until = now.min(end);
            if until > from {
                let time = until.duration_since(from).min(LONGEST_STEP).as_secs_f64();
                rest.pushed = Some(until);
                let [x, y] = rest.direction.map(|direction| direction * PUSH * time);
                self.way = [self.way[0] + x, self.way[1] + y];
            }
        }
    }

    /// From when until when the mouse pushes, if it does
    fn push_times(&self) -> Option<(Instant, Instant)> {
        let (last, rest) = (self.last.as_ref()?, self.rest.as_ref()?);
        let wait = match self.follows() {
            Follows::Yes => return None,
            Follows::No => REST,
            // The jump came before the edge, but the answer can be late.
            Follows::Unknown => PATIENCE,
        };
        let start = rest.since + wait;
        // It can also move along the edge.
        Some((start, start.max(last.time) + LONGEST_PUSH))
    }

    /// When to call [`Self::go_on`] again if the mouse tells nothing before
    pub fn next_time(&self, now: Instant) -> Option<Instant> {
        let (start, end) = self.push_times()?;
        let pushed = self.rest.as_ref()?.pushed;
        pushed
            .is_none_or(|pushed| pushed < end)
            .then(|| start.max(now + TIME_PER_STEP))
    }

    /// Returns how far the mouse moved since the last call, if it did. While it has told
    /// nothing at all, the movement of winit counts.
    pub fn take(&mut self, of_winit: (f64, f64)) -> Option<(f64, f64)> {
        if !self.has_told {
            return Some(of_winit);
        }
        let [x, y] = std::mem::take(&mut self.way);
        ([x, y] != [0.0; 2]).then_some((x, y))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What winit makes of a place in the middle
    const JUMP: (f64, f64) = (32768.0, 32768.0);
    const ONE: Screens = Screens {
        left: 0,
        top: 0,
        width: 1920,
        height: 1080,
    };
    /// With another one at the left, which is higher
    const TWO: Screens = Screens {
        left: -2560,
        top: -360,
        width: 4480,
        height: 1440,
    };

    /// As Windows tells it
    fn place_on(screens: Screens, [x, y]: [i32; 2]) -> Told {
        let place = |pixel: i32, start: i32, size: i32| {
            (f64::from(pixel - start) * LAST_PLACE / f64::from(size)).round() as i32
        };
        Told::Place {
            device: 7,
            place: [
                place(x, screens.left, screens.width),
                place(y, screens.top, screens.height),
            ],
            screens,
        }
    }

    fn move_by(places: &mut Places, told: Told) -> Option<[i32; 2]> {
        places.tell(told, Instant::now());
        let way = places.take(JUMP);
        way.map(|(x, y)| {
            assert!((x - x.round()).abs() < 0.1 && (y - y.round()).abs() < 0.1);
            [x.round() as i32, y.round() as i32]
        })
    }

    #[test]
    fn movements_stay_as_they_are() {
        let mut places = Places::default();
        for way in [[1, 0], [1, 0], [-300, 7]] {
            assert_eq!(move_by(&mut places, Told::Movement(way)), Some(way));
        }
        // Only a button
        assert_eq!(move_by(&mut places, Told::Movement([0, 0])), None);
        // winit can pass on several at once, later.
        places.tell(Told::Movement([2, 3]), Instant::now());
        places.tell(Told::Movement([4, -5]), Instant::now());
        assert_eq!(places.take(JUMP), Some((6.0, -2.0)));
        assert_eq!(places.take(JUMP), None);
        // Nothing is done to its pointer, however far it goes.
        assert!(!places.has_place());
        assert!(!places.go_on(&room(ONE), Instant::now()));
        assert_eq!(places.next_time(Instant::now()), None);
        assert_eq!(places.kind(), Kind::Movements);
    }

    #[test]
    fn places_become_movements() {
        for screens in [ONE, TWO] {
            let mut places = Places::default();
            let mut go = |place| move_by(&mut places, place_on(screens, place));
            assert_eq!(go([1000, 500]), None, "the first one is no movement");
            assert_eq!(go([1001, 500]), Some([1, 0]));
            assert_eq!(go([1001, 500]), None);
            assert_eq!(go([900, 520]), Some([-101, 20]));
        }
        // From one screen to the other
        let mut places = Places::default();
        move_by(&mut places, place_on(TWO, [10, 0]));
        let way = move_by(&mut places, place_on(TWO, [-2000, -300]));
        assert_eq!(way, Some([-2010, -300]));
        // The same pixel, told in the other way
        assert_eq!(
            move_by(&mut places, place_on(TWO, [50, 60])),
            Some([2050, 360])
        );
        assert_eq!(move_by(&mut places, place_on(ONE, [51, 60])), Some([1, 0]));
    }

    #[test]
    fn small_ways_between_places_add_up() {
        let mut places = Places::default();
        let mut sum = 0.0;
        for x in 0..=6554 {
            let told = Told::Place {
                device: 7,
                place: [x, 0],
                screens: ONE,
            };
            places.tell(told, Instant::now());
            sum += places.take(JUMP).map_or(0.0, |(x, _)| x);
        }
        assert!((sum - 192.0).abs() < 0.1, "{sum}");
    }

    #[test]
    fn each_mouse_starts_where_it_is() {
        let mut places = Places::default();
        assert_eq!(move_by(&mut places, place_on(ONE, [100, 100])), None);
        let other = Told::Place {
            device: 8,
            place: [60000, 60000],
            screens: ONE,
        };
        assert_eq!(move_by(&mut places, other), None);
        // An ordinary mouse beside it changes nothing.
        assert_eq!(move_by(&mut places, Told::Movement([5, 5])), Some([5, 5]));
        assert_eq!(move_by(&mut places, other), None);
    }

    #[test]
    fn without_word_from_windows_the_movements_of_winit_count() {
        let mut places = Places::default();
        assert_eq!(
            [(); 2].map(|()| places.take((1.0, 0.0))),
            [Some((1.0, 0.0)); 2]
        );
    }

    /// The window fills the screen.
    fn room(screen: Screens) -> Room {
        Room::new(screen, screen)
    }

    /// A made-up mouse that tells places, with a window that has it. Each step is 10 ms.
    struct World {
        now: Instant,
        places: Places,
        room: Room,
        /// The area of the places, and where the pointer can really be
        screens: Screens,
        visible: Vec<Screens>,
        /// The size in which a client shows them. The pointer moves in pixels of that.
        shown: f64,
        pointer: [i32; 2],
        follows: bool,
        /// Steps until a place arrives, and until a jump does
        delay: usize,
        told: Vec<(usize, Told)>,
        jumps: Vec<(usize, [i32; 2])>,
        steps: usize,
        /// The way of the guest's mouse, and its largest step
        way: [f64; 2],
        largest: f64,
        count: usize,
    }

    impl World {
        fn new(follows: bool, delay: usize) -> Self {
            let mut world = Self {
                now: Instant::now(),
                places: Places::default(),
                room: room(ONE),
                screens: ONE,
                visible: vec![ONE],
                shown: 1.0,
                pointer: [960, 540],
                follows,
                delay,
                told: vec![],
                jumps: vec![],
                steps: 0,
                way: [0.0; 2],
                largest: 0.0,
                count: 0,
            };
            world.start([960, 540]);
            world
        }

        /// The window takes the mouse, which tells its first place.
        fn start(&mut self, pointer: [i32; 2]) {
            self.places = Places::new(self.places.kind());
            self.jumps.clear();
            self.told.clear();
            self.pointer = pointer;
            let real = pointer.map(|pixel| (f64::from(pixel) / self.shown) as i32);
            let told = place_on(self.screens, real);
            self.told.push((self.steps + self.delay, told));
            let before = self.way;
            self.go([0; 2], self.delay + 1);
            assert_eq!(self.way, before, "the first one is no movement");
            self.largest = 0.0;
        }

        /// The hand moves the mouse, which tells it only if its pointer moved.
        fn step(&mut self, hand: [i32; 2]) {
            self.steps += 1;
            self.now += Duration::from_millis(10);
            let steps = self.steps;
            let due = self.jumps.extract_if(.., |(time, _)| *time <= steps);
            if let Some((_, to)) = due.last()
                && self.follows
            {
                self.pointer = to.map(|pixel| (f64::from(pixel) * self.shown) as i32);
            }
            let before = self.pointer;
            for axis in 0..2 {
                let mut next = self.pointer;
                next[axis] += hand[axis];
                // The way ends at the sides of the screens.
                while !self.visible.iter().any(|screen| {
                    let [[left, right], [top, bottom]] = screen.sides();
                    let [x, y] = next.map(|pixel| f64::from(pixel) / self.shown);
                    (left..=right).contains(&x) && (top..=bottom).contains(&y)
                }) {
                    next[axis] -= hand[axis].signum();
                }
                self.pointer = next;
            }
            if self.pointer != before {
                let real = self
                    .pointer
                    .map(|pixel| (f64::from(pixel) / self.shown) as i32);
                let told = place_on(self.screens, real);
                self.told.push((steps + self.delay, told));
            }
            let due: Vec<_> = self
                .told
                .extract_if(.., |(time, _)| *time <= steps)
                .collect();
            for (_, told) in due {
                self.places.tell(told, self.now);
                self.look();
            }
            // The timer of the window
            self.look();
        }

        fn look(&mut self) {
            if self.places.go_on(&self.room, self.now) {
                let to = self.room.middle;
                self.places.jump(to, self.now);
                self.jumps.push((self.steps + self.delay, to));
                self.count += 1;
            }
            if self.places.has_place()
                && let Some((x, y)) = self.places.take(JUMP)
            {
                self.way = [self.way[0] + x, self.way[1] + y];
                self.largest = self.largest.max(x.hypot(y));
            }
        }

        fn go(&mut self, hand: [i32; 2], steps: usize) -> [f64; 2] {
            let before = self.way;
            for _ in 0..steps {
                self.step(hand);
            }
            // Until all has arrived
            for _ in 0..self.delay * 2 {
                self.step([0; 2]);
            }
            [self.way[0] - before[0], self.way[1] - before[1]]
        }
    }

    fn assert_near(way: [f64; 2], expected: [f64; 2], most: f64) {
        assert!(
            distance(way, expected) <= most,
            "{way:?} is not {expected:?}"
        );
    }

    /// Also if its answers are late, and places from before the jump still arrive.
    #[test]
    fn a_pointer_that_jumps_never_reaches_an_end() {
        for delay in [0, 1, 3, 10, 20] {
            let mut world = World::new(true, delay);
            // Slow enough that the way until the edge lasts longer than the delay
            for hand in [[8, 0], [-8, 0], [0, 6], [0, -6], [8, 5], [-7, -6]] {
                let way = world.go(hand, 1000);
                let expected = hand.map(|way| f64::from(way) * 1000.0);
                // A pixel for each jump, because places are rounded
                assert_near(way, expected, world.count as f64);
            }
            assert!(world.largest < 20.0, "{delay}: {}", world.largest);
            assert_eq!(world.places.kind(), Kind::Places(Follows::Yes), "{delay}");
        }
    }

    #[test]
    fn fast_movements_are_no_throws_after_a_jump() {
        for delay in [0, 1, 3] {
            let mut world = World::new(true, delay);
            for n in 0..200 {
                let hand = if n % 2 == 0 { [90, 0] } else { [-90, 50] };
                world.go(hand, 7);
            }
            assert!(world.largest < 200.0, "{delay}: {}", world.largest);
            assert!(world.way[1] > 0.9 * 100.0 * 7.0 * 50.0, "{:?}", world.way);
        }
    }

    /// A client shows the screen in another size. Its pointer has whole pixels there, so the
    /// way after a jump begins some pixels beside the middle.
    #[test]
    fn a_scaled_screen_costs_a_few_pixels_for_each_jump() {
        for (shown, delay) in [(0.4, 3), (0.73, 10), (1.5, 3)] {
            let mut world = World::new(true, delay);
            world.shown = shown;
            world.start([960, 540].map(|pixel| (f64::from(pixel) * shown) as i32));
            for hand in [[6, 0], [-6, 0], [0, 3], [-5, -3]] {
                let count = world.count;
                let way = world.go(hand, 1000);
                let expected = hand.map(|way| f64::from(way) * 1000.0 / shown);
                let most = 5.0 + 1.5 / shown * (world.count - count) as f64;
                assert_near(way, expected, most);
                assert!(most < expected[0].hypot(expected[1]) / 50.0, "{most}");
            }
            assert!(world.largest < 9.0 / shown, "{shown}: {}", world.largest);
            assert_eq!(world.places.kind(), Kind::Places(Follows::Yes), "{shown}");
        }
        // Ignoring them, it still finds the edge.
        for hand in [[6, 0], [-6, 0], [0, 6]] {
            let mut world = World::new(false, 1);
            world.shown = 0.4;
            world.start([384, 216]);
            world.go(hand, 200);
            assert!(world.places.next_time(world.now).is_some(), "{hand:?}");
        }
    }

    /// Then it stops at the edge, or pushes there, but nothing is thrown.
    #[test]
    fn a_jump_that_comes_much_too_late_is_no_throw() {
        for delay in [60, 80, 95] {
            let mut world = World::new(true, delay);
            for hand in [[8, 0], [-8, 0], [0, 6], [8, -5]] {
                world.go(hand, 1000);
            }
            assert!(world.largest < 40.0, "{delay}: {}", world.largest);
        }
    }

    #[test]
    fn whoever_ignores_jumps_keeps_its_places() {
        for delay in [0, 3, 20] {
            let mut world = World::new(false, delay);
            // All over the screen, also through the middle, but never at the edge
            let square = [[8, 0], [0, 4], [-16, 0], [0, -8], [16, 0], [0, 8], [-8, -4]];
            for _ in 0..20 {
                for hand in square {
                    let way = world.go(hand, 100);
                    let expected = hand.map(|way| f64::from(way) * 100.0);
                    assert_near(way, expected, 0.2);
                }
            }
            assert!(world.largest < 18.0, "{delay}: {}", world.largest);
            assert_eq!(world.places.kind(), Kind::Places(Follows::No), "{delay}");
            assert!(world.count > 2, "it is tried again");
        }
    }

    #[test]
    fn at_the_edge_whoever_ignores_jumps_pushes_on() {
        for (hand, side) in [
            ([10, 0], [1.0, 0.0]),
            ([-10, 0], [-1.0, 0.0]),
            ([0, 10], [0.0, 1.0]),
            ([10, -10], [1.0, -1.0]),
        ] {
            let mut world = World::new(false, 2);
            world.go(hand, 100);
            // Enough for any screen of a guest, although the mouse tells nothing
            let way = world.go([0; 2], 1000);
            let most = PUSH * LONGEST_PUSH.as_secs_f64();
            assert_near(way, side.map(|side| side * most), 100.0);
            assert_eq!(world.places.next_time(world.now), None, "it rests now");
            assert_near(world.go(hand, 100), [0.0; 2], 0.1);

            // Back is no throw, and the next time it pushes sooner.
            let back = hand.map(|way| -way);
            let expected = back.map(|way| f64::from(way) * 20.0);
            world.largest = 0.0;
            assert_near(world.go(back, 20), expected, 0.2);
            assert!(world.largest < 15.0, "{}", world.largest);
            assert_eq!(world.places.kind(), Kind::Places(Follows::No));
            let way = world.go(hand, 20 + 15 + 50);
            let expected = [0, 1].map(|axis| -expected[axis] + side[axis] * 250.0);
            assert_near(way, expected, 60.0);
        }
    }

    #[test]
    fn passing_the_edge_pushes_nothing() {
        let mut world = World::new(false, 0);
        world.go([10, 0], 20);
        // Until it is known that it ignores jumps
        for _ in 0..3 {
            world.go([10, 0], 60);
            world.go([-10, 0], 60);
        }
        world.go([10, 0], 60);
        let before = world.way;
        world.go([10, 0], 25);
        world.go([-10, 0], 10);
        let [x, _] = world.way;
        assert!((x - before[0]).abs() < 260.0, "{x} {before:?}");
    }

    /// The second screen is higher, so the pointer also stops where no edge is.
    #[test]
    fn two_screens_have_no_end_either() {
        let left = Screens {
            left: -2560,
            top: -360,
            width: 2560,
            height: 1440,
        };
        for screen in [ONE, left] {
            let mut world = World::new(true, 3);
            world.screens = TWO;
            world.visible = vec![ONE, left];
            world.room = room(screen);
            world.start(world.room.middle);
            for hand in [[0, -8], [8, 0], [0, 8], [-8, 0]] {
                let way = world.go(hand, 1000);
                let expected = hand.map(|way| f64::from(way) * 1000.0);
                assert_near(way, expected, world.count as f64);
            }
        }
    }

    #[test]
    fn a_window_near_a_corner_has_room() {
        let window = Screens {
            left: 20,
            top: 60,
            width: 640,
            height: 480,
        };
        let mut world = World::new(true, 2);
        world.room = Room::new(window, ONE);
        world.start([600, 100]);
        for hand in [[-5, 0], [0, -5], [5, 5]] {
            let way = world.go(hand, 1000);
            let expected = hand.map(|way| f64::from(way) * 1000.0);
            assert_near(way, expected, world.count as f64);
        }
        // Nearly outside, the middle would be no better than the edge.
        let window = Screens {
            left: -630,
            ..window
        };
        assert_eq!(Room::new(window, ONE).reach, None);
    }

    /// The window begins with new places each time, but knows the kind of the mouse.
    #[test]
    fn taken_again_the_first_place_is_no_movement() {
        for follows in [true, false] {
            let mut world = World::new(follows, 1);
            world.go([10, 0], 400);
            let kind = world.places.kind();
            assert_eq!(kind == Kind::Places(Follows::Yes), follows, "{kind:?}");
            for start in [[100, 100], [1800, 900], [960, 540]] {
                world.start(start);
                assert_near(world.go([-1, 1], 50), [-50.0, 50.0], 2.5);
                assert!(world.largest < 5.0, "{}", world.largest);
            }
            assert_eq!(world.places.kind(), kind);
        }
    }

    /// For example another client, or the setting of the same one
    #[test]
    fn a_mouse_can_change_its_mind() {
        let mut world = World::new(false, 2);
        world.go([8, 0], 300);
        world.go([-8, 3], 50);
        assert_eq!(world.places.kind(), Kind::Places(Follows::No));
        for follows in [true, false, true] {
            world.follows = follows;
            world.largest = 0.0;
            // Long enough to leave the part without jumps
            for _ in 0..5 {
                world.go([10, 3], 100);
                world.go([-10, -3], 100);
            }
            assert_eq!(world.places.kind() == Kind::Places(Follows::Yes), follows);
            assert!(world.largest < 20.0, "{}", world.largest);
        }
    }

    /// If the system tells of the jump itself, that is no word of the mouse.
    #[test]
    fn an_echo_of_the_jump_is_ignored() {
        let mut places = Places::default();
        let mut now = Instant::now();
        let mut go = |told, now| {
            places.tell(told, now);
            let jumps = places.go_on(&room(ONE), now);
            if jumps {
                places.jump([960, 540], now);
            }
            (places.take(JUMP).map(|(x, _)| x.round()), jumps)
        };
        assert_eq!(go(place_on(ONE, [1500, 540]), now), (None, true));
        let echo = Told::Place {
            device: 0,
            place: [32768, 32768],
            screens: ONE,
        };
        now += Duration::from_millis(10);
        assert_eq!(go(echo, now), (None, false));
        assert_eq!(go(place_on(ONE, [1510, 540]), now), (Some(10.0), false));
        assert_eq!(go(place_on(ONE, [963, 540]), now), (Some(3.0), false));
    }

    #[test]
    fn an_ordinary_mouse_stops_the_push_of_another() {
        let mut world = World::new(false, 0);
        world.go([10, 0], 300);
        assert!(world.places.next_time(world.now).is_some());
        world.places.tell(Told::Movement([1, 0]), world.now);
        world.look();
        assert_eq!(world.places.next_time(world.now), None);
        assert_near(world.go([0; 2], 100), [0.0; 2], 0.0);
    }
}
