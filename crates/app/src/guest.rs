//! Decides which machine gets the keyboard, the mouse and the controller, and
//! when.
//!
//! A click on the screen gives it the keyboard, until somebody clicks elsewhere
//! or presses the keys for that. The mouse only needs to be over the screen, but
//! a guest that does not understand places gets all of it until then. A game
//! controller belongs to the machine with the keyboard.

use crate::{
    controller,
    model::{Model, Page},
    shortcut::{Key, Keys, Outcome, Purpose, Shortcuts, is_modifier},
};
use std::time::{Duration, Instant};
use vblub_control::Pad;
use vblub_input::Movements;
use vblub_manager::{Controller, Input};
use winit::{
    event::MouseScrollDelta,
    keyboard::{KeyCode, ModifiersState},
};

/// How long nobody has to do anything until the desktop gets the whole keyboard back. No
/// program can lock the screen while another one has it.
const REST: Duration = Duration::from_secs(60);

#[derive(Default)]
pub struct GuestInput {
    movements: Movements,
    /// Where the host's mouse is, in pixels of the window
    mouse: [f64; 2],
    /// What the guest knows about it
    sent: Option<(String, [u16; 2])>,
    /// The machine that had the keyboard at the last look
    user: Option<String>,
    /// The buttons that the guest holds
    held: [bool; 3],
    /// What a person does with the controller
    pad: Pad,
    /// The machine that knows about it, how, and what it knows
    played: Option<(String, Controller, Pad)>,
    /// Another window is in front. The controller still tells what happens.
    is_away: bool,
    /// The keyboard came back from another window by itself, or vBlub could not have all
    /// of it. Until somebody clicks into a screen, the desktop keeps its own keys.
    needs_click: bool,
    /// When somebody used a machine last. None if nobody did yet
    used: Option<Instant>,
    keys: Keys,
    /// Shortcuts that somebody has chosen and nobody has saved
    pub chosen: Option<Shortcuts>,
    /// What to send to which machine
    pub waiting: Vec<(String, Input)>,
}

impl GuestInput {
    fn send(&mut self, id: &str, input: Input) {
        self.waiting.push((id.into(), input));
    }

    /// The machine that gets what the mouse does now
    fn target(&self, model: &Model) -> Option<String> {
        // A drag goes on outside of the screen.
        let id = if model.has_mouse || self.held.contains(&true) {
            model.keyboard.as_ref()?
        } else {
            &model.shown.iter().find(|shown| shown.is_hovered)?.id
        };
        model.is_running(id).then(|| id.clone())
    }

    /// Whether a machine should also get the keys that the desktop keeps otherwise
    pub fn wants_whole_keyboard(&self, model: &Model) -> bool {
        let is_used = || self.used.is_some_and(|time| time.elapsed() < REST);
        model.takes_whole_keyboard()
            && model.keyboard.is_some()
            && !self.is_away
            && !self.needs_click
            && is_used()
    }

    /// Another program has it. The next click tries it again.
    pub fn wait_for_click(&mut self) {
        self.needs_click = true;
    }

    /// These three return whether nobody else should get the event.
    pub fn key(&mut self, model: &Model, key: KeyCode, pressed: bool, is_repeat: bool) -> bool {
        let Some(id) = &model.keyboard else {
            return false;
        };
        self.used = Some(Instant::now());
        if let Some(usage) = vblub_input::usage(key, model.command_key())
            && !is_repeat
        {
            self.send(&id.clone(), Input::Key { usage, pressed });
        }
        true
    }

    pub fn button(&mut self, model: &mut Model, button: u8, pressed: bool) -> bool {
        let held = usize::from(button);
        let Some(id) = self.target(model) else {
            if pressed {
                self.release(model);
            }
            return false;
        };
        self.used = Some(Instant::now());
        self.needs_click = false;
        if pressed && model.keyboard.as_ref() != Some(&id) {
            // From another machine
            self.release(model);
            model.use_screen(&id);
            self.user = model.keyboard.clone();
        }
        if pressed && model.is_relative(&id) && !model.has_mouse {
            // This click is not for the guest.
            model.has_mouse = true;
        } else if self.held[held] != pressed {
            // The place first: the window may just have come to the front. At the
            // end of a drag, it still belongs to this machine.
            self.point(model);
            self.held[held] = pressed;
            self.send(&id, Input::PointerButton { button, pressed });
        }
        // With places, the interface has to notice clicks, too.
        model.has_mouse
    }

    pub fn turn_wheel(&mut self, model: &Model, delta: MouseScrollDelta) -> bool {
        let Some(id) = self.target(model) else {
            return false;
        };
        // Otherwise it moves the page.
        let is_page = model.page == Page::Running && model.full_screen.is_none();
        if is_page && model.keyboard.as_ref() != Some(&id) {
            return false;
        }
        let steps = self.movements.turn_wheel(delta);
        if steps != 0 {
            self.send(&id, Input::Scroll { steps });
        }
        true
    }

