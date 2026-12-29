//! The settings of vBlub as a whole, and the pages behind them: licences, and a
//! report for others

use super::{Actions, assistants};
use crate::{
    logo,
    model::{Action, FileFor, Licence, Machine, Model, Page, Preference, ProgramTab, WebPage},
    report::VERSION,
    shortcut::{Purpose, Shortcuts},
    style::{self, Kind},
};
use egui::{Color32, Frame, Margin, RichText, Ui};
use vblub_control::CommandKey;
use vblub_manager::Openness;

const LICENCE: &str = include_str!("../../../../LICENSE");
const PARTS: &str = include_str!("../../../../THIRD-PARTY.md");
const OPENBIOS: &str = include_str!("../../../../packages/OpenBIOS.txt");
/// Written by a script. The names of crates that are only for tests come after the
/// ones that are shown.
const CRATES: &str = include_str!("../../../../packages/crates.txt");

const HOME_WARNING: &str = "Every device in your home network can then use the forwarded ports of \
    machines that are open. Old systems have known holes that nobody repairs any more, and \
    passwords may cross the network readable.";

pub fn show(ui: &mut Ui, model: &Model, actions: &mut Actions) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        ui.heading("Settings");
        ui.label(style::soft(
            "For vBlub as a whole. Each machine has its own.",
        ));
    });
    let mut tab = model.program_tab;
    let tabs = [
        (ProgramTab::General, "General"),
        (ProgramTab::Assistants, "AI assistants"),
        (ProgramTab::About, "About"),
    ];
    style::choice(ui, &mut tab, &tabs);
    if tab != model.program_tab {
        actions.push(Action::ShowProgram(tab));
    }
    match tab {
        ProgramTab::General => {}
        ProgramTab::Assistants => return assistants::show(ui, model, actions),
        ProgramTab::About => return show_about(ui, actions),
    }
    let has_problem = model.preferences_problem.is_some();
    if let Some(problem) = &model.preferences_problem {
        let text = format!(
            "{problem}. vBlub uses the usual settings and leaves the file as it is. You can put it \
             aside and start again."
        );
        if style::banner(ui, &text, Some("Start again")) {
            actions.push(Action::StartPreferencesAgain);
        }
    }
    ui.add_enabled_ui(!has_problem && !model.is_closing, |ui| {
        ui.spacing_mut().item_spacing.y = 18.0;
        style::card(ui, |ui| show_files(ui, model, actions));
        style::card(ui, |ui| show_use(ui, model, actions));
        style::card(ui, |ui| show_shortcuts(ui, model, actions));
        // Macs have a Command key.
        if cfg!(not(target_os = "macos")) {
            style::card(ui, |ui| show_keyboard(ui, model, actions));
        }
        style::card(ui, |ui| show_network(ui, model, actions));
        style::card(ui, |ui| show_protection(ui, model, actions));
    });
}

fn show_files(ui: &mut Ui, model: &Model, actions: &mut Actions) {
    ui.label(style::title("Files"));
    let own = &model.preferences;
    let help = "Changing it moves and deletes nothing: vBlub only looks into the other folder.";
    style::row(ui, "Folder of the machines", help, |ui, _| {
        ui.add_space(10.0);
        ui.label(RichText::new(&model.library).monospace());
        let obstacle = model.folder_obstacle();
        ui.add_enabled_ui(obstacle.is_none(), |ui| {
            ui.horizontal(|ui| {
                let response = style::button(ui, Kind::Normal, "Change…");
                super::name_for(&response, "Change the folder of the machines");
                if response.clicked() {
                    actions.push(Action::ChooseFile(FileFor::Machines));
                }
                if own.machines.is_some()
                    && style::button(ui, Kind::Quiet, "Use the usual folder").clicked()
                {
                    actions.push(Action::UseUsualFolder);
                }
            });
        });
        if let Some(obstacle) = obstacle {
            ui.label(style::soft(obstacle));
        }
    });
    let help = "vBlub only reads it. Choosing a file begins there, and vBlub finds the ROMs of \
                graphics cards in it.";
    style::row(ui, "Folder of your discs and ROMs", help, |ui, _| {
        ui.add_space(10.0);
        match &own.files {
            Some(folder) => ui.label(RichText::new(folder).monospace()),
            None => ui.label(style::soft("None yet")),
        };
        if own.files.is_some() {
            let roms = model.new.roms.iter();
            let mut cards: Vec<_> = roms.map(|rom| rom.card.label()).collect();
            cards.sort_unstable();
            cards.dedup();
            let text = match cards.is_empty() {
                true => "No ROM of a Radeon 9700 or 9000 Pro in it".into(),
                false => format!("ROM found: {}", cards.join(", ")),
            };
            ui.label(style::soft(text));
        }
        ui.horizontal(|ui| {
            let response = style::button(ui, Kind::Normal, "Change…");
            super::name_for(&response, "Change the folder of your discs and ROMs");
            if response.clicked() {
                actions.push(Action::ChooseFile(FileFor::Files));
            }
            if own.files.is_some() && style::button(ui, Kind::Quiet, "Use none").clicked() {
                actions.push(Action::ForgetFiles);
            }
        });
    });
}

