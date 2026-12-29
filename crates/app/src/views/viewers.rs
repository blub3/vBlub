//! Lets programs for VNC on this computer show a machine. Everything here counts at
//! once, and not with the other settings: it is in a file of its own.

use super::{Actions, elsewhere, name_for};
use crate::{
    model::{Action, Machine, Model, Status},
    style::{self, Kind},
};
use egui::{Label, RichText, Ui};
use vblub_manager::{Layout, MIN_VIEWER_PORT, ViewerSettings};

const TITLE: &str = "Screen for VNC viewers";
const HELP: &str = "Programs for VNC on this computer can show the machine and use it, while it \
     runs. Each change here counts at once and ends their connections.";
const FROM_ELSEWHERE: &str = "Only this computer can connect, because VNC encrypts nothing. From \
     another one, come through SSH, which this computer has to allow. Type this there, with your \
     name here and the name of this computer. Then the address above works there, too.";

/// Why no viewer can reach the machine, however it runs
fn why_nobody(machine: &Machine) -> Option<String> {
    if machine.unsure.is_some() {
        return Some("Nobody can connect while vBlub cannot tell which machines are yours.".into());
    }
    machine.elsewhere.as_ref().map(|_| {
        format!(
            "Nobody can connect until you accept this machine with \"{}\" at the top of this \
             page, and then start it. Viewers get a new password.",
            elsewhere::YES
        )
    })
}

/// Copies a text that the button cannot show
fn copy_button(ui: &mut Ui, what: &str, text: &str) {
    let response = style::button(ui, Kind::Normal, "Copy");
    name_for(&response, &format!("Copy the {what}"));
    if response.clicked() {
        ui.ctx().copy_text(text.into());
    }
}

/// Something that people copy or type
fn code(ui: &mut Ui, text: &str) {
    ui.add(
        Label::new(RichText::new(text).monospace())
            .selectable(true)
            .wrap(),
    );
}

pub fn show(ui: &mut Ui, model: &mut Model, machine: &Machine, actions: &mut Actions) {
    let is_locked = machine.settings.as_ref().is_ok_and(|own| own.locked);
    let known = machine.viewers.as_ref();
    let mut is_on = known.is_ok_and(|viewers| viewers.is_on);
    let titles = |ui: &mut Ui| {
        let id = ui.label(style::title(TITLE)).id;
        ui.label(style::soft(HELP));
        id
    };
    let set = |new: ViewerSettings| Action::SetViewers(machine.id.clone(), new);
    let viewers = match known {
        Ok(viewers) => viewers.clone(),
        Err(problem) => {
            titles(ui);
            ui.label(RichText::new(problem).color(style::RED));
            if style::button(ui, Kind::Normal, "Forget port and password").clicked() {
                actions.push(set(ViewerSettings {
                    is_on: false,
                    port: MIN_VIEWER_PORT,
                    only_looks: false,
                    layout: Layout::default(),
                }));
            }
            return;
        }
    };
    let was_on = is_on;
    style::line(ui, titles, |ui, label| {
        // Switching it off always works.
        ui.add_enabled_ui(is_on || !is_locked, |ui| {
            style::switch(ui, &mut is_on, label);
        });
    });
    if is_on != was_on {
        actions.push(set(ViewerSettings {
            is_on,
            ..viewers.clone()
        }));
    }
    if !was_on {
        return;
    }

    ui.separator();
    // An address and a password that do not work would only mislead.
    if let Some(why) = why_nobody(machine) {
        let texts = |ui: &mut Ui| {
            ui.label("Address");
            ui.label(style::soft(why));
        };
        style::line(ui, texts, |_, ()| ());
        return;
    }
    let port = viewers.port;
    let address = format!("vnc://127.0.0.1:{port}");
    let texts = |ui: &mut Ui| {
        ui.label("Address");
        code(ui, &address);
        if !matches!(machine.status, Status::Running | Status::Paused) {
            ui.label(style::soft("Nobody can connect until the machine runs."));
        }
    };
    style::line(ui, texts, |ui, ()| copy_button(ui, "address", &address));

    ui.separator();
    show_password(ui, model, machine, &viewers, is_locked, actions);

    ui.add_enabled_ui(!is_locked, |ui| {
        ui.separator();
        show_port(ui, model, machine, &viewers, actions);

        ui.separator();
        let mut only_looks = viewers.only_looks;
        let texts = |ui: &mut Ui| {
            ui.label("What they may do");
            ui.label(style::soft(if viewers.only_looks {
                "They see the machine, but cannot type or use the pointer."
            } else {
                "They can use the machine like you."
            }));
        };
        style::line(ui, texts, |ui, ()| {
            let options = [(false, "Use the machine"), (true, "Only look")];
            style::choice(ui, &mut only_looks, &options);
        });
        let mut layout = viewers.layout;
        if !viewers.only_looks {
            ui.separator();
            let texts = |ui: &mut Ui| {
                ui.label("Keyboard of the system");
                ui.label(style::soft("As it is set up in the machine"));
            };
            style::line(ui, texts, |ui, ()| {
                let options = [Layout::Us, Layout::German].map(|one| (one, one.name()));
                style::choice(ui, &mut layout, &options);
            });
        }
        if (only_looks, layout) != (viewers.only_looks, viewers.layout) {
            actions.push(set(ViewerSettings {
                only_looks,
                layout,
                ..viewers.clone()
            }));
        }
    });

    ui.separator();
    let command = format!("ssh -N -L {port}:127.0.0.1:{port} NAME@COMPUTER");
    let texts = |ui: &mut Ui| {
        ui.label("From another computer");
        ui.label(style::soft(FROM_ELSEWHERE));
        code(ui, &command);
    };
    style::line(ui, texts, |ui, ()| copy_button(ui, "command", &command));
}