    /// The mouse is somewhere else in the window.
    pub fn move_to(&mut self, model: &Model, x: f64, y: f64) {
        self.mouse = [x, y];
        self.used = Some(Instant::now());
        self.point(model);
    }

    /// Tells the guest where the mouse is, if it does not know. Also to be
    /// called after drawing, because the screen can come to the mouse.
    pub fn point(&mut self, model: &Model) {
        let Some(id) = self.target(model) else {
            self.sent = None;
            return;
        };
        let Some(shown) = model.shown.iter().find(|shown| shown.id == id) else {
            return;
        };
        if model.is_relative(&id) {
            return;
        }
        let [x, y] = self.mouse;
        let [left, top] = shown.origin;
        let place = shown.area.position(x - left, y - top);
        let sent = Some((id.clone(), place));
        if self.sent != sent {
            self.sent = sent;
            let [x, y] = place;
            self.send(&id, Input::MovePointer { x, y });
        }
    }

    /// The host's mouse moved while the guest has it.
    pub fn move_by(&mut self, model: &Model, way: (f64, f64)) {
        if !model.has_mouse {
            return;
        }
        self.used = Some(Instant::now());
        let Some(id) = self.target(model) else {
            return;
        };
        let [x, y] = self.movements.move_by(way);
        if [x, y] != [0; 2] {
            self.send(&id, Input::MovePointerBy { x, y });
        }
    }

    pub fn change_modifiers(&mut self, model: &mut Model, modifiers: ModifiersState) {
        let outcome = self.keys.change_modifiers(model, modifiers);
        self.follow(model, outcome);
    }

    /// To be called before [`Self::key`]. Returns whether the key is for vBlub
    /// itself.
    pub fn find_shortcut(
        &mut self,
        model: &mut Model,
        place: KeyCode,
        key: Option<Key>,
        pressed: bool,
        is_repeat: bool,
    ) -> bool {
        if is_repeat || is_modifier(place) {
            return model.listening.is_some();
        }
        let outcome = self.keys.change(model, place, key, pressed);
        self.follow(model, outcome)
    }

    fn follow(&mut self, model: &mut Model, outcome: Outcome) -> bool {
        match outcome {
            Outcome::Nothing => return false,
            Outcome::Heard => {}
            Outcome::Chosen(shortcuts) => self.chosen = Some(shortcuts),
            Outcome::Pressed(Purpose::Release) if model.keyboard.is_some() => self.release(model),
            Outcome::Pressed(Purpose::Release) => {
                if model.full_screen.is_none() {
                    return false;
                }
                model.use_full_screen();
            }
            Outcome::Pressed(Purpose::FullScreen) => {
                if model.full_screen.is_none() && model.can_fill().is_none() {
                    return false;
                }
                self.release(model);
                self.keys.forget_others();
                model.turn_full_screen();
            }
            Outcome::Pressed(Purpose::NextMachine) => {
                let had_keyboard = model.keyboard.is_some();
                if !model.can_go_to_next() {
                    return false;
                }
                self.release(model);
                model.go_to_next(had_keyboard);
            }
        }
        true
    }

    /// Gives keyboard and mouse back. No key or button may stay down in the
    /// guest, which does not learn about them any more.
    pub fn release(&mut self, model: &mut Model) {
        if let Some(id) = model.keyboard.take() {
            self.let_go(&id);
        }
        model.has_mouse = false;
        self.movements.stop();
    }

    /// Another window is in front. The guest gets the keyboard again when this
    /// one comes back, but not the mouse.
    pub fn leave(&mut self, model: &mut Model) {
        self.keys.forget(model);
        let keyboard = model.keyboard.clone();
        self.release(model);
        self.needs_click = keyboard.is_some();
        model.keyboard = keyboard;
        self.is_away = true;
        self.play(model);
    }

    pub fn come_back(&mut self) {
        self.is_away = false;
    }

    pub fn use_controller(&mut self, pad: Pad) {
        self.pad = pad;
    }

    /// The machine that has the keyboard, if it also takes a controller
    fn player(&self, model: &Model) -> Option<(String, Controller)> {
        let id = model.keyboard.as_ref().filter(|id| model.is_running(id))?;
        let kind = model.machine(id)?.settings.as_ref().ok()?.controller;
        (kind != Controller::None && !self.is_away).then(|| (id.clone(), kind))
    }

    pub fn wants_controller(&self, model: &Model) -> bool {
        self.player(model).is_some()
    }

