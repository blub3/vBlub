//! The folder of this computer that a machine can read, and how to open it there

use super::Actions;
use crate::{
    model::{
        Action, Draft, Editable, FileFor, LastVersions, Machine, Model, Power, ShareQuestion,
        Status,
    },
    style::{self, Kind},
};
use egui::{Frame, Margin, RichText, Ui};
use vblub_manager::{
    MAX_OLD_VERSIONS, OnlyHere, Settings, ShareState, ShareWriting, System, date, in_words, size,
};

const TITLE: &str = "Shared folder";
pub const HELP: &str =
    "Give files from this computer to the machine. Nothing has to be installed in it.";
const NEEDS: &str = "It needs the connection “Isolated”, “Internet” or “This computer”.";
/// Beside the connection, because that is what somebody has just changed
pub const LOST: &str = "The machine cannot use its shared folder with this connection. Saving \
     takes the folder away from it. The folder itself stays as it is.";

struct Step {
    title: &'static str,
    text: &'static str,
    /// Somebody has to type the text.
    is_typed: bool,
}

const fn step(title: &'static str, text: &'static str) -> Step {
    Step {
        title,
        text,
        is_typed: false,
    }
}

const fn typed(text: &'static str) -> Step {
    Step {
        title: "Type this address:",
        text,
        is_typed: true,
    }
}

const MAC_OS_X: [Step; 4] = [
    step("Go, Connect to Server…", "In the menu of the Finder"),
    typed("afp://10.0.2.4"),
    step("Click Guest, then Connect", "No password is needed"),
    step("Choose the folder", "It opens in a window"),
];

/// Mac OS X only uses a card that is set up, and it knows it by its address. If there is an
/// old one, that one is selected at first. See also [`super::new::NEW_CARD_HELP`].
const NOT_SET_UP: &str = "“Connection failed”? Open System Preferences and click Network. Select \
     the card with “No IP Address”, change something, change it back, then click Apply.";

const MAC_OS_9: [Step; 4] = [
    step("Open the Chooser", "In the Apple menu"),
    step(
        "AppleShare, Server IP Address…",
        "In the window of the Chooser",
    ),
    typed("10.0.2.4"),
    step(
        "Click Guest, then Connect",
        "Then choose the folder. No password is needed",
    ),
];

