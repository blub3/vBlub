//! What AI assistants may do: for all of vBlub, and with one machine. Everything here
//! counts at once.

use super::{Actions, name_for, warn};
use crate::{
    model::{
        Action, AssistantChange, AssistantSwitch, Machine, MachineChange, Model, Page, ProgramTab,
        Tab,
    },
    style::{self, Kind},
};
use egui::{Align, Label, Layout, RichText, Ui, vec2};
use vblub_manager::{
    Abilities, Ability, AssistantChoice, AssistantDeed, AssistantSettings, assistant_warnings, date,
};

const HELP: &str = "An assistant such as Claude can then work with your machines, as far as the \
     switches below allow. Switching this off stops them at once.";
/// Never without this: the switches bind only those who come through our connection.
const LIMITS: &str = "Pictures of the screen go to the assistant, and many assistants send them to \
     their maker. Text on the screen of a machine, such as a web page, can mislead them, so allow \
     only what they need. Assistants cannot change these switches through this connection. One \
     that may also run commands on this computer can do everything that you can.";
const FIRST_STEPS: [&str; 4] = [
    "1. Switch this on.",
    "2. Below, switch on a machine that they may use.",
    "3. Connect your assistant, as described here.",
    "4. Leave vBlub open. Ask: “Which machines are in vBlub?”",
];
const LOCKED: &str = "The settings of this machine are locked, so you can only allow less.";
/// How many entries of the list are there at first
const FEW: usize = 5;
/// Below this, a table with a column for each ability has no room.
const TABLE: f32 = 860.0;

fn help(ability: Ability) -> &'static str {
    match ability {
        Ability::See => "Take pictures of the screen, and read the state and the speed.",
        Ability::Use => {
            "Click and type in the machine, as you would. They can do everything that the machine \
             can, also send something to the internet."
        }
        Ability::Power => {
            "Start, pause, suspend, reset and switch off the machine. A reset or switching off \
             loses what is not saved in it."
        }
        Ability::Snapshots => {
            "Take them and go back to them. What is there before going back becomes a snapshot, \
             too; files that you saved in the machine since then are only in that one."
        }
        Ability::Settings => {
            "While the machine is off: change name, memory, processor and forwarded ports, make \
             disks larger, and switch the internet on and off. At any time: change the disc in \
             the drive. They see the names of the discs in the folder that you chose under General."
        }
        Ability::Delete => "Move the machine with its disks to the trash.",
    }
}

/// A switch with texts at the left. Returns the new value if somebody changed it.
fn line(ui: &mut Ui, title: RichText, help: &str, is_on: bool) -> Option<bool> {
    let texts = |ui: &mut Ui| {
        let id = ui.label(title).id;
        if !help.is_empty() {
            ui.label(style::soft(help));
        }
        id
    };
    let mut new = is_on;
    style::line(ui, texts, |ui, label| {
        style::switch(ui, &mut new, label);
    });
    (new != is_on).then_some(new)
}

/// Pale if it has no effect now
fn faded<T>(ui: &mut Ui, is_faded: bool, content: impl FnOnce(&mut Ui) -> T) -> T {
    ui.scope(|ui| {
        if is_faded {
            ui.multiply_opacity(0.5);
        }
        content(ui)
    })
    .inner
}