    /// Tells the right machine what the controller does. One that does not get
    /// it any more sees that everything is let go.
    fn play(&mut self, model: &Model) {
        let new = self.player(model);
        let old = self.played.take();
        let same = |(id, kind, _): &(String, Controller, Pad)| new == Some((id.clone(), *kind));
        let old = match old {
            Some(old) if !same(&old) => {
                self.change_pad(&old.0, old.1, old.2, Pad::default());
                None
            }
            old => old,
        };
        if let Some((id, kind)) = new {
            let known = old.map_or(Pad::default(), |(_, _, pad)| pad);
            self.change_pad(&id, kind, known, self.pad);
            self.played = Some((id, kind, self.pad));
        }
    }

    fn change_pad(&mut self, id: &str, kind: Controller, old: Pad, new: Pad) {
        match kind {
            Controller::Gamepad if old != new => self.send(id, Input::Gamepad(new)),
            Controller::Keys => {
                let [old, new] = [old, new].map(controller::keys);
                for (keys, others, pressed) in [(&old, &new, false), (&new, &old, true)] {
                    for &usage in keys.iter().filter(|key| !others.contains(key)) {
                        self.send(id, Input::Key { usage, pressed });
                    }
                }
            }
            Controller::None | Controller::Gamepad => {}
        }
    }

    fn let_go(&mut self, id: &str) {
        self.user = None;
        self.send(id, Input::ReleaseKeys);
        for button in 0..3 {
            if std::mem::take(&mut self.held[usize::from(button)]) {
                let pressed = false;
                self.send(id, Input::PointerButton { button, pressed });
            }
        }
    }

    /// Notices that a screen is gone, or that another system started. To be
    /// called after everything that can change the model.
    pub fn check(&mut self, model: &mut Model) {
        model.check_full_screen();
        if self.user != model.keyboard {
            // Also with a screen reader, or by full screen
            self.used = Some(Instant::now());
        }
        if model.keyboard.is_none() {
            self.needs_click = false;
        }
        if self.user != model.keyboard
            && let Some(id) = self.user.take()
        {
            // Somebody chose another machine without the mouse.
            self.let_go(&id);
            // In full screen, the other one has it at once if it needs it.
            let is_full = model.full_screen.is_some();
            let keyboard = model.keyboard.as_ref();
            model.has_mouse = is_full && keyboard.is_some_and(|id| model.is_relative(id));
        }
        let usable = model.usable_screens();
        let can_use = |id: &String| usable.contains(id) && model.is_running(id);
        if model.keyboard.as_ref().is_some_and(|id| !can_use(id)) {
            self.release(model);
        }
        self.user = model.keyboard.clone();
        let keyboard = model.keyboard.as_ref();
        let is_relative = keyboard.is_some_and(|id| model.is_relative(id));
        if model.has_mouse && !is_relative {
            model.has_mouse = false;
            self.movements.stop();
        }
        self.play(model);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Screen, Shown, Status, Tab, tests::machine};
    use vblub_control::CommandKey;
    use vblub_input::{Area, MAX_POSITION};

    const LEFT: u8 = 0;

    fn shown(id: &str, left: f64) -> Shown {
        Shown {
            id: id.into(),
            origin: [left, 50.0],
            area: Area::new([640, 480], [640, 480]).unwrap(),
            is_hovered: false,
        }
    }

    /// The screen of a machine that runs is shown at 100, 50 in its own size.
    fn model(is_relative: bool) -> Model {
        let mut model = Model::default();
        model.set_machines(vec![machine("One", Status::Running)]);
        model.open(Page::Machine("one".into()));
        let screen = Screen {
            is_relative,
            picture: None,
        };
        model.screens.insert("one".into(), screen);
        model.shown = vec![shown("one", 100.0)];
        model
    }

    fn hover(model: &mut Model, is_hovered: bool) {
        model.shown[0].is_hovered = is_hovered;
    }

    fn take(input: &mut GuestInput) -> Vec<Input> {
        let waiting = std::mem::take(&mut input.waiting);
        assert!(waiting.iter().all(|(id, _)| id == "one"));
        waiting.into_iter().map(|(_, input)| input).collect()
    }