pub fn show(
    ui: &mut Ui,
    model: &mut Model,
    machine: &Machine,
    draft: &mut Draft,
    saved: &Settings,
    actions: &mut Actions,
) {
    let can_change = machine.editable() == Editable::All;
    let can_share = draft.network.can_share();
    let mut is_on = can_share && draft.shares;
    let title = |ui: &mut Ui| {
        let id = ui.label(style::title(TITLE)).id;
        ui.label(style::soft(HELP));
        if !can_share {
            ui.label(NEEDS);
        }
        id
    };
    style::line(ui, title, |ui, label| {
        ui.add_enabled_ui(can_change && can_share, |ui| {
            if style::switch(ui, &mut is_on, label) {
                draft.shares = is_on;
                if draft.shared_folder.is_empty() {
                    let proposed = model.proposed_share.clone();
                    draft.shared_folder = proposed.unwrap_or_default();
                }
            }
        });
    });
    if !is_on {
        return;
    }

    ui.separator();
    let folder = |ui: &mut Ui| {
        ui.label("Folder on this computer");
        let path = match draft.shared_folder.as_str() {
            "" => "Choose one first.",
            path => path,
        };
        ui.label(style::soft(path).monospace());
        let may_write =
            model.untried_writing.is_none() && machine.share.writing == Some(ShareWriting::On);
        ui.label(style::soft(if may_write {
            "The machine sees everything in this folder, and nothing outside of it."
        } else {
            "The machine sees everything in this folder, and nothing outside of it. It can only \
             read and copy the files, not change them."
        }));
    };
    style::line(ui, folder, |ui, ()| {
        ui.horizontal(|ui| {
            // Before it is saved, it may not be there.
            let is_saved = saved.shared_folder.as_ref() == Some(&draft.shared_folder);
            ui.add_enabled_ui(is_saved && machine.is_theirs(), |ui| {
                let response = style::button(ui, Kind::Normal, "Open");
                super::name_for(&response, "Open the shared folder");
                if response.clicked() {
                    actions.push(Action::OpenFolder(draft.shared_folder.clone()));
                }
            });
            ui.add_enabled_ui(can_change, |ui| {
                let response = style::button(ui, Kind::Normal, "Change…");
                super::name_for(&response, "Change the shared folder");
                if response.clicked() {
                    actions.push(Action::ChooseFile(FileFor::Shared));
                }
            });
        });
    });
    ui.label(style::soft(
        "It cannot open files of 2 GB and more, and folders with more than 10,000 things look \
         closed. Names with more than 31 characters are shortened there. Not shown are hidden \
         files, links, and files that are only in a cloud, such as iCloud. Snapshots of the \
         machine do not keep these files.",
    ));

    // Before it is saved, there is nothing to say yes to.
    let is_saved = saved.shared_folder.as_ref() == Some(&draft.shared_folder);
    let saved = is_saved.then_some(saved);
    if machine.is_theirs() {
        show_writing(ui, model, machine, saved, can_change, actions);
    } else {
        // Nothing here may look for the folder.
        ui.separator();
        ui.label(style::soft(
            "Whether the machine may change files here is a question for later: it does not get \
             the folder until you have said that the machine is yours.",
        ));
    }

    ui.separator();
    let chosen = model
        .share_steps
        .as_ref()
        .filter(|(id, _)| *id == machine.id);
    let mut is_mac_os_9 = chosen.map_or(draft.system == System::MacOs9, |(_, is_it)| *is_it);
    let help = if is_mac_os_9 {
        "It then appears on the desktop, like a disk."
    } else {
        "It is then in the sidebar of every window, under Shared."
    };
    let texts = |ui: &mut Ui| {
        ui.label("How to open it in the machine");
        ui.label(style::soft(help));
    };
    let before = is_mac_os_9;
    style::line(ui, texts, |ui, ()| {
        let systems = [(false, "Mac OS X"), (true, "Classic Mac OS")];
        style::choice(ui, &mut is_mac_os_9, &systems);
    });
    if is_mac_os_9 != before {
        model.share_steps = Some((machine.id.clone(), is_mac_os_9));
    }
    let steps = if is_mac_os_9 { MAC_OS_9 } else { MAC_OS_X };
    let steps: Vec<_> = (1..).zip(steps).collect();
    ui.scope(|ui| {
        style::grid(ui, 190.0, 12.0, &steps, |ui, width, (number, step)| {
            show_step(ui, width, *number, step);
        });
    });
    if !is_mac_os_9 {
        ui.label(style::soft(NOT_SET_UP));
    }
    ui.separator();
    ui.label(style::soft(format!(
        "Works without the internet, and nobody else in your home can reach it. {NEEDS}"
    )));
}

/// Whether the machine may change the files, what came of that, and the old versions.
/// `saved` is missing while another folder is chosen and not saved.
fn show_writing(
    ui: &mut Ui,
    model: &Model,
    machine: &Machine,
    saved: Option<&Settings>,
    can_change: bool,
    actions: &mut Actions,
) {
    let share = &machine.share;
    let folder = saved.and_then(|saved| saved.shared_folder.as_ref());
    let writing = folder.and(share.writing).unwrap_or(ShareWriting::Off);
    let asks = |question| {
        let asked = model.share_question.as_ref();
        asked.is_some_and(|(id, asked)| *id == machine.id && *asked == question)
    };
    // One that is saved goes on as it was, and its programs have files open.
    let can_allow = can_change && machine.status == Status::Off && folder.is_some();
    ui.separator();
    let texts = |ui: &mut Ui| {
        let id = ui.label("The machine may change files here").id;
        ui.label(style::soft(if folder.is_none() {
            "Save the settings first."
        } else if machine.status == Status::Off {
            "Old versions of the files are kept."
        } else {
            "Shut the machine down to allow it. Switching it off always works."
        }));
        id
    };
    // No switch, also if somebody has said yes on another system
    if let Some(reason) = model.untried_writing {
        ui.label("The machine can only read the files here");
        ui.label(style::soft(format!("{reason}.")));
    } else {
        style::line(ui, texts, |ui, label| {
            let mut is_on = matches!(writing, ShareWriting::On | ShareWriting::AssistantToo);
            ui.add_enabled_ui(is_on || can_allow, |ui| {
                if style::switch(ui, &mut is_on, label) {
                    actions.push(if is_on {
                        let folder = folder.cloned().unwrap_or_default();
                        Action::AskShare(machine.id.clone(), ShareQuestion::Write(folder))
                    } else {
                        Action::ForbidShareWriting(machine.id.clone())
                    });
                }
            });
        });
    }
    let Some(folder) = folder else {
        return;
    };
    if model.untried_writing.is_some() {
        // The program has nothing else to say about it.
    } else if asks(ShareQuestion::Write(folder.clone())) {
        style::question(ui, ("writing", &machine.id), |ui| {
            ask_for_writing(ui, model, machine, folder, actions);
        });
    } else {
        show_state(ui, model, machine, folder, writing, can_allow, actions);
    }
    show_notices(ui, machine, actions);
    show_kept(
        ui,
        model,
        machine,
        folder,
        asks(ShareQuestion::Empty(folder.clone())),
        actions,
    );
}