pub fn show(ui: &mut Ui, model: &Model, actions: &mut Actions) {
    let all = match &model.assistants {
        Ok(all) => all,
        Err(problem) => {
            if style::banner(ui, problem, Some("Forget these switches")) {
                actions.push(Action::ForgetAssistants);
            }
            show_limits(ui);
            return;
        }
    };
    let set = |switch, is_on| Action::SetAssistants(AssistantChange { switch, is_on });
    style::card(ui, |ui| {
        let title = style::title("AI assistants may use vBlub");
        if let Some(is_on) = line(ui, title, HELP, all.is_on) {
            actions.push(set(AssistantSwitch::All, is_on));
        }
        ui.separator();
        ui.label(style::strong("To begin", 15.0));
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            for step in FIRST_STEPS {
                ui.label(step);
            }
        });
        ui.label(style::soft(match &model.last_heard {
            Some(last) => {
                let time = date(last.time);
                let time = time.strip_prefix("Today, ").unwrap_or(&time);
                format!("Last heard from: {}, {time}", last.program)
            }
            // Nobody knows about the time before.
            None => "No assistant has been heard from since vBlub was opened.".into(),
        }));
        ui.separator();
        show_setup(ui, model, all);
    });
    style::card(ui, |ui| {
        ui.label(style::title("What they may do with each machine"));
        ui.label(style::soft(
            "Off in the first row means off for every machine. Your choice for each machine stays \
             as it is.",
        ));
        if ui.available_width() < TABLE {
            show_blocks(ui, model, all, actions);
        } else {
            faded(ui, !all.is_on, |ui| show_table(ui, model, all, actions));
        }
        for (machine, choice) in machines(model, all) {
            let warnings = warnings(machine, &choice);
            if !warnings.is_empty() {
                ui.separator();
                ui.label(style::strong(machine.name(), 15.0));
                warnings.into_iter().for_each(|text| warn(ui, text));
            }
        }
    });
    style::card(ui, |ui| {
        ui.label(style::title("What they may do in vBlub"));
        let home = if model.preferences.allowed.home_network {
            "Other devices can then reach them."
        } else {
            "Has no effect now, because it is off for all machines under General."
        };
        let switches = [
            (
                AssistantSwitch::Create,
                "Create machines",
                "Also copies of machines that they may use. Up to 20 at a time, and only while 10 \
                 GB are free. Internet and discs only with \u{201c}Settings and discs\u{201d}.",
                all.creates,
            ),
            (
                AssistantSwitch::UseOwn,
                "Do everything with machines that they create",
                "When off, they cannot use a new machine until you allow it.",
                all.uses_own,
            ),
            (
                AssistantSwitch::OpenMachines,
                "Open machines to my home network",
                home,
                all.opens_machines,
            ),
            (
                AssistantSwitch::EmptyTrash,
                "Empty the trash",
                "Everything in it is then gone for good.",
                all.empties_trash,
            ),
        ];
        faded(ui, !all.is_on, |ui| {
            for (switch, title, help, is_on) in switches {
                ui.separator();
                if let Some(is_on) = line(ui, RichText::new(title), help, is_on) {
                    actions.push(set(switch, is_on));
                }
            }
        });
    });
    style::card(ui, |ui| show_deeds(ui, model, actions));
    show_limits(ui);
}

fn show_setup(ui: &mut Ui, model: &Model, all: &AssistantSettings) {
    let setup = match &model.assistant_setup {
        Ok(setup) => setup,
        Err(problem) => {
            ui.label(RichText::new(problem).color(style::RED));
            return;
        }
    };
    let ways = [
        (
            "Claude Code",
            "Enter this in a terminal, once:",
            Some(&setup.claude_code),
            "Copy for Claude Code",
            &setup.claude_code,
        ),
        (
            "The Claude app",
            "In its settings, under Developer, choose Edit Config. Paste this into the file; if \
             there are other programs in it already, add only the part “vblub”. Then quit the app \
             completely and open it again.",
            None,
            "Copy for the Claude app",
            &setup.claude_app,
        ),
        (
            "Others",
            "Any assistant on this computer that supports MCP can connect. It has to start this \
             program:",
            Some(&setup.program),
            "Copy for others",
            &setup.program,
        ),
    ];
    for (title, help, shown, button, copied) in ways {
        let texts = |ui: &mut Ui| {
            ui.label(title);
            ui.label(style::soft(help));
            if let Some(text) = shown {
                let text = RichText::new(text).monospace();
                ui.add(Label::new(text).selectable(true).wrap());
            }
        };
        style::line(ui, texts, |ui, ()| {
            if style::button(ui, Kind::Normal, button).clicked() {
                ui.ctx().copy_text(copied.clone());
            }
        });
    }
    if !all.is_on {
        ui.label(style::soft(
            "While the switch above is off, an assistant can connect, but everything is refused.",
        ));
    }
}

/// Those that a person can decide about, with the choice for each
fn machines<'a>(
    model: &'a Model,
    all: &'a AssistantSettings,
) -> impl Iterator<Item = (&'a Machine, AssistantChoice)> {
    model.machines().iter().filter_map(|machine| {
        machine.settings.as_ref().ok()?;
        // If its file is damaged, nothing is allowed; its own page says why.
        let own = machine.assistants.as_ref();
        Some((
            machine,
            own.map_or_else(|_| AssistantChoice::default(), |own| own.choice(all)),
        ))
    })
}

fn warnings(machine: &Machine, choice: &AssistantChoice) -> Vec<&'static str> {
    let is_used = choice.is_on && choice.abilities.contains(&Ability::Use);
    let settings = machine.settings.as_ref().ok().filter(|_| is_used);
    settings.map(assistant_warnings).unwrap_or_default()
}