    #[test]
    fn click_gives_the_keyboard_and_another_takes_it_back() {
        let (mut model, mut input) = (model(false), GuestInput::default());
        assert!(!input.key(&model, KeyCode::KeyA, true, false));
        input.move_to(&model, 100.0, 50.0);
        assert!(!input.button(&mut model, LEFT, true));
        assert_eq!(take(&mut input), []);
        assert_eq!(model.keyboard, None);

        hover(&mut model, true);
        // The screen came to the mouse.
        input.point(&model);
        input.point(&model);
        assert_eq!(take(&mut input), [Input::MovePointer { x: 0, y: 0 }]);
        input.button(&mut model, LEFT, true);
        let button = |pressed| Input::PointerButton { button: 0, pressed };
        assert_eq!(take(&mut input), [button(true)]);
        assert_eq!(model.keyboard.as_deref(), Some("one"));
        assert!(!model.has_mouse);

        // A drag goes on outside of the screen.
        hover(&mut model, false);
        input.move_to(&model, 9000.0, 9000.0);
        input.button(&mut model, LEFT, false);
        let [x, y] = [MAX_POSITION; 2];
        assert_eq!(
            take(&mut input),
            [Input::MovePointer { x, y }, button(false)]
        );

        let key = |pressed| Input::Key { usage: 4, pressed };
        for (pressed, is_repeat) in [(true, false), (true, true), (false, false)] {
            assert!(input.key(&model, KeyCode::KeyA, pressed, is_repeat));
        }
        // Not for the guest, but for nobody else either
        assert!(input.key(&model, KeyCode::Convert, true, false));
        assert_eq!(take(&mut input), [key(true), key(false)]);

        input.button(&mut model, LEFT, true);
        assert_eq!(model.keyboard, None);
        assert_eq!(take(&mut input), [Input::ReleaseKeys]);
    }

    #[test]
    fn guest_without_places_gets_the_whole_mouse() {
        let (mut model, mut input) = (model(true), GuestInput::default());
        hover(&mut model, true);
        input.move_to(&model, 300.0, 300.0);
        input.move_by(&model, (5.0, 5.0));
        assert_eq!(take(&mut input), []);
        // The first click only takes the mouse.
        assert!(input.button(&mut model, LEFT, true));
        assert!(input.button(&mut model, LEFT, false));
        assert_eq!(take(&mut input), []);
        assert!(model.has_mouse && model.keyboard.is_some());
        hover(&mut model, false);
        input.move_by(&model, (5.4, -5.0));
        input.move_by(&model, (0.4, 0.0));
        input.button(&mut model, LEFT, true);
        let expected = [
            Input::MovePointerBy { x: 5, y: -5 },
            Input::PointerButton {
                button: 0,
                pressed: true,
            },
        ];
        assert_eq!(take(&mut input), expected);

        input.change_modifiers(&mut model, ModifiersState::CONTROL);
        assert!(model.has_mouse);
        let both = ModifiersState::CONTROL | ModifiersState::ALT;
        input.change_modifiers(&mut model, both);
        // A longer shortcut can follow.
        assert!(model.has_mouse);
        input.change_modifiers(&mut model, ModifiersState::ALT);
        assert!(!model.has_mouse && model.keyboard.is_none());
        let expected = [
            Input::ReleaseKeys,
            Input::PointerButton {
                button: 0,
                pressed: false,
            },
        ];
        assert_eq!(take(&mut input), expected);

        // Another system that understands places
        hover(&mut model, true);
        input.button(&mut model, LEFT, true);
        model.screens.get_mut("one").unwrap().is_relative = false;
        input.check(&mut model);
        assert!(!model.has_mouse && model.keyboard.is_some());
    }

    #[test]
    fn nothing_keeps_the_keyboard_without_its_screen() {
        let changes: [fn(&mut Model); 4] = [
            |model| model.open(Page::All),
            |model| model.tab = Tab::Settings,
            |model| model.set_status("one", Status::Paused),
            |model| model.set_machines(vec![]),
        ];
        for change in changes {
            let (mut model, mut input) = (model(true), GuestInput::default());
            hover(&mut model, true);
            input.button(&mut model, LEFT, true);
            input.check(&mut model);
            assert!(model.keyboard.is_some() && model.has_mouse);
            change(&mut model);
            input.check(&mut model);
            assert!(model.keyboard.is_none() && !model.has_mouse);
            assert_eq!(take(&mut input), [Input::ReleaseKeys]);
        }

        // Another window only gets the mouse.
        let (mut model, mut input) = (model(true), GuestInput::default());
        hover(&mut model, true);
        input.button(&mut model, LEFT, true);
        input.leave(&mut model);
        assert!(model.keyboard.is_some() && !model.has_mouse);
        assert_eq!(take(&mut input), [Input::ReleaseKeys]);
    }