/// Beside the switch for mouse and keyboard, if that came after the one for writing
pub fn show_both(ui: &mut Ui, model: &Model, machine: &Machine, actions: &mut Actions) {
    let settings = machine.settings.as_ref().ok();
    let folder = settings.and_then(|settings| settings.shared_folder.as_ref());
    let is_open = machine.share.writing == Some(ShareWriting::AssistantToo);
    let Some(folder) = folder.filter(|_| model.untried_writing.is_none() && is_open) else {
        return;
    };
    let question = (machine.id.clone(), ShareQuestion::Write(folder.clone()));
    if model.share_question.as_ref() == Some(&question) {
        style::question(ui, ("writing", &machine.id), |ui| {
            ask_for_writing(ui, model, machine, folder, actions);
        });
        return;
    }
    super::warn(
        ui,
        "You also allowed this machine to change the files in its shared folder. Both together \
         need a yes of their own. Until then, it can only read them.",
    );
    if style::button(ui, Kind::Normal, "Allow both…").clicked() {
        actions.push(Action::AskShare(question.0, question.1));
    }
}

fn show_points(ui: &mut Ui, title: &str, points: &[&str]) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        ui.label(title);
        for point in points {
            ui.horizontal_top(|ui| {
                ui.label(style::soft("•"));
                // So that a second line begins below the first word
                ui.vertical(|ui| ui.label(style::soft(*point)));
            });
        }
    });
}

fn ask_for_writing(
    ui: &mut Ui,
    model: &Model,
    machine: &Machine,
    folder: &str,
    actions: &mut Actions,
) {
    let name = std::path::Path::new(folder).file_name();
    let name = name.unwrap_or_default().to_string_lossy();
    super::warn(
        ui,
        &format!(
            "Mac OS can then change and delete everything in “{name}”, also in the folders in it. \
             Old versions are kept, but they are no backup: they are in the same folder.",
        ),
    );
    if machine.share.has_assistant {
        super::warn(
            ui,
            "An assistant can control this machine, so it can do all of that, too.",
        );
    }
    let who = match model.others_that_write(machine)[..] {
        [] => None,
        [one] => Some(one.to_string()),
        [one, two] => Some(format!("{one} and {two}")),
        ref more => Some(format!("{} other machines", more.len())),
    };
    if let Some(who) = who {
        super::warn(ui, &format!("{who} may change files here, too."));
    }
    let most = size(MAX_OLD_VERSIONS);
    let full =
        format!("Once there are {most} of old versions, the machine cannot change anything more.");
    let folder_is = [
        "was made for this, without projects or programs",
        "no cloud service copies: it would copy changes and deletions, too",
        "does not become a Git repository later: the machine could have put settings there",
    ];
    let to_know = [
        "Open a file that the machine put there only if you trust what runs in it.",
        &full,
        "Your yes counts from the next start on.",
    ];
    show_points(ui, "Use a folder that …", &folder_is);
    show_points(ui, "Good to know", &to_know);
    ui.horizontal(|ui| {
        if style::first_answer(ui, Kind::Normal, "Keep it read-only") {
            actions.push(Action::CancelQuestion);
        }
        let allow = match machine.share.has_assistant {
            true => "Allow it with the assistant",
            false => "Allow",
        };
        if style::answer(ui, Kind::Danger, allow) {
            actions.push(Action::AllowShareWriting {
                id: machine.id.clone(),
                folder: folder.into(),
                with_assistant: machine.share.has_assistant,
            });
        }
    });
}

