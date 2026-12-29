//! One machine fills the display: when that ends, and when a bar is there.
//!
//! Nothing of vBlub is visible as long as the machine has the keyboard. If it
//! does not, a bar says so, with the ways out.

use crate::model::{Machine, Model, Notice, Page, Power, Status};
use std::collections::BTreeSet;
use vblub_manager::UsbState;

/// For how many seconds the shortcuts are shown at first, and news
pub const HINT_TIME: f64 = 5.0;
/// The same for the name of a machine that somebody goes to
const NAME_TIME: f64 = 2.0;

/// Of the bar
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Menu {
    Machines,
    Disc,
    More,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FullScreen {
    /// The folder of the machine
    pub id: String,
    /// What vBlub already told before
    known: BTreeSet<String>,
    /// The last notice, and whether it came since then
    notice: Option<Notice>,
    is_new: bool,
    /// When the view first drew it, in seconds
    told: Option<f64>,
    pub menu: Option<Menu>,
    status: Status,
    /// The machine had the keyboard before it stood still.
    had_keyboard: bool,
    /// When the view first drew it, in seconds
    began: Option<f64>,
    /// Somebody came from another machine, and only needs the name of this one.
    is_next: bool,
    /// The one that starts and then gets the display, and whether that was seen
    going_to: Option<(String, bool)>,
}

impl FullScreen {
    /// For how many seconds the shortcuts are still shown, or the name
    pub fn hint_left(&mut self, now: f64) -> Option<f64> {
        let time = if self.is_next { NAME_TIME } else { HINT_TIME };
        let left = *self.began.get_or_insert(now) + time - now;
        (left > 0.0).then_some(left)
    }

    pub fn is_next(&self) -> bool {
        self.is_next
    }

    /// The machine that gets the display as soon as it runs
    pub fn going_to(&self) -> Option<&str> {
        self.going_to.as_ref().map(|(id, _)| &**id)
    }
}

impl Model {
    /// The machine that the shortcut or a button can enlarge now
    pub fn can_fill(&self) -> Option<String> {
        self.has_fill_button().filter(|id| self.may_fill(id))
    }

    /// The machine with a button for that. It stays while something is asked, so that
    /// nothing moves, but nobody can press it.
    pub fn has_fill_button(&self) -> Option<String> {
        let id = if self.page == crate::model::Page::Running {
            self.chosen()?.id.clone()
        } else {
            self.visible_screen()?.into()
        };
        self.is_running(&id).then_some(id)
    }

    fn may_fill(&self, id: &str) -> bool {
        self.is_running(id) && !self.is_asking()
    }

    /// Something is asked that hides the machine or needs an answer.
    fn is_asking(&self) -> bool {
        self.is_asking_without_bar() || self.sure.is_some() || self.sure_text.is_some()
    }

    /// The bar cannot ask these.
    fn is_asking_without_bar(&self) -> bool {
        self.asks_to_close
            || self.is_closing
            || self.library_problem.is_some()
            || self.listening.is_some()
            || self.disk_in_use.is_some()
            || !self.last_versions.is_empty()
    }

    /// What vBlub tells now, apart from questions and notices
    fn news_for_full(&self, id: &str) -> BTreeSet<String> {
        let mut news = BTreeSet::new();
        let is_still_open = |own: &_| matches!(own, vblub_manager::Openness::StillOpen(_));
        for machine in self.with_openness(is_still_open) {
            news.insert(format!("still open: {}", machine.id));
        }
        for job in self.jobs.iter().filter(|job| job.result.is_some()) {
            news.insert(format!("job: {}", job.number));
        }
        for usb in self.usb.get(id).into_iter().flatten() {
            if matches!(usb.state, UsbState::PulledOut | UsbState::Failed { .. }) {
                news.insert(format!("usb: {} {:?}", usb.device.plugged_in, usb.state));
            }
        }
        let machine = self.machine(id);
        if machine.is_some_and(|machine| self.slow_clock(machine).is_some()) {
            news.insert("slow clock".into());
        }
        news
    }

    /// Gives it the whole display, the keyboard, and the mouse if it takes all
    /// of it.
    pub fn enter_full_screen(&mut self, id: &str) {
        if !self.may_fill(id) {
            return;
        }
        self.full_screen = Some(FullScreen {
            id: id.into(),
            known: self.news_for_full(id),
            notice: self.notice.clone(),
            is_new: false,
            told: None,
            menu: None,
            status: Status::Running,
            had_keyboard: true,
            began: None,
            is_next: false,
            going_to: None,
        });
        self.use_full_screen();
    }

    /// The machines that somebody can go to from this one, those that run first
    pub fn others(&self, id: &str) -> Vec<&Machine> {
        let is_other = |machine: &&Machine| {
            let unusable = [Status::Template, Status::Damaged, Status::Newer];
            let is_usable = !unusable.contains(&machine.status);
            is_usable && machine.id != id
        };
        let mut others: Vec<_> = self.machines().iter().filter(is_other).collect();
        let place = |status: Status| (status != Status::Running, !status.is_on());
        others.sort_by_key(|machine| place(machine.status));
        others
    }

    /// Shows another machine that is on in full screen instead, with the keyboard.
    /// The page behind it follows.
    pub fn fill_with(&mut self, id: &str) {
        let machine = self.machine(id);
        let Some(status) = machine.map(|it| it.status).filter(|it| it.is_on()) else {
            return;
        };
        if self.full_screen.is_none() {
            return;
        }
        if self.page != Page::Running {
            self.open(Page::Machine(id.into()));
        }
        self.cancel_question();
        self.chosen = Some(id.into());
        self.keyboard = None;
        self.has_mouse = false;
        let known = self.news_for_full(id);
        let notice = self.notice.clone();
        if let Some(full) = &mut self.full_screen {
            *full = FullScreen {
                id: id.into(),
                known,
                // What is told now stays.
                notice,
                is_new: full.is_new,
                told: full.told,
                menu: None,
                status,
                had_keyboard: true,
                began: None,
                is_next: true,
                going_to: None,
            };
        }
        self.use_full_screen();
    }

    /// The same as soon as it runs. Until then, the old one stays.
    pub fn fill_when_running(&mut self, id: &str) {
        if let Some(full) = &mut self.full_screen {
            full.going_to = Some((id.into(), false));
            full.menu = None;
        }
    }

    /// The next one that runs, in the order of the list at the side
    fn next_machine(&self, id: &str) -> Option<String> {
        let machines = self.machines();
        let place = machines.iter().position(|machine| machine.id == id)?;
        let (before, after) = machines.split_at(place + 1);
        let mut others = after.iter().chain(&before[..place]);
        let next = others.find(|machine| machine.status == Status::Running)?;
        Some(next.id.clone())
    }

    /// Whether somebody is at a machine, so that there can be a next one
    pub fn can_go_to_next(&self) -> bool {
        let is_there = self.full_screen.is_some() || matches!(self.page, Page::Machine(_));
        is_there && !self.is_asking()
    }

    /// The shortcut. In the window, the other one only gets the keyboard if the
    /// old one had it.
    pub fn go_to_next(&mut self, had_keyboard: bool) {
        let full = self.full_screen.as_ref().map(|full| full.id.clone());
        let id = match (&full, &self.page) {
            (Some(id), _) | (None, Page::Machine(id)) => id.clone(),
            _ => return,
        };
        let Some(next) = self.next_machine(&id) else {
            // As if nobody had pressed anything
            if full.is_some() && had_keyboard {
                self.use_full_screen();
            } else if had_keyboard {
                self.use_screen(&id);
            }
            return self.tell("No other machine runs");
        };
        if full.is_some() {
            return self.fill_with(&next);
        }
        self.open(Page::Machine(next.clone()));
        if had_keyboard {
            self.use_screen(&next);
        }
    }

    /// Goes to the machine that was started for that, or gives up.
    fn follow_start(&mut self) {
        let Some(full) = &self.full_screen else {
            return;
        };
        let Some((id, was_seen)) = full.going_to.clone() else {
            return;
        };
        let status = self.machine(&id).map(|machine| machine.status);
        let has_problem = self.notice != full.notice
            && self.notice.as_ref().is_some_and(|notice| notice.is_problem);
        let going_to = match status {
            Some(Status::Running) => return self.fill_with(&id),
            Some(Status::Starting) if !has_problem => Some((id, true)),
            _ if !was_seen && !has_problem => Some((id, false)),
            _ => None,
        };
        if going_to.is_none() {
            // The bar says why.
            self.keyboard = None;
            self.has_mouse = false;
        }
        if let Some(full) = &mut self.full_screen {
            full.going_to = going_to;
        }
    }

    pub fn leave_full_screen(&mut self) {
        self.full_screen = None;
        self.has_mouse = false;
    }

    /// The shortcut
    pub fn turn_full_screen(&mut self) {
        if self.full_screen.is_some() {
            self.leave_full_screen();
        } else if let Some(id) = self.can_fill() {
            self.enter_full_screen(&id);
        }
    }

    pub fn has_full_screen_bar(&self) -> bool {
        let full = self.full_screen.as_ref();
        full.is_some_and(|full| self.keyboard.as_ref() != Some(&full.id))
    }

    /// Gives the machine the keyboard, and the mouse if it takes all of it.
    pub fn use_full_screen(&mut self) {
        if let Some(id) = self.full_screen.as_ref().map(|full| full.id.clone()) {
            self.use_screen(&id);
            self.has_mouse = self.is_relative(&id);
        }
    }

    /// What to tell over the picture or in the bar, and after how many seconds to
    /// look again. Good news go by themselves.
    pub fn told_in_full_screen(&mut self, now: f64) -> (Option<String>, Option<f64>) {
        let Some(full) = self.full_screen.as_mut().filter(|full| full.is_new) else {
            return (None, None);
        };
        let Some(notice) = &self.notice else {
            return (None, None);
        };
        let text = Some(notice.text.clone());
        if notice.is_problem {
            return (text, None);
        }
        let left = *full.told.get_or_insert(now) + HINT_TIME - now;
        if left > 0.0 {
            return (text, Some(left));
        }
        full.notice = None;
        full.is_new = false;
        self.notice = None;
        (None, None)
    }

    /// Ends full screen if the machine is gone, or if vBlub has something to ask
    /// or to tell that the bar cannot. To be called after everything that can
    /// change the model.
    pub fn check_full_screen(&mut self) {
        self.follow_start();
        let has_bar = self.has_full_screen_bar();
        let Some(full) = &self.full_screen else {
            return;
        };
        let id = full.id.clone();
        let Some(status) = self.machine(&id).map(|machine| machine.status) else {
            return self.leave_full_screen();
        };
        // The third and the fourth only come with a snapshot.
        let is_there = matches!(
            status,
            Status::Running | Status::Paused | Status::TakingSnapshot | Status::Starting
        );
        let is_own = |own: &String| has_bar && *own == id;
        let is_asking = self.is_asking_without_bar()
            || self.disk_trouble(&id).is_some()
            || self.sure.as_ref().is_some_and(|(own, power)| {
                !is_own(own)
                    || !matches!(power, Power::Reset | Power::Off)
                    || self.pulls_out_usb(own, *power)
            })
            || self.sure_text.as_ref().is_some_and(|(own, _)| !is_own(own));
        let has_news = !self.news_for_full(&id).is_subset(&full.known);
        let is_new = self.notice.is_some() && self.notice != full.notice;
        let is_problem = self.notice.as_ref().is_some_and(|notice| notice.is_problem);
        if !is_there || is_asking || has_news || is_new && is_problem && !has_bar {
            return self.leave_full_screen();
        }
        let has_keyboard = !has_bar;
        let notice = self.notice.clone();
        let Some(full) = &mut self.full_screen else {
            return;
        };
        if is_new {
            full.is_new = true;
            full.told = None;
        }
        full.notice = notice;
        if has_keyboard {
            full.menu = None;
        }
        let before = std::mem::replace(&mut full.status, status);
        if before == Status::Running && status != before {
            full.had_keyboard = has_keyboard;
        }
        let goes_on = before == Status::Paused || full.had_keyboard;
        if status == Status::Running && before != status && goes_on {
            self.use_full_screen();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Page, Power, Screen, tests::machine};

    fn model() -> Model {
        let mut model = Model::default();
        let machines = [("One", Status::Running), ("Two", Status::Running)];
        model.set_machines(machines.map(|(name, now)| machine(name, now)).into());
        model.open(Page::Machine("one".into()));
        model
    }

    fn filled() -> Model {
        let mut model = model();
        model.turn_full_screen();
        assert_eq!(model.full_screen.as_ref().unwrap().id, "one");
        model
    }

    #[test]
    fn shortcuts_are_shown_at_first() {
        let mut model = filled();
        let full = model.full_screen.as_mut().unwrap();
        let left = [10.0, 14.0, 15.0, 99.0].map(|now| full.hint_left(now));
        assert_eq!(left, [Some(5.0), Some(1.0), None, None]);
    }

    #[test]
    fn shortcut_fills_the_display_and_leads_back() {
        let mut model = filled();
        assert_eq!(model.keyboard.as_deref(), Some("one"));
        assert!(!model.has_mouse);
        assert_eq!(model.usable_screens(), ["one"]);
        model.turn_full_screen();
        assert_eq!(model.full_screen, None);
        assert_eq!(model.page, Page::Machine("one".into()));
        // The chosen one of those side by side
        model.open(Page::Running);
        model.use_screen("two");
        model.turn_full_screen();
        assert_eq!(model.usable_screens(), ["two"]);
        assert_eq!(model.visible_screens(), ["two"]);
        // The menu of machines has small pictures of the others.
        model.full_screen.as_mut().unwrap().menu = Some(Menu::Machines);
        assert_eq!(model.usable_screens(), ["two"]);
        assert_eq!(model.visible_screens(), ["two", "one"]);
        model.full_screen.as_mut().unwrap().menu = Some(Menu::More);
        assert_eq!(model.visible_screens(), ["two"]);
        model.turn_full_screen();
        assert_eq!(model.usable_screens(), ["one", "two"]);
        // Nothing to fill it with
        for page in [Page::All, Page::Settings] {
            model.open(page);
            model.turn_full_screen();
            assert_eq!(model.full_screen, None);
        }
        model.set_status("one", Status::Paused);
        model.open(Page::Machine("one".into()));
        assert_eq!(model.can_fill(), None);
    }

    #[test]
    fn guests_that_need_the_mouse_get_it() {
        let mut model = model();
        let screen = Screen {
            is_relative: true,
            picture: None,
        };
        model.screens.insert("one".into(), screen);
        model.turn_full_screen();
        assert!(model.has_mouse);
        model.turn_full_screen();
        assert!(!model.has_mouse);
    }

    #[test]
    fn it_ends_by_itself() {
        let ends = |change: fn(&mut Model)| {
            let mut model = filled();
            change(&mut model);
            model.check_full_screen();
            if model.machine("one").is_some() {
                assert_eq!(model.page, Page::Machine("one".into()));
            }
            model.full_screen.is_none()
        };
        for status in [
            Status::Off,
            Status::Suspended,
            Status::Suspending,
            Status::Damaged,
            Status::InUse,
        ] {
            let mut model = filled();
            model.set_status("one", status);
            model.check_full_screen();
            assert_eq!(model.full_screen, None, "{status:?}");
        }
        assert!(ends(|model| model.set_machines(vec![])));
        assert!(ends(|model| model.complain("The disk is full")));
        assert!(ends(|model| model.asks_to_close = true));
        assert!(ends(|model| model.is_closing = true));
        assert!(ends(|model| _ = model.confirm("one", Power::Off)));
        assert!(ends(|model| {
            model.keyboard = None;
            _ = model.confirm("two", Power::Off);
        }));
        // These are no reason.
        assert!(!ends(|model| model.tell("Saved")));
        assert!(!ends(|_| {}));
        assert!(!ends(|model| model.set_status("two", Status::Off)));
    }

    #[test]
    fn news_are_told_for_some_seconds() {
        let mut model = model();
        model.complain("An old one");
        model.turn_full_screen();
        model.check_full_screen();
        assert_eq!(model.told_in_full_screen(1.0), (None, None));
        model.tell("Saved");
        model.check_full_screen();
        let text = || Some("Saved".to_string());
        assert_eq!(model.told_in_full_screen(1.0), (text(), Some(5.0)));
        model.check_full_screen();
        assert_eq!(model.told_in_full_screen(5.0), (text(), Some(1.0)));
        assert_eq!(model.told_in_full_screen(6.0), (None, None));
        assert_eq!(model.notice, None);
        assert!(model.full_screen.is_some());
    }

    #[test]
    fn bar_tells_and_asks() {
        let mut model = filled();
        model.keyboard = None;
        assert!(!model.confirm("one", Power::Reset));
        model.check_full_screen();
        assert!(model.full_screen.is_some());
        model.cancel_question();
        model.sure_text = Some(("one".into(), "two\nlines".into()));
        model.complain("The disk is full");
        model.check_full_screen();
        for now in [0.0, 100.0] {
            let (text, _) = model.told_in_full_screen(now);
            assert_eq!(text.as_deref(), Some("The disk is full"));
        }
        // It stays for the window.
        model.leave_full_screen();
        assert!(model.notice.is_some());
    }

    #[test]
    fn next_running_machine_is_that_of_the_list() {
        let mut model = filled();
        let statuses = [
            Status::Running,
            Status::Off,
            Status::Running,
            Status::Paused,
        ];
        let names = ["A", "B", "C", "D"];
        let machines = names.into_iter().zip(statuses);
        model.set_machines(
            machines
                .map(|(name, status)| machine(name, status))
                .collect(),
        );
        let next = |id| model.next_machine(id);
        assert_eq!(next("a").as_deref(), Some("c"));
        for id in ["b", "c"] {
            let expected = if id == "b" { "c" } else { "a" };
            assert_eq!(next(id).as_deref(), Some(expected));
        }
        assert_eq!(next("d").as_deref(), Some("a"));
        let others: Vec<_> = model.others("a").iter().map(|it| it.id.clone()).collect();
        assert_eq!(others, ["c", "d", "b"]);
    }

    #[test]
    fn without_another_one_nothing_happens() {
        let mut model = filled();
        model.set_status("two", Status::Off);
        model.go_to_next(true);
        model.check_full_screen();
        assert_eq!(model.full_screen.as_ref().unwrap().id, "one");
        assert!(!model.has_full_screen_bar());
        let (text, _) = model.told_in_full_screen(0.0);
        assert_eq!(text.as_deref(), Some("No other machine runs"));
    }

    #[test]
    fn display_goes_to_a_machine_when_it_runs() {
        let mut model = filled();
        model.set_status("two", Status::Off);
        model.keyboard = None;
        model.fill_when_running("two");
        let id = |model: &Model| model.full_screen.as_ref().unwrap().id.clone();
        for status in [Status::Off, Status::Starting] {
            model.set_status("two", status);
            model.check_full_screen();
            assert_eq!(id(&model), "one");
        }
        model.set_status("two", Status::Running);
        model.check_full_screen();
        assert_eq!(id(&model), "two");
        assert_eq!(model.keyboard.as_deref(), Some("two"));
        assert_eq!(model.page, Page::Machine("two".into()));
        let full = model.full_screen.as_mut().unwrap();
        let left = [10.0, 11.0, 12.0].map(|now| full.hint_left(now));
        assert_eq!(left, [Some(2.0), Some(1.0), None]);
        // The first one runs on, and its end does not matter.
        model.set_status("one", Status::Off);
        model.check_full_screen();
        assert_eq!(id(&model), "two");
    }

    #[test]
    fn one_stays_if_the_other_cannot_start() {
        let mut model = filled();
        model.set_status("two", Status::Suspended);
        model.fill_when_running("two");
        model.set_status("two", Status::Starting);
        model.check_full_screen();
        model.set_status("two", Status::Suspended);
        model.complain("Two: its disc is missing");
        model.check_full_screen();
        let full = model.full_screen.as_ref().unwrap();
        assert_eq!((&*full.id, full.going_to()), ("one", None));
        assert!(model.has_full_screen_bar());
        let (text, _) = model.told_in_full_screen(0.0);
        assert_eq!(text.as_deref(), Some("Two: its disc is missing"));
        // It does not go there later.
        model.set_status("two", Status::Running);
        model.check_full_screen();
        assert_eq!(model.full_screen.as_ref().unwrap().id, "one");
    }

    #[test]
    fn a_paused_machine_can_be_shown() {
        let mut model = filled();
        model.set_status("two", Status::Paused);
        model.fill_with("two");
        model.check_full_screen();
        assert_eq!(model.full_screen.as_ref().unwrap().id, "two");
        assert!(model.has_full_screen_bar());
        model.set_status("two", Status::Running);
        model.check_full_screen();
        assert!(!model.has_full_screen_bar());
    }

    #[test]
    fn snapshots_do_not_end_it() {
        for has_keyboard in [true, false] {
            let mut model = filled();
            if !has_keyboard {
                model.keyboard = None;
            }
            for status in [Status::TakingSnapshot, Status::Starting] {
                model.set_status("one", status);
                model.check_full_screen();
                assert!(model.full_screen.is_some());
                // The guest input takes it from machines that stand still.
                model.keyboard = None;
            }
            model.set_status("one", Status::Running);
            model.check_full_screen();
            assert_eq!(model.has_full_screen_bar(), !has_keyboard);
        }
    }

    #[test]
    fn a_paused_machine_stays_and_gets_the_keyboard_again() {
        let mut model = filled();
        model.set_status("one", Status::Paused);
        model.keyboard = None;
        model.check_full_screen();
        assert!(model.full_screen.is_some());
        assert_eq!(model.keyboard, None);
        assert!(model.has_full_screen_bar());
        model.use_full_screen();
        assert!(model.has_full_screen_bar(), "nothing to type into");
        model.set_status("one", Status::Running);
        model.check_full_screen();
        assert!(!model.has_full_screen_bar());
        assert_eq!(model.keyboard.as_deref(), Some("one"));
        // Only then: somebody may have taken it back.
        model.keyboard = None;
        model.check_full_screen();
        assert_eq!(model.keyboard, None);
    }
}