    #[test]
    fn keyboard_goes_from_one_machine_to_another() {
        let (mut model, mut input) = (model(false), GuestInput::default());
        model.set_machines(vec![
            machine("One", Status::Running),
            machine("Two", Status::Running),
        ]);
        model.open(Page::Running);
        model.shown.push(shown("two", 800.0));
        let to = |id: &str, input| (id.to_string(), input);
        let button = |pressed| Input::PointerButton { button: 0, pressed };
        let start = Input::MovePointer { x: 0, y: 0 };
        let take = |input: &mut GuestInput| std::mem::take(&mut input.waiting);

        hover(&mut model, true);
        input.move_to(&model, 100.0, 50.0);
        // The wheel moves the page until somebody uses the machine.
        let delta = MouseScrollDelta::LineDelta(0.0, 1.0);
        assert!(!input.turn_wheel(&model, delta));
        input.button(&mut model, LEFT, true);
        input.check(&mut model);
        assert!(input.turn_wheel(&model, delta));
        assert_eq!(take(&mut input).len(), 3);
        // The button is still held, so the other machine gets nothing.
        hover(&mut model, false);
        model.shown[1].is_hovered = true;
        input.move_to(&model, 800.0, 50.0);
        input.button(&mut model, LEFT, false);
        let sent = take(&mut input);
        assert!(sent.iter().all(|(id, _)| id == "one"));

        input.point(&model);
        input.button(&mut model, LEFT, true);
        input.check(&mut model);
        assert_eq!(model.keyboard.as_deref(), Some("two"));
        assert_eq!(model.chosen.as_deref(), Some("two"));
        let expected = [
            to("two", start),
            to("one", Input::ReleaseKeys),
            to("two", button(true)),
        ];
        assert_eq!(take(&mut input), expected);

        // With a screen reader
        model.use_screen("one");
        input.check(&mut model);
        let expected = [to("two", Input::ReleaseKeys), to("two", button(false))];
        assert_eq!(take(&mut input), expected);
        assert_eq!(model.keyboard.as_deref(), Some("one"));
        input.check(&mut model);
        assert_eq!(take(&mut input), []);
    }

    #[test]
    fn controller_belongs_to_the_machine_with_the_keyboard() {
        let mut model = model(false);
        let mut input = GuestInput::default();
        let held = Pad {
            buttons: 1,
            ..Pad::default()
        };
        let choose = |model: &mut Model, input: &mut GuestInput, kind| {
            let machine = machine("One", Status::Running);
            let mut settings = machine.settings.clone().unwrap();
            settings.controller = kind;
            model.set_machines(vec![crate::model::Machine {
                settings: Ok(settings),
                ..machine
            }]);
            input.check(model);
        };
        choose(&mut model, &mut input, Controller::Gamepad);
        input.use_controller(held);
        input.check(&mut model);
        // Nobody uses the machine.
        assert!(!input.wants_controller(&model));
        assert_eq!(take(&mut input), []);

        model.use_screen("one");
        input.check(&mut model);
        assert!(input.wants_controller(&model));
        assert_eq!(take(&mut input), [Input::Gamepad(held)]);
        input.check(&mut model);
        assert_eq!(take(&mut input), []);

        // Another window: what happens there is not for the guest.
        input.leave(&mut model);
        input.check(&mut model);
        let sent = take(&mut input);
        assert_eq!(sent, [Input::ReleaseKeys, Input::Gamepad(Pad::default())]);
        input.use_controller(Pad::default());
        input.use_controller(held);
        input.check(&mut model);
        assert_eq!(take(&mut input), []);
        input.come_back();
        input.check(&mut model);
        assert_eq!(take(&mut input), [Input::Gamepad(held)]);

        let space = |pressed| Input::Key {
            usage: 0x2c,
            pressed,
        };
        choose(&mut model, &mut input, Controller::Keys);
        let sent = take(&mut input);
        assert_eq!(sent, [Input::Gamepad(Pad::default()), space(true)]);
        input.use_controller(Pad::default());
        input.check(&mut model);
        assert_eq!(take(&mut input), [space(false)]);
        choose(&mut model, &mut input, Controller::None);
        input.use_controller(held);
        input.check(&mut model);
        assert_eq!(take(&mut input), []);
    }

    const BOTH: ModifiersState = ModifiersState::CONTROL.union(ModifiersState::ALT);

    /// Presses the modifiers and maybe a key, then lets go of all. Gives the
    /// events to the guest as the window does.
    fn press(input: &mut GuestInput, model: &mut Model, last: Option<KeyCode>) {
        press_all(
            input,
            model,
            last.map(|place| (place, Key::new(place, None))),
        );
    }

    fn press_key(input: &mut GuestInput, model: &mut Model, place: KeyCode, key: Option<Key>) {
        press_all(input, model, Some((place, key)));
    }

    fn press_all(input: &mut GuestInput, model: &mut Model, last: Option<(KeyCode, Option<Key>)>) {
        let had_keyboard = model.keyboard.is_some();
        let has_bar = model.has_full_screen_bar();
        let both = [KeyCode::ControlLeft, KeyCode::AltLeft];
        for (place, modifiers) in both.into_iter().zip([ModifiersState::CONTROL, BOTH]) {
            input.change_modifiers(model, modifiers);
            input.check(model);
            input.key(model, place, true, false);
        }
        // Nothing happens before the last key can follow.
        assert_eq!(model.keyboard.is_some(), had_keyboard);
        assert_eq!(model.has_full_screen_bar(), has_bar);
        for pressed in [true, false] {
            if let Some((place, key)) = last
                && !input.find_shortcut(model, place, key, pressed, false)
            {
                input.key(model, place, pressed, false);
            }
            input.check(model);
        }
        for (place, modifiers) in both
            .into_iter()
            .zip([ModifiersState::ALT, ModifiersState::empty()])
        {
            input.change_modifiers(model, modifiers);
            input.check(model);
            input.key(model, place, false, false);
        }
    }