fn show_use(ui: &mut Ui, model: &Model, actions: &mut Actions) {
    ui.label(style::title("Use"));
    let own = &model.preferences;
    let help = "Suspended machines continue where they were.";
    style::row(ui, "When I close the window", help, |ui, _| {
        let mut asks = own.asks_before_closing;
        let kinds = [(false, "Suspend all machines"), (true, "Ask me")];
        style::choice(ui, &mut asks, &kinds);
        if asks != own.asks_before_closing {
            actions.push(Action::Prefer(Preference::AsksBeforeClosing(asks)));
        }
    });
    let help = "Whether your computer keeps up with a machine that runs";
    style::row(ui, "Show the speed of each machine", help, |ui, label| {
        let mut shows = own.shows_speed;
        if style::switch(ui, &mut shows, label) {
            actions.push(Action::Prefer(Preference::ShowsSpeed(shows)));
        }
    });
}

/// Beside one that was chosen before vBlub knew that, or written into the file
const KEPT_SHORTCUT: &str = if cfg!(any(target_os = "macos", windows)) {
    "Your system keeps this one for itself, so it may do nothing here."
} else {
    "Your desktop keeps this one for itself, so it may do nothing here."
};

fn show_shortcuts(ui: &mut Ui, model: &Model, actions: &mut Actions) {
    ui.label(style::title("Keyboard shortcuts"));
    let understood = Shortcuts::read(&model.preferences.shortcuts);
    if understood.is_none() {
        let text = "vBlub does not understand the shortcuts in its settings, so the usual ones \
                    count.";
        ui.label(RichText::new(text).color(style::AMBER));
    }
    let own = understood.clone().unwrap_or_default();
    for purpose in Purpose::ALL {
        let help = match purpose {
            Purpose::Release => {
                "When a machine has them. In full screen, this also shows and hides a bar."
            }
            Purpose::FullScreen => "Fills the display with the machine that you see, and back.",
            Purpose::NextMachine => {
                "From a machine to the next one that runs, also in full screen."
            }
        };
        style::row(ui, purpose.label(), help, |ui, _| {
            let listening = model.listening.as_ref();
            let Some(listening) = listening.filter(|own| own.purpose == purpose) else {
                style::bar(ui, |ui| {
                    ui.label(style::strong(own.get(purpose).to_string(), 15.0));
                    let response = style::button(ui, Kind::Normal, "Change");
                    let name = format!("Change the keys for “{}”", purpose.label());
                    super::name_for(&response, &name);
                    if response.clicked() {
                        actions.push(Action::ListenForKeys(purpose));
                    }
                });
                if own.get(purpose).is_kept() {
                    super::warn(ui, KEPT_SHORTCUT);
                }
                return;
            };
            style::bar(ui, |ui| {
                let keys = listening.keys();
                let text = keys.unwrap_or_else(|| "Press the new keys…".into());
                ui.label(style::strong(text, 15.0).color(style::BLUE));
                if style::button(ui, Kind::Normal, "Cancel").clicked() {
                    actions.push(Action::StopListening);
                }
            });
            match &listening.problem {
                Some(problem) => ui.label(RichText::new(problem).color(style::RED)),
                None => ui.label(style::soft(
                    "Two or three together. They count when you let go. Escape changes nothing.",
                )),
            };
        });
    }
    if understood != Some(Shortcuts::default())
        && style::button(ui, Kind::Quiet, "Use the usual ones").clicked()
    {
        let usual = Preference::Shortcuts(Shortcuts::default());
        actions.push(Action::Prefer(usual));
    }
}