fn show_password(
    ui: &mut Ui,
    model: &mut Model,
    machine: &Machine,
    viewers: &ViewerSettings,
    is_locked: bool,
    actions: &mut Actions,
) {
    let id = &machine.id;
    let shown = model.shown_password(id).map(String::from);
    let texts = |ui: &mut Ui| {
        ui.label("Password");
        match &shown {
            Some(password) => code(ui, password),
            None => _ = ui.label(style::soft("Hidden")),
        }
        ui.label(style::soft(if viewers.only_looks {
            "Whoever has it can see the machine."
        } else {
            "Whoever has it can use the machine like you."
        }));
    };
    style::line(ui, texts, |ui, ()| {
        if let Some(password) = &shown {
            copy_button(ui, "password", password);
            if style::button(ui, Kind::Normal, "Hide password").clicked() {
                actions.push(Action::HidePassword);
            }
        } else if style::button(ui, Kind::Normal, "Show password").clicked() {
            actions.push(Action::ShowPassword(id.clone()));
        }
        ui.add_enabled_ui(!is_locked, |ui| {
            if style::button(ui, Kind::Normal, "New password").clicked() {
                actions.push(Action::RenewPassword(id.clone()));
            }
        });
    });
}

fn show_port(
    ui: &mut Ui,
    model: &mut Model,
    machine: &Machine,
    viewers: &ViewerSettings,
    actions: &mut Actions,
) {
    let id = &machine.id;
    let mut text = match &model.viewer_port {
        Some((of, text)) if of == id => text.clone(),
        _ => viewers.port.to_string(),
    };
    let new = text.trim().parse().ok();
    let new: Option<u16> = new.filter(|port| *port >= MIN_VIEWER_PORT);
    let texts = |ui: &mut Ui| {
        ui.label("Port of this computer");
        let help = format!(
            "{MIN_VIEWER_PORT} to {}. One that no other program uses",
            u16::MAX
        );
        ui.label(style::soft(help));
    };
    style::line(ui, texts, |ui, ()| {
        style::port_field(ui, &mut text, "Port for viewers");
        ui.add_enabled_ui(new.is_some_and(|port| port != viewers.port), |ui| {
            if style::button(ui, Kind::Normal, "Change port").clicked()
                && let Some(port) = new
            {
                actions.push(Action::SetViewers(
                    id.clone(),
                    ViewerSettings {
                        port,
                        ..viewers.clone()
                    },
                ));
            }
        });
    });
    model.viewer_port =
        Some((id.clone(), text)).filter(|(_, text)| *text != viewers.port.to_string());
}