    /// The keys that a guest believes to be down
    fn down(inputs: Vec<Input>) -> Vec<u8> {
        let mut down = vec![];
        for input in inputs {
            match input {
                Input::Key { usage, pressed } => {
                    down.retain(|own| *own != usage);
                    if pressed {
                        down.push(usage);
                    }
                }
                Input::ReleaseKeys => down.clear(),
                _ => {}
            }
        }
        down
    }

    #[test]
    fn full_screen_begins_and_ends_with_a_shortcut() {
        for is_relative in [false, true] {
            let (mut model, mut input) = (model(is_relative), GuestInput::default());
            model.use_screen("one");
            input.check(&mut model);
            for fills in [true, false] {
                press(&mut input, &mut model, Some(KeyCode::Enter));
                assert_eq!(model.full_screen.is_some(), fills);
                assert!(!model.has_full_screen_bar());
                assert_eq!(model.has_mouse, fills && is_relative);
                let keyboard = fills.then_some("one");
                assert_eq!(model.keyboard.as_deref(), keyboard);
                let sent = take(&mut input);
                let enter = Input::Key {
                    usage: 0x28,
                    pressed: true,
                };
                assert!(!sent.contains(&enter), "Return is not for the guest");
                assert!(down(sent).is_empty());
            }
        }
    }

    #[test]
    fn return_that_never_goes_up_does_no_harm() {
        let (mut model, mut input) = (model(false), GuestInput::default());
        let both = ModifiersState::CONTROL | ModifiersState::ALT;
        input.change_modifiers(&mut model, both);
        let enter = Key::new(KeyCode::Enter, None);
        assert!(input.find_shortcut(&mut model, KeyCode::Enter, enter, true, false));
        input.change_modifiers(&mut model, ModifiersState::empty());
        assert!(model.full_screen.is_some() && !model.has_full_screen_bar());
        // This shows the bar, as if Return were up.
        press(&mut input, &mut model, None);
        assert!(model.full_screen.is_some() && model.has_full_screen_bar());
    }

    #[test]
    fn control_and_alt_show_and_hide_the_bar() {
        for is_relative in [false, true] {
            let (mut model, mut input) = (model(is_relative), GuestInput::default());
            model.turn_full_screen();
            input.check(&mut model);
            for _ in 0..2 {
                assert_eq!(model.keyboard.as_deref(), Some("one"));
                assert_eq!(model.has_mouse, is_relative);
                assert!(!model.has_full_screen_bar());
                press(&mut input, &mut model, None);
                assert!(model.has_full_screen_bar());
                assert!(!model.has_mouse);
                press(&mut input, &mut model, None);
                assert!(down(take(&mut input)).is_empty());
            }
            // A click on the screen does the same as the second time.
            press(&mut input, &mut model, None);
            hover(&mut model, true);
            input.button(&mut model, LEFT, true);
            input.check(&mut model);
            assert!(!model.has_full_screen_bar());
            assert_eq!(model.has_mouse, is_relative);
            // The shortcut also leaves while the bar is there.
            press(&mut input, &mut model, None);
            press(&mut input, &mut model, Some(KeyCode::Enter));
            assert_eq!(model.full_screen, None);
            assert_eq!(model.keyboard, None);
        }
    }

    #[test]
    fn shortcuts_can_be_changed() {
        let (mut model, mut input) = (model(true), GuestInput::default());
        model.preferences.shortcuts = vblub_manager::Shortcuts {
            release: Some("control+f12".into()),
            full_screen: None,
            next_machine: None,
        };
        model.turn_full_screen();
        input.check(&mut model);
        // It is a part of the other one no longer.
        press(&mut input, &mut model, None);
        assert!(model.has_mouse);
        press(&mut input, &mut model, Some(KeyCode::F12));
        assert!(!model.has_mouse && model.has_full_screen_bar());
        assert!(down(take(&mut input)).is_empty());
        press(&mut input, &mut model, Some(KeyCode::Enter));
        assert_eq!(model.full_screen, None);

        // While somebody chooses keys, none of them does anything.
        let listening = crate::shortcut::Listening::new(Purpose::FullScreen);
        model.listening = Some(listening);
        press(&mut input, &mut model, Some(KeyCode::PageUp));
        assert_eq!(model.full_screen, None);
        let chosen = input.chosen.take().unwrap().write();
        let expected = Some("control+alt+page-up");
        assert_eq!(chosen.full_screen.as_deref(), expected);
        // Another window ends it.
        model.listening = Some(crate::shortcut::Listening::new(Purpose::Release));
        input.leave(&mut model);
        assert!(model.listening.is_none());
    }