/// Which keys never reach a machine with this choice, as far as vBlub knows
fn kept_keys(command: CommandKey) -> &'static str {
    match command {
        CommandKey::Windows if cfg!(windows) => {
            "Windows keeps this key alone and with many letters, such as S, P, V and X, so Save, \
             Print and Paste do not reach your Macs."
        }
        CommandKey::Windows => {
            "Your desktop keeps this key alone and with S, O, P, E, D, L, Space and the arrows, so \
             Save, Open and Print do not reach your Macs."
        }
        CommandKey::RightControl if cfg!(windows) => {
            "Windows keeps this key with Escape, and together with Alt, it is for the shortcuts \
             above and for Windows."
        }
        CommandKey::RightControl => {
            "Your desktop keeps this key only together with Alt, for Escape, L, T, the arrows and \
             some others, and so does vBlub for the shortcuts above."
        }
        CommandKey::Alt if cfg!(windows) => {
            "Windows keeps Alt with Tab, Escape, Space and F4, and the Windows key alone, which \
             opens its menu."
        }
        CommandKey::Alt => {
            "Your desktop keeps Alt with Tab, Space and some F keys, such as F4, and the Windows \
             key alone, which opens its menu."
        }
    }
}

fn show_keyboard(ui: &mut Ui, model: &Model, actions: &mut Actions) {
    ui.label(style::title("Keyboard of your Macs"));
    let help = "Your keyboard has none, so another key stands in for it, in all machines and at \
                once. The shortcuts above and Alt Gr work with every choice.";
    style::row(ui, "Command key", help, |ui, _| {
        ui.spacing_mut().item_spacing.y = 6.0;
        let own = model.command_key();
        let mut chosen = own;
        let keys = CommandKey::ALL.map(|key| {
            let label = match key {
                CommandKey::Windows => "Windows key",
                CommandKey::RightControl => "Right Control",
                CommandKey::Alt => "Alt, with the Windows key as Option",
            };
            (key, label.into())
        });
        style::options(ui, &mut chosen, &keys);
        if chosen != own {
            actions.push(Action::Prefer(Preference::CommandKey(chosen)));
        }
        let kept = match model.takes_whole_keyboard() {
            true => "Your desktop keeps no key while a machine has the keyboard.",
            false => kept_keys(own),
        };
        ui.label(style::soft(kept));
    });
    if cfg!(not(target_os = "linux")) {
        return;
    }
    let help = "Also those that your desktop keeps otherwise, once you have clicked into the \
                screen of a machine or it fills the display.";
    style::row(ui, "Machines get every key", help, |ui, label| {
        if !model.can_take_keyboard {
            ui.add_space(10.0);
            ui.label(style::soft(
                "Your desktop uses Wayland. There, only the desktop decides which keys it keeps.",
            ));
            return;
        }
        let mut takes = model.preferences.takes_whole_keyboard;
        if style::switch(ui, &mut takes, label) {
            actions.push(Action::Prefer(Preference::TakesWholeKeyboard(takes)));
        }
        let release = &model.shortcuts().release;
        let seconds = vblub_input::PATIENCE.as_secs();
        super::warn(
            ui,
            &format!(
                "Until you press {release}, your desktop then gets no key, not even to change to \
                 another window or to lock the screen. It gets them back if nobody does anything \
                 for a minute, or if vBlub hangs for {seconds} seconds."
            ),
        );
    });
}

