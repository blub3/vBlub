//! What a machine is connected to, and who reaches whom then

use super::share;
use crate::{
    model::{Draft, Model},
    style::{self, Kind},
};
use egui::{Grid, RichText, StrokeKind, Ui, Vec2};
use vblub_manager::{DEFAULT_NETWORK, MAX_FORWARDS, Network, Quality, REACH_WARNING};

const KINDS: [(Network, &str, &str); 5] = [
    (Network::None, "None", "The cable is pulled out."),
    (
        Network::Isolated,
        "Isolated",
        "It gets an address, but reaches nothing.",
    ),
    (Network::Nat, "Internet", "Like a Mac behind a router."),
    (
        Network::Between,
        "Machines",
        "Only other machines of vBlub.",
    ),
    (
        Network::Host,
        "This computer",
        "Only the ports of it that you list.",
    ),
];

pub fn show_connection(ui: &mut Ui, draft: &mut Draft, help: &str, may_open: bool) {
    ui.label(style::soft("What is the machine connected to?"));
    let before = draft.network;
    ui.scope(|ui| {
        let gap = 10.0;
        style::grid(ui, 270.0, gap, &KINDS, |ui, width, &(kind, label, text)| {
            let is_chosen = draft.network == kind;
            let tile = style::tile(ui, width, is_chosen, label, text);
            if !is_chosen {
                // Its colour is that of the card.
                let edge = (1.0, style::EDGE);
                let painter = ui.painter();
                painter.rect_stroke(tile.rect, 12, edge, StrokeKind::Inside);
            }
            if tile.clicked() {
                draft.network = kind;
            }
        });
    });
    let is_new = draft.network == Network::Between && before != Network::Between;
    if is_new && draft.shared_network.is_empty() {
        draft.shared_network = DEFAULT_NETWORK.into();
    }
    if draft.shares && !draft.network.can_share() {
        ui.label(RichText::new(share::LOST).color(style::AMBER));
    }
    ui.add_space(4.0);
    show_directions(ui, draft, may_open);
    ui.label(style::soft(help));
}

const PLACES: [&str; 4] = [
    "Internet",
    "Home network",
    "This computer",
    "Other machines",
];