    /// Presses all of them one after the other and lets go in the same order.
    fn press_keys(input: &mut GuestInput, model: &mut Model, keys: &[(KeyCode, ModifiersState)]) {
        for pressed in [true, false] {
            let mut now = match pressed {
                true => ModifiersState::empty(),
                false => keys.iter().map(|(_, own)| *own).collect(),
            };
            for (place, own) in keys {
                now.set(*own, pressed);
                input.change_modifiers(model, now);
                let sign = format!("{place:?}").strip_prefix("Key").map(String::from);
                let key = Key::new(*place, sign.as_deref());
                if !input.find_shortcut(model, *place, key, pressed, false) {
                    input.key(model, *place, pressed, false);
                }
                input.check(model);
            }
        }
    }

    /// Those of the system that somebody can also choose as shortcuts of vBlub
    const CONTROL: ModifiersState = ModifiersState::CONTROL;
    const ALT: ModifiersState = ModifiersState::ALT;
    const SUPER: ModifiersState = ModifiersState::SUPER;
    const NONE: ModifiersState = ModifiersState::empty();

    #[test]
    fn machines_get_the_chosen_command_key() {
        for command in CommandKey::ALL {
            let (mut model, mut input) = (model(false), GuestInput::default());
            model.preferences.command_key = command;
            model.use_screen("one");
            input.check(&mut model);
            let (place, modifier) = match model.command_key() {
                CommandKey::Windows => (KeyCode::SuperLeft, SUPER),
                CommandKey::RightControl => (KeyCode::ControlRight, CONTROL),
                CommandKey::Alt => (KeyCode::AltLeft, ALT),
            };
            let key = |usage, pressed| Input::Key { usage, pressed };
            let both = |modifier: u8, other: u8| {
                let ways = [(modifier, true), (other, true)].into_iter();
                let ways = ways.chain([(modifier, false), (other, false)]);
                ways.map(|(usage, pressed)| key(usage, pressed))
                    .collect::<Vec<_>>()
            };
            let save = [(place, modifier), (KeyCode::KeyS, NONE)];
            press_keys(&mut input, &mut model, &save);
            assert_eq!(take(&mut input), both(0xe3, 0x16), "{command:?}");

            // "@" on a German Mac. Alt Gr is no modifier that shortcuts know.
            let at = [(KeyCode::AltRight, NONE), (KeyCode::KeyL, NONE)];
            press_keys(&mut input, &mut model, &at);
            assert_eq!(take(&mut input), both(0xe6, 0x0f), "{command:?}");
            assert_eq!(model.keyboard.as_deref(), Some("one"));
        }
    }

    /// They belong to the keys of this computer, whatever these are in a machine.
    #[test]
    fn shortcuts_work_with_every_command_key() {
        let f12 = (KeyCode::F12, NONE);
        let letter = (KeyCode::KeyJ, NONE);
        for command in CommandKey::ALL {
            for control in [KeyCode::ControlLeft, KeyCode::ControlRight] {
                let (control, alt) = ((control, CONTROL), (KeyCode::AltLeft, ALT));
                for (own, keys) in [
                    (None, vec![control, alt]),
                    (Some("control+j"), vec![control, letter]),
                    (Some("control+f12"), vec![control, f12]),
                    (Some("alt+j"), vec![alt, letter]),
                    (Some("command+j"), vec![(KeyCode::SuperLeft, SUPER), letter]),
                    (Some("command+f12"), vec![(KeyCode::SuperRight, SUPER), f12]),
                ] {
                    let (mut model, mut input) = (model(true), GuestInput::default());
                    model.preferences.command_key = command;
                    model.preferences.shortcuts.release = own.map(String::from);
                    model.use_screen("one");
                    input.check(&mut model);
                    press_keys(&mut input, &mut model, &keys);
                    assert_eq!(model.keyboard, None, "{command:?}, {own:?}");
                    assert!(down(take(&mut input)).is_empty(), "{command:?}, {own:?}");
                }
            }
        }
    }