fn show_network(ui: &mut Ui, model: &Model, actions: &mut Actions) {
    ui.label(style::title("Network"));
    let label = "Machines may be opened to my home network";
    let help = "While this is off, no machine opens a port there, whatever its own settings say. \
                Switching it off closes those that are open.";
    style::row(ui, label, help, |ui, label| {
        let mut may = model.preferences.allowed.home_network;
        if style::switch(ui, &mut may, label) {
            actions.push(Action::Prefer(Preference::HomeNetwork(may)));
        }
        if may {
            ui.label(RichText::new(HOME_WARNING).color(style::AMBER));
            ui.label(style::soft(
                "Each machine still has a switch of its own. It counts from the next start of the \
                 machine.",
            ));
        }
        // What they have answered, also right after switching it off
        let is_open = |own: &Openness| matches!(own, Openness::Open | Openness::StillOpen(_));
        let machines = model.with_openness(is_open).into_iter();
        let names: Vec<_> = machines.map(Machine::name).collect();
        if !names.is_empty() {
            let text = format!("Open now: {}", names.join(", "));
            ui.label(style::strong(text, 15.0).color(style::AMBER));
        }
    });
}

fn show_protection(ui: &mut Ui, model: &Model, actions: &mut Actions) {
    ui.label(style::title("Protection"));
    // Windows does not close off files, so nobody should believe that.
    let (label, help) = if cfg!(windows) {
        (
            "Keep machines from starting programs",
            "On Windows, vBlub does not close off your files yet: a guest that breaks out of its \
             machine reaches all of them, but cannot start programs. If sound or 3D pictures fail \
             after an update of Windows, try it without. Counts from the next start of each \
             machine.",
        )
    } else {
        (
            "Lock machines in",
            "Then a guest that breaks out of its machine reaches only the files of that machine, \
             not yours. If sound or 3D pictures fail after an update of your system, try it \
             without. Counts from the next start of each machine.",
        )
    };
    style::row(ui, label, help, |ui, label| {
        let mut locks = !model.preferences.allowed.no_sandbox;
        if style::switch(ui, &mut locks, label) {
            actions.push(Action::Prefer(Preference::NoSandbox(!locks)));
        }
    });
}

fn show_about(ui: &mut Ui, actions: &mut Actions) {
    // All of it fits into the window as it opens.
    ui.spacing_mut().item_spacing.y = 12.0;
    let button = |ui: &mut Ui, kind, text: &str, actions: &mut Actions, action: Action| {
        if style::button(ui, kind, text).clicked() {
            actions.push(action);
        }
    };
    let frame = Frame::new().fill(style::LOGO_GROUND).corner_radius(12);
    let margin = Margin::symmetric(28, 20);
    frame.inner_margin(margin).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            let size = if ui.available_width() > 560.0 {
                152.0
            } else {
                96.0
            };
            logo::show(
                ui,
                size,
                "The logo of vBlub: a drop of water with a processor inside",
            );
            ui.add_space(20.0);
            ui.vertical(|ui| {
                ui.add_space(size * 0.14);
                ui.label(style::strong("vBlub", 38.0).color(Color32::WHITE));
                let slogan = RichText::new("An emulator for Power Macs with a G4");
                ui.label(slogan.size(18.0).color(style::LOGO_TEXT));
                ui.label(RichText::new(format!("Version {VERSION}")).color(style::LOGO_SOFT));
            });
        });
    });
    style::card(ui, |ui| {
        style::bar(ui, |ui| {
            ui.label(style::title("Made by blub3"));
            ui.add_space(12.0);
            let page = |page| Action::OpenWebPage(page);
            button(ui, Kind::Main, "blub3.com", actions, page(WebPage::Author));
            let on_github = page(WebPage::AuthorOnGitHub);
            button(ui, Kind::Normal, "github.com/blub3", actions, on_github);
        });
    });
    style::card(ui, |ui| {
        ui.label(style::title("Is something not right?"));
        ui.label(
            "Tell me on GitHub. A report about vBlub and your computer helps me: save it, look at \
             it, and add it there. It has no names or folders in it, and vBlub sends nothing by \
             itself.",
        );
        ui.horizontal_wrapped(|ui| {
            let issues = Action::OpenWebPage(WebPage::Issues);
            button(ui, Kind::Normal, "Issues on GitHub", actions, issues);
            button(
                ui,
                Kind::Normal,
                "Save report…",
                actions,
                Action::MakeReport,
            );
        });
    });
    style::card(ui, |ui| {
        ui.label(style::title("With the work of many others"));
        ui.label(
            "vBlub stands on OpenBIOS, the language Rust, and hundreds of open parts by other \
             people. Thank you.",
        );
        let licences = Action::Open(Page::Licences);
        button(ui, Kind::Normal, "Licences", actions, licences);
    });
    ui.label(style::soft(
        "vBlub has the Apache License 2.0. It is an independent project, not made, supported or \
         approved by Apple, AMD or any other company named here. It contains no software of Apple, \
         ATI or AMD and gives no right to use Mac OS. Mac, Mac OS, Power Mac, Radeon and other \
         names are trademarks of their owners.",
    ));
}