/// Whether a switch can go to the other side. Less is always possible.
fn can_switch(machine: &Machine, is_on: bool) -> bool {
    let is_locked = machine.settings.as_ref().is_ok_and(|own| own.locked);
    machine.assistants.is_ok() && (is_on || !is_locked)
}

fn show_table(ui: &mut Ui, model: &Model, all: &AssistantSettings, actions: &mut Actions) {
    const NAME: f32 = 190.0;
    let gap = 8.0;
    let width = ((ui.available_width() - NAME) / 7.0 - gap).floor();
    ui.spacing_mut().item_spacing.x = gap;
    let cell = |ui: &mut Ui, width: f32, content: &mut dyn FnMut(&mut Ui)| {
        let layout = Layout::top_down(Align::Min);
        ui.allocate_ui_with_layout(vec2(width, 0.0), layout, |ui| {
            ui.set_width(width);
            content(ui);
        });
    };
    ui.horizontal_top(|ui| {
        cell(ui, NAME, &mut |ui| _ = ui.label(style::soft("Machine")));
        cell(ui, width, &mut |ui| {
            _ = ui.label(style::soft("May be used"))
        });
        for ability in Ability::ALL {
            cell(ui, width, &mut |ui| {
                _ = ui.label(style::soft(ability.label()))
            });
        }
    });
    ui.separator();
    ui.horizontal_top(|ui| {
        cell(ui, NAME, &mut |ui| {
            ui.add_space(9.0);
            ui.label(style::strong("All machines", 15.0));
        });
        cell(ui, width, &mut |_| {});
        for ability in Ability::ALL {
            let mut is_on = all.abilities.contains(&ability);
            let name = format!("All machines: {}", ability.label());
            cell(ui, width, &mut |ui| {
                if style::named_switch(ui, &mut is_on, &name) {
                    let switch = AssistantSwitch::Ability(ability);
                    actions.push(Action::SetAssistants(AssistantChange { switch, is_on }));
                }
            });
        }
    });
    for (machine, choice) in machines(model, all) {
        ui.separator();
        let set = |change| Action::SetMachineAssistants(machine.id.clone(), change);
        ui.horizontal_top(|ui| {
            cell(ui, NAME, &mut |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                show_link(ui, machine, actions);
                if let Some(system) = machine.system() {
                    ui.add(Label::new(style::soft(system)).truncate());
                }
            });
            let mut is_on = choice.is_on;
            cell(ui, width, &mut |ui| {
                ui.add_enabled_ui(can_switch(machine, is_on), |ui| {
                    let name = format!("{} may be used", machine.name());
                    if style::named_switch(ui, &mut is_on, &name) {
                        actions.push(set(MachineChange::All(is_on)));
                    }
                });
            });
            for ability in Ability::ALL {
                let mut is_on = choice.abilities.contains(&ability);
                let has_effect = choice.is_on && all.abilities.contains(&ability);
                cell(ui, width, &mut |ui| {
                    let is_possible = can_switch(machine, is_on);
                    faded(ui, !has_effect, |ui| {
                        ui.add_enabled_ui(is_possible, |ui| {
                            let name = format!("{}: {}", machine.name(), ability.label());
                            if style::named_switch(ui, &mut is_on, &name) {
                                actions.push(set(MachineChange::Ability(ability, is_on)));
                            }
                        });
                    });
                });
            }
        });
    }
}

fn show_link(ui: &mut Ui, machine: &Machine, actions: &mut Actions) {
    let link = ui.scope(|ui| {
        // Exactly above the text below it
        ui.spacing_mut().button_padding.x = 0.0;
        style::button(ui, Kind::Quiet, machine.name())
    });
    let link = link.inner;
    name_for(&link, &format!("AI assistants and {}", machine.name()));
    if link.clicked() {
        actions.push(Action::OpenAssistants(machine.id.clone()));
    }
}