/// Before the last versions of some files get lost
pub fn ask_for_versions(ui: &Ui, model: &Model, question: &LastVersions, actions: &mut Actions) {
    let id = &question.machine;
    let machine = model.machine(id);
    let name = machine.map_or(&**id, Machine::name);
    let files = in_words(&question.files);
    // Several files, each with one version
    let several = question.files.len() > 1;
    let (version, are, them, they, come) = match several {
        false => ("version", "is", "it", "it", "it comes"),
        true => ("versions", "are", "them", "they", "they come"),
    };
    let is_off = model.holding.contains_key(id);
    let (keep, lose, text) = match question.power {
        power if question.is_unknown => {
            let help = match power {
                _ if is_off => "If you wait, vBlub asks it again.",
                Power::Suspend => "It cannot be suspended like this. Wait a little and try again.",
                _ => "Wait a little and try again.",
            };
            let text = format!(
                "{name} does not answer. It may be changing files in the shared folder, and \
                 could have the only copy of a version of yours. {help}"
            );
            let lose = match question.closes {
                true => "Switch it off and close",
                false => "Switch it off anyway",
            };
            let keep = if is_off { "Keep trying" } else { "Leave it on" };
            (keep, lose.to_string(), text)
        }
        Power::Delete => {
            let place = machine.and_then(|machine| machine.share.rescued.as_ref());
            let place = place.map_or(String::new(), |(place, _)| place.display().to_string());
            let text = format!(
                "Your {version} {are} only in the folder of {name}: {place}. If you need {them}, \
                 take {them} out first. With the machine, {they} would go to the trash."
            );
            let lose = if several { "Delete all" } else { "Delete both" };
            ("Keep the machine", lose.to_string(), text)
        }
        power => {
            let (state, help) = match question.are_returning {
                true => (
                    format!("{they} {are} still being written back"),
                    format!("Wait a little, and {come} back without your help."),
                ),
                false => (
                    format!("{they} could not be written back"),
                    format!("Make room on the disk, and {come} back without your help."),
                ),
            };
            let text = format!(
                "{name} saved over your {version}, and {state}. Only the process of the machine \
                 has {them} now. If that ends, your {version} {are} gone for good. {help}"
            );
            let end = match power {
                Power::Suspend if question.closes => "close",
                Power::Suspend => "suspend",
                _ => "switch off",
            };
            let lose = format!("Lose {them} and {end}");
            let keep = if is_off { "Keep trying" } else { "Leave it on" };
            (keep, lose, text)
        }
    };
    let frame = Frame::new()
        .fill(style::CARD)
        .corner_radius(12)
        .inner_margin(20);
    egui::Modal::new(egui::Id::unique("last versions"))
        .frame(frame)
        .show(ui.ctx(), |ui| {
            ui.set_width(420.0);
            let title = match question.is_unknown {
                true => "vBlub does not know whether a file of yours is safe".to_string(),
                false => format!("Lose your {version} of {files}?"),
            };
            ui.label(style::title(title));
            ui.label(text);
            ui.horizontal(|ui| {
                if style::first_answer(ui, Kind::Main, keep) {
                    actions.push(Action::KeepVersions(id.clone()));
                }
                if style::answer(ui, Kind::Danger, &lose) {
                    actions.push(Action::LoseVersions(id.clone()));
                }
            });
        });
}

/// For a machine that is off, but whose process does not end yet
pub fn show_holding(ui: &mut Ui, model: &Model, machine: &Machine, actions: &mut Actions) {
    let Some(OnlyHere {
        files,
        are_returning,
        is_unknown,
    }) = model.holding.get(&machine.id)
    else {
        return;
    };
    let (are, version, come) = match files.len() {
        0 | 1 => ("is", "version", "it comes"),
        _ => ("are", "versions", "they come"),
    };
    let help = match are_returning {
        true => format!("Wait a little, and {come} back."),
        false => format!("Make room on the disk, and {come} back."),
    };
    let known = format!(
        "The machine is off, but its process stays: only there {are} your {version} of {}. {help}",
        in_words(files)
    );
    let text = match is_unknown {
        true => {
            "The machine is off, but its process does not answer, and could have the only copy of \
             a version of yours. vBlub keeps asking it."
        }
        false => &known,
    };
    if style::banner(ui, text, Some("End it…")) {
        actions.push(Action::AskForVersions(machine.id.clone()));
    }
}

/// What is different from the switch
fn show_state(
    ui: &mut Ui,
    model: &Model,
    machine: &Machine,
    folder: &str,
    writing: ShareWriting,
    can_allow: bool,
    actions: &mut Actions,
) {
    match (model.share_states.get(&machine.id), writing.problem()) {
        (Some(ShareState::StillWrites(problem)), _) => super::warn(
            ui,
            &format!("It may still change files, because ending that failed: {problem}"),
        ),
        (Some(ShareState::Refused(why)), _) => {
            super::warn(ui, &format!("It can only read the files now: {why}."));
        }
        (_, Some(why)) => super::warn(ui, &format!("It can only read the files: {why}.")),
        (Some(ShareState::ReadOnly), None) if writing == ShareWriting::On => {
            ui.label(style::soft(
                "It counts from the next start of the machine on.",
            ));
        }
        _ => {}
    }
    if writing == ShareWriting::AssistantToo && can_allow {
        let response = style::button(ui, Kind::Normal, "Allow both…");
        if response.clicked() {
            actions.push(Action::AskShare(
                machine.id.clone(),
                ShareQuestion::Write(folder.into()),
            ));
        }
    }
}