fn show_back(ui: &mut Ui, title: &str, actions: &mut Actions) {
    style::bar(ui, |ui| {
        ui.heading(title);
        let right = egui::Layout::right_to_left(egui::Align::Center);
        ui.with_layout(right, |ui| {
            if style::button(ui, Kind::Normal, "Back").clicked() {
                actions.push(Action::Open(Page::Settings));
            }
        });
    });
}

pub fn show_licences(ui: &mut Ui, model: &mut Model, actions: &mut Actions) {
    show_back(ui, "Licences", actions);
    let kinds = [
        (Licence::Own, "vBlub"),
        (Licence::Parts, "Fonts and more"),
        (Licence::OpenBios, "OpenBIOS"),
        (Licence::Crates, "Parts by others"),
    ];
    style::choice(ui, &mut model.licence, &kinds);
    let text = match model.licence {
        Licence::Own => LICENCE,
        Licence::Parts => PARTS,
        Licence::OpenBios => OPENBIOS,
        Licence::Crates => return style::card(ui, show_crates),
    };
    style::card(ui, |ui| {
        if model.licence == Licence::OpenBios {
            ui.label(
                "OpenBIOS is a separate program under the GNU General Public License 2. The \
                 package has this licence and the complete source in the folder “OpenBIOS”.",
            );
            ui.separator();
        }
        ui.label(RichText::new(text).monospace());
    });
}

/// Name, version, licence and address of the crates in the programs
fn crates() -> impl Iterator<Item = [&'static str; 4]> {
    CRATES.lines().filter_map(|line| {
        let mut parts = line.split('\t');
        let mut next = || parts.next();
        Some([next()?, next()?, next()?, next()?])
    })
}

fn show_crates(ui: &mut Ui) {
    let count = crates().count();
    ui.label(format!(
        "vBlub is built with the work of many others. Thank you. These are the {count} parts in the \
         language Rust, called crates, that are in vBlub for macOS, Windows or Linux."
    ));
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        for [name, version, licence, address] in crates() {
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                ui.label(style::strong(name, 15.0));
                ui.label(style::soft(version));
            });
            ui.label(licence);
            ui.label(style::soft(address));
        }
        ui.separator();
    });
    ui.label(
        "The package has the full texts of their licences, in the files “LICENSES of crates.txt” \
         and “LICENSES of Rust.html”. The package for macOS also has “LICENSE of MoltenVK.txt”.",
    );
}

pub fn show_report(ui: &mut Ui, model: &Model, actions: &mut Actions) {
    show_back(ui, "Report", actions);
    let Some(text) = &model.report else {
        return;
    };
    ui.label(
        "This helps others to understand a problem. It has no names, folders or addresses, and \
         nothing from inside of a machine. vBlub saves exactly what you see here, and sends it to \
         nobody.",
    );
    if style::button(ui, Kind::Main, "Save…").clicked() {
        actions.push(Action::ChooseFile(FileFor::Report));
    }
    style::card(ui, |ui| _ = ui.label(RichText::new(text).monospace()));
}