/// The table for narrow windows. What is allowed for a machine is on its own page.
fn show_blocks(ui: &mut Ui, model: &Model, all: &AssistantSettings, actions: &mut Actions) {
    faded(ui, !all.is_on, |ui| {
        ui.separator();
        ui.label(style::strong("All machines", 15.0));
        for ability in Ability::ALL {
            let is_on = all.abilities.contains(&ability);
            if let Some(is_on) = line(ui, RichText::new(ability.label()), "", is_on) {
                let switch = AssistantSwitch::Ability(ability);
                actions.push(Action::SetAssistants(AssistantChange { switch, is_on }));
            }
        }
        for (machine, choice) in machines(model, all) {
            ui.separator();
            let abilities = choice.abilities.intersection(&all.abilities);
            let labels: Vec<_> = abilities.map(|ability| ability.label()).collect();
            let text = match (choice.is_on, labels.is_empty()) {
                (false, _) => "May not be used".into(),
                (true, true) => "Nothing is allowed".into(),
                (true, false) => labels.join(", "),
            };
            let mut is_on = choice.is_on;
            let texts = |ui: &mut Ui| {
                show_link(ui, machine, actions);
                ui.label(style::soft(text));
            };
            style::line(ui, texts, |ui, ()| {
                ui.add_enabled_ui(can_switch(machine, is_on), |ui| {
                    let name = format!("{} may be used", machine.name());
                    style::named_switch(ui, &mut is_on, &name);
                });
            });
            if is_on != choice.is_on {
                let change = MachineChange::All(is_on);
                actions.push(Action::SetMachineAssistants(machine.id.clone(), change));
            }
        }
    });
}

/// The side of the page of a machine
pub fn show_machine(ui: &mut Ui, model: &Model, machine: &Machine, actions: &mut Actions) {
    let (all, own) = match (&model.assistants, &machine.assistants) {
        (Ok(all), Ok(own)) => (all, own),
        (Err(problem), _) => {
            if style::banner(ui, problem, Some("Open settings")) {
                actions.push(Action::ShowProgram(ProgramTab::Assistants));
            }
            return;
        }
        (_, Err(problem)) => {
            if style::banner(ui, problem, Some("Forget these switches")) {
                let change = MachineChange::All(false);
                actions.push(Action::SetMachineAssistants(machine.id.clone(), change));
            }
            return;
        }
    };
    let set = |change| Action::SetMachineAssistants(machine.id.clone(), change);
    let choice = own.choice(all);
    if !all.is_on {
        let text = "AI assistants are off in the settings of vBlub, so nothing here has an effect \
                    yet.";
        if style::banner(ui, text, Some("Open settings")) {
            actions.push(Action::ShowProgram(ProgramTab::Assistants));
        }
    }
    // The rows below say which.
    if all.is_on && !choice.abilities.is_subset(&all.abilities) {
        let text = "Some of what is on here is off for all machines in the settings of vBlub.";
        if style::banner(ui, text, Some("Open settings")) {
            actions.push(Action::ShowProgram(ProgramTab::Assistants));
        }
    }
    style::card(ui, |ui| {
        let title = style::title(format!("AI assistants may use {}", machine.name()));
        let help = "You can change this at any time, also while the machine runs. It counts at \
                    once.";
        ui.add_enabled_ui(can_switch(machine, choice.is_on), |ui| {
            if let Some(is_on) = line(ui, title, help, choice.is_on) {
                actions.push(set(MachineChange::All(is_on)));
            }
        });
        if own.is_made_by_assistant() {
            ui.label(style::soft("An assistant made this machine."));
        }
        if machine.settings.as_ref().is_ok_and(|own| own.locked) {
            ui.label(style::soft(LOCKED));
        }
        let deeds = model.deeds.iter().flatten();
        if let Some(last) = deeds.into_iter().find(|deed| deed.machine == machine.id) {
            ui.separator();
            let time = date(last.until.unwrap_or(last.time));
            ui.label(format!("Last used: {time}"));
            ui.label(style::soft(words(last)));
        }
    });
    style::card(ui, |ui| {
        ui.label(style::title("What they may do with it"));
        ui.horizontal(|ui| {
            let only: Abilities = [Ability::See].into();
            let every: Abilities = Ability::ALL.into();
            for (text, wanted) in [("Only look", only), ("Allow everything", every)] {
                let is_less = wanted.is_subset(&choice.abilities);
                let is_possible = wanted != choice.abilities && can_switch(machine, is_less);
                ui.add_enabled_ui(is_possible, |ui| {
                    if style::button(ui, Kind::Normal, text).clicked() {
                        actions.push(set(MachineChange::Abilities(wanted)));
                    }
                });
            }
        });
        for ability in Ability::ALL {
            ui.separator();
            let is_on = choice.abilities.contains(&ability);
            let is_possible = all.abilities.contains(&ability);
            let help = match is_possible {
                true => help(ability).to_string(),
                false => "Off for all machines in the settings of vBlub.".into(),
            };
            faded(ui, !(all.is_on && choice.is_on && is_possible), |ui| {
                ui.add_enabled_ui(can_switch(machine, is_on), |ui| {
                    if let Some(is_on) = line(ui, RichText::new(ability.label()), &help, is_on) {
                        actions.push(set(MachineChange::Ability(ability, is_on)));
                    }
                });
            });
            let can = |ability| is_allowed(all, &choice, ability);
            if ability == Ability::Use && can(Ability::Use) && !can(Ability::See) {
                warn(
                    ui,
                    "Without “See the screen”, they cannot see what they do.",
                );
            }
            if ability == Ability::Use {
                warnings(machine, &choice)
                    .into_iter()
                    .for_each(|text| warn(ui, text));
                super::share::show_both(ui, model, machine, actions);
            }
        }
    });
    show_limits(ui);
}