fn show_notices(ui: &mut Ui, machine: &Machine, actions: &mut Actions) {
    let notices = &machine.share.notices;
    if notices.is_empty() {
        return;
    }
    ui.separator();
    let title = |ui: &mut Ui| ui.label("What happened to your files");
    style::line(ui, title, |ui, _| {
        if style::button(ui, Kind::Normal, "I have seen them").clicked() {
            let seen = notices.clone();
            actions.push(Action::SeenShareNotices(machine.id.clone(), seen));
        }
    });
    for notice in notices.iter().rev() {
        let day = date(notice.time);
        ui.label(style::soft(format!("{day}: {}", notice.text)));
    }
}

/// The old versions, also after somebody has switched writing off
fn show_kept(
    ui: &mut Ui,
    model: &Model,
    machine: &Machine,
    folder: &str,
    asks: bool,
    actions: &mut Actions,
) {
    let known = model.kept_files.as_ref().filter(|(of, _)| of == folder);
    let Some((_, kept)) = known else {
        actions.push(Action::CountKept(folder.into()));
        return;
    };
    let kept = match kept {
        None => return,
        Some(Err(problem)) => {
            ui.label(style::soft(format!("Old versions: {problem}")));
            return;
        }
        Some(Ok(kept)) if kept.files == 0 => return,
        Some(Ok(kept)) => kept,
    };
    let count = match kept.files {
        1 => "1 file".to_string(),
        count => format!("{count} files"),
    };
    ui.separator();
    let texts = |ui: &mut Ui| {
        ui.label(format!(
            "Old versions: {count}, {} of {}",
            size(kept.bytes),
            size(MAX_OLD_VERSIONS)
        ));
        ui.label(style::soft(
            "They are in the hidden folder .vblub-kept. Names with “(from”, the machine and a \
             number are what the machine was writing. Backups and cloud services copy them, too.",
        ));
    };
    style::line(ui, texts, |ui, ()| {
        ui.horizontal(|ui| {
            let response = style::button(ui, Kind::Normal, "Open");
            super::name_for(&response, "Open the old versions");
            if response.clicked() {
                let kept = std::path::Path::new(folder).join(".vblub-kept");
                actions.push(Action::OpenFolder(kept.display().to_string()));
            }
            ui.add_enabled_ui(machine.status == Status::Off && !asks, |ui| {
                let response = style::button(ui, Kind::Danger, "Empty…");
                super::name_for(&response, "Empty the old versions…");
                if response.clicked() {
                    actions.push(Action::AskShare(
                        machine.id.clone(),
                        ShareQuestion::Empty(folder.into()),
                    ));
                }
            });
        });
    });
    if asks {
        style::question(ui, ("old versions", &machine.id), |ui| {
            super::warn(
                ui,
                &format!(
                    "This removes {count} for good: how your files were before the machine changed or \
                 deleted them. Nothing brings them back."
                ),
            );
            ui.horizontal(|ui| {
                if style::first_answer(ui, Kind::Normal, "Keep them") {
                    actions.push(Action::CancelQuestion);
                }
                if style::answer(ui, Kind::Danger, "Remove for good") {
                    actions.push(Action::EmptyKept(machine.id.clone(), folder.into()));
                }
            });
        });
    }
}

fn show_step(ui: &mut Ui, width: f32, number: u32, step: &Step) {
    let margin = Margin::symmetric(16, 14);
    let frame = Frame::new().fill(style::PAGE).corner_radius(10);
    frame.inner_margin(margin).show(ui, |ui| {
        ui.set_width(width - margin.sum().x);
        // Those in a row are equally high, also if the texts of one need more lines.
        ui.set_min_height(if width < 210.0 { 103.0 } else { 88.0 });
        ui.spacing_mut().item_spacing.y = 4.0;
        ui.label(style::strong(number.to_string(), 15.0).color(style::BLUE));
        ui.label(style::strong(step.title, 15.0));
        let text = if step.is_typed {
            // To copy it, for example with "Type clipboard"
            RichText::new(step.text).monospace()
        } else {
            style::soft(step.text)
        };
        ui.add(egui::Label::new(text).selectable(step.is_typed));
    });
}