    #[test]
    fn whole_keyboard_is_only_taken_while_somebody_uses_a_machine() {
        let (mut model, mut input) = (model(false), GuestInput::default());
        let click = |model: &mut Model, input: &mut GuestInput| {
            hover(model, true);
            for pressed in [true, false] {
                input.button(model, LEFT, pressed);
                input.check(model);
            }
        };
        click(&mut model, &mut input);
        // Nobody switched it on, and then: the desktop decides.
        assert!(!input.wants_whole_keyboard(&model));
        model.preferences.takes_whole_keyboard = true;
        assert!(!input.wants_whole_keyboard(&model));
        model.can_take_keyboard = true;
        assert!(input.wants_whole_keyboard(&model));

        // Control and Alt give it back.
        press(&mut input, &mut model, None);
        assert!(model.keyboard.is_none() && !input.wants_whole_keyboard(&model));
        click(&mut model, &mut input);
        assert!(input.wants_whole_keyboard(&model));

        // After another window, the machine has the keyboard again, but not all of it.
        input.leave(&mut model);
        input.check(&mut model);
        assert!(!input.wants_whole_keyboard(&model));
        input.come_back();
        input.check(&mut model);
        assert!(model.keyboard.is_some() && !input.wants_whole_keyboard(&model));
        input.key(&model, KeyCode::KeyA, true, false);
        assert!(!input.wants_whole_keyboard(&model));
        click(&mut model, &mut input);
        assert!(input.wants_whole_keyboard(&model));

        // Another program has it.
        input.wait_for_click();
        assert!(!input.wants_whole_keyboard(&model));
        click(&mut model, &mut input);
        assert!(input.wants_whole_keyboard(&model));

        // Somebody went away. The next key or movement takes it again.
        let long_ago = || Instant::now().checked_sub(REST);
        for use_it in [
            (|input, model| _ = input.key(model, KeyCode::KeyA, true, false))
                as fn(&mut GuestInput, &Model),
            |input, model| input.move_to(model, 120.0, 70.0),
        ] {
            // None if this computer started a moment ago
            input.used = long_ago();
            assert!(!input.wants_whole_keyboard(&model));
            use_it(&mut input, &model);
            assert!(input.wants_whole_keyboard(&model));
        }

        model.set_status("one", Status::Paused);
        input.check(&mut model);
        assert!(!input.wants_whole_keyboard(&model));

        // Full screen also gives a machine the keyboard.
        model.set_status("one", Status::Running);
        model.turn_full_screen();
        input.check(&mut model);
        assert!(input.wants_whole_keyboard(&model));
        press(&mut input, &mut model, None);
        assert!(model.has_full_screen_bar() && !input.wants_whole_keyboard(&model));
    }

    #[test]
    fn full_screen_of_a_machine_that_ends_gives_everything_back() {
        let (mut model, mut input) = (model(true), GuestInput::default());
        model.turn_full_screen();
        input.check(&mut model);
        assert!(model.has_mouse);
        model.set_status("one", Status::Suspended);
        input.check(&mut model);
        assert_eq!(model.full_screen, None);
        assert_eq!(model.keyboard, None);
        assert!(!model.has_mouse);
        assert_eq!(take(&mut input), [Input::ReleaseKeys]);
    }

    #[test]
    fn next_machine_gets_everything() {
        let (mut model, mut input) = (model(true), GuestInput::default());
        let machines = ["One", "Two"].map(|name| machine(name, Status::Running));
        model.set_machines(machines.into());
        let next = |input: &mut GuestInput, model: &mut Model| {
            press_key(input, model, KeyCode::KeyN, Some(Key::Sign('n')));
        };
        let keyboard = |model: &Model| model.keyboard.clone().unwrap_or_default();
        model.turn_full_screen();
        input.check(&mut model);
        assert!(model.has_mouse);
        next(&mut input, &mut model);
        assert_eq!(model.full_screen.as_ref().unwrap().id, "two");
        // Only the first one needs the mouse for itself.
        assert_eq!((&*keyboard(&model), model.has_mouse), ("two", false));
        // Nothing stays down in the one that is left.
        let waiting = std::mem::take(&mut input.waiting).into_iter();
        let old = waiting
            .filter(|(id, _)| id == "one")
            .map(|(_, input)| input);
        assert!(down(old.collect()).is_empty());
        next(&mut input, &mut model);
        assert_eq!((&*keyboard(&model), model.has_mouse), ("one", true));

        // Without the shortcut, while the guest still has the keyboard
        model.fill_with("two");
        input.check(&mut model);
        assert_eq!((&*keyboard(&model), model.has_mouse), ("two", false));
        model.fill_with("one");
        input.check(&mut model);
        assert_eq!((&*keyboard(&model), model.has_mouse), ("one", true));

        // In the window, the page changes, but only that of a machine.
        model.turn_full_screen();
        input.check(&mut model);
        next(&mut input, &mut model);
        assert_eq!(model.page, Page::Machine("two".into()));
        assert_eq!((&*keyboard(&model), model.has_mouse), ("two", false));
        input.release(&mut model);
        next(&mut input, &mut model);
        assert_eq!(model.page, Page::Machine("one".into()));
        assert_eq!(model.keyboard, None);
        model.open(Page::All);
        next(&mut input, &mut model);
        assert_eq!(model.page, Page::All);
    }
}