/// What the machine reaches at these places, and by what they reach the machine.
/// None for nothing at all.
fn directions(draft: &Draft, may_open: bool) -> [[Option<&'static str>; 4]; 2] {
    let network = draft.network;
    let is_between = (network == Network::Between).then_some("Yes");
    let shares = draft.shares && network.can_share();
    let here = match (network == Network::Host && !draft.reach.is_empty(), shares) {
        (true, true) => Some("Listed ports, shared folder"),
        (true, false) => Some("Listed ports"),
        (false, true) => Some("Shared folder"),
        (false, false) => None,
    };
    let internet = (network == Network::Nat).then_some("Yes");
    let ports = "Forwarded ports";
    let forwards = network.can_forward() && !draft.forwards.is_empty();
    let is_open = forwards && network == Network::Nat && draft.is_open && may_open;
    [
        [internet, None, here, is_between],
        [
            None,
            is_open.then_some(ports),
            forwards.then_some(ports),
            is_between,
        ],
    ]
}

fn show_directions(ui: &mut Ui, draft: &Draft, may_open: bool) {
    let names = ["The machine reaches", "These reach the machine"];
    let rows = names.into_iter().zip(directions(draft, may_open));
    let answer = |answer: Option<&str>| match answer {
        Some(text) => style::strong(text, 14.0).color(style::GREEN),
        None => style::soft("No"),
    };
    ui.separator();
    if ui.available_width() < 700.0 {
        // The table would be too wide.
        for (n, (name, answers)) in rows.enumerate() {
            ui.label(style::strong(name, 14.0));
            Grid::new(("directions", n))
                .spacing(Vec2::new(20.0, 4.0))
                .show(ui, |ui| {
                    for (place, text) in PLACES.into_iter().zip(answers) {
                        ui.label(style::soft(place));
                        ui.label(answer(text));
                        ui.end_row();
                    }
                });
        }
    } else {
        let width = ui.available_width() / 5.0 - 12.0;
        Grid::new("directions")
            .min_col_width(width)
            .max_col_width(width)
            .spacing(Vec2::new(12.0, 10.0))
            .show(ui, |ui| {
                ui.label(style::soft("Who reaches whom"));
                for place in PLACES {
                    ui.label(style::soft(place));
                }
                ui.end_row();
                for (name, answers) in rows {
                    ui.label(style::strong(name, 14.0));
                    for text in answers {
                        ui.label(answer(text));
                    }
                    ui.end_row();
                }
            });
    }
    ui.separator();
}

/// The ports of this computer that the machine reaches
pub fn show_reach(ui: &mut Ui, draft: &mut Draft) {
    // As with the forwarded ports
    ui.spacing_mut().interact_size.y = 40.0;
    let mut unwanted = None;
    for (n, [machine, here]) in draft.reach.iter_mut().enumerate() {
        let number = n + 1;
        ui.horizontal(|ui| {
            ui.label("localhost:");
            // Usually both are the same.
            let are_same = machine == here;
            style::port_field(ui, here, &format!("Port to reach {number}"));
            if are_same && machine != here {
                machine.clone_from(here);
            }
            ui.label("as port");
            style::port_field(ui, machine, &format!("Port for the machine {number}"));
            if style::button(ui, Kind::Quiet, "Remove").clicked() {
                unwanted = Some(n);
            }
        });
    }
    if let Some(n) = unwanted {
        draft.reach.remove(n);
    }
    let has_room = draft.reach.len() < MAX_FORWARDS;
    if has_room && style::button(ui, Kind::Normal, "Add port to reach").clicked() {
        draft.reach.push(Default::default());
    }
    if let Some([machine, _]) = draft.reach.first() {
        let router = draft.router();
        let text = format!("In the machine, use the address {router}, for example {router}:");
        let port = if machine.trim().is_empty() {
            "8080"
        } else {
            machine.trim()
        };
        ui.label(style::soft(format!("{text}{port}.")));
        ui.label(RichText::new(REACH_WARNING).color(style::AMBER));
    }
}

pub fn show_addresses(ui: &mut Ui, model: &Model, draft: &mut Draft) {
    let options = [(false, "Automatic"), (true, "My own")];
    style::choice(ui, &mut draft.has_addresses, &options);
    if !draft.has_addresses {
        return;
    }
    let field = |ui: &mut Ui, name: &str, help: &str, value: &mut String| {
        ui.spacing_mut().item_spacing.y = 4.0;
        let label = ui.label(name).id;
        style::text_field(ui, value, label);
        if !help.is_empty() {
            ui.label(style::soft(help));
        }
        ui.add_space(4.0);
    };
    field(
        ui,
        "Address of the machine",
        "A private one, like 192.168.50.20. The first three numbers are its network.",
        &mut draft.address,
    );
    let help = "Empty: the address of the network that ends with .1";
    field(ui, "Router", help, &mut draft.router);
    let help = "Empty: the router. Up to three, with spaces between them.";
    field(ui, "Name servers", help, &mut draft.name_servers);
    if draft.network == Network::Nat
        && let Ok(Some(own)) = draft.addresses()
        && let Ok(own) = own.check()
        && let Some(near) = model.home.iter().find(|near| own.overlaps(near.network))
    {
        ui.label(style::soft(format!(
            "This computer is in a network with the same addresses now, by {}. The machine still \
             does not reach that one.",
            near.name
        )));
    }
}

pub fn quality_choice(ui: &mut Ui, quality: &mut Quality) {
    let kinds = [
        (Quality::Full, "Full speed"),
        (Quality::Dsl, "DSL"),
        (Quality::Isdn, "ISDN"),
        (Quality::Modem, "Modem"),
        (Quality::BadWifi, "Bad Wi-Fi"),
    ];
    style::choice(ui, quality, &kinds);
}

pub fn quality_help(quality: Quality) -> &'static str {
    match quality {
        Quality::Full => "As fast as this computer allows",
        Quality::Dsl => {
            "1500 kbit/s to the machine and 256 from it. The shared folder and forwarded ports are \
             as slow."
        }
        Quality::Isdn => {
            "64 kbit/s to the machine and from it. The shared folder and forwarded ports are as \
             slow."
        }
        Quality::Modem => {
            "48 kbit/s to the machine and 33.6 from it. The shared folder and forwarded ports are \
             as slow."
        }
        Quality::BadWifi => {
            "2000 kbit/s both ways, and 2 of 100 packets get lost. That also counts for the shared \
             folder and forwarded ports."
        }
    }
}