/// Whether both switches allow it
fn is_allowed(all: &AssistantSettings, own: &AssistantChoice, ability: Ability) -> bool {
    all.abilities.contains(&ability) && own.abilities.contains(&ability)
}

/// What an entry of the list says, without its time and machine. If nothing of it was
/// done, that comes first: the names of the deeds sound as if they were.
fn words(deed: &AssistantDeed) -> String {
    let times = |count: u32| match count {
        0 | 1 => "once".into(),
        2 => "twice".into(),
        _ => format!("{count} times"),
    };
    let mut what = deed.deed.label().to_string();
    if let Some(about) = &deed.about {
        what += &format!(" “{about}”");
    }
    let program = &deed.program;
    if let Some(reason) = &deed.refused {
        return format!(
            "{program}: Refused {}: {what}. Reason: {reason}",
            times(deed.failed)
        );
    }
    let mut problems = vec![];
    if deed.failed > 0 {
        problems.push(format!("failed {}", times(deed.failed)));
    }
    if deed.unknown > 0 {
        problems.push("began, end unknown".into());
    }
    let problems = problems.join(", ");
    match (deed.done, problems.is_empty()) {
        (0, false) => format!("{program}: Not known to be done ({problems}): {what}"),
        (0 | 1, true) => format!("{program}: {what}"),
        (count, true) => format!("{program}: {what}, {}", times(count)),
        (count, false) => format!("{program}: {what}, {} ({problems})", times(count)),
    }
}

fn show_deeds(ui: &mut Ui, model: &Model, actions: &mut Actions) {
    ui.label(style::title("What they did"));
    let deeds = match &model.deeds {
        Ok(deeds) => deeds,
        Err(problem) => {
            ui.label(RichText::new(problem).color(style::RED));
            return;
        }
    };
    ui.label(style::soft(
        "Without what they typed, and without pictures. vBlub forgets entries after 90 days, and \
         the oldest ones earlier if there are very many. Assistants cannot change the list \
         through this connection, and have to wait if they add too much to it in an hour.",
    ));
    if deeds.is_empty() {
        ui.label("Nothing yet.");
        return;
    }
    let count = if model.shows_all_deeds {
        deeds.len()
    } else {
        FEW
    };
    for deed in deeds.iter().take(count) {
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.label(style::soft(date(deed.time)));
            // As it was called then
            let name = match (&*deed.name, &*deed.machine) {
                ("", "") => "vBlub",
                ("", folder) => folder,
                (name, _) => name,
            };
            ui.label(style::strong(name, 15.0));
        });
        ui.label(words(deed));
    }
    ui.separator();
    if model.sure_deeds {
        style::question(ui, "deeds", |ui| {
            ui.label("Empty the list for good? Then nobody can see any more what they did.");
            ui.horizontal(|ui| {
                if style::answer(ui, Kind::Danger, "Empty it for good") {
                    actions.push(Action::ForgetDeeds);
                }
                if style::button(ui, Kind::Normal, "Cancel").clicked() {
                    actions.push(Action::CancelQuestion);
                }
            });
        });
        return;
    }
    ui.horizontal(|ui| {
        if deeds.len() > FEW {
            let text = match model.shows_all_deeds {
                true => "Show less",
                false => "Show everything",
            };
            if style::button(ui, Kind::Normal, text).clicked() {
                actions.push(Action::ShowAllDeeds(!model.shows_all_deeds));
            }
        }
        if style::button(ui, Kind::Quiet, "Empty the list…").clicked() {
            actions.push(Action::AskForgetDeeds);
        }
    });
}

fn show_limits(ui: &mut Ui) {
    ui.label(style::strong("Good to know", 15.0));
    ui.label(LIMITS);
}

/// Whether the open page shows any of this
pub fn is_shown(model: &Model) -> bool {
    match &model.page {
        Page::Settings => model.program_tab == ProgramTab::Assistants,
        Page::Machine(_) => model.tab == Tab::Assistants,
        _ => false,
    }
}
