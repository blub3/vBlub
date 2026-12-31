//! Uses the pages like a person with a screen reader: everything is found by its
//! accessible name. With `VBLUB_PICTURES=FOLDER`, also draws all pages there,
//! which needs a graphics card.

use egui::accesskit::Role;
use egui_kittest::{
    Harness,
    kittest::{AccessKitNode, NodeT, Queryable},
    wgpu::{WgpuTestRenderer, create_render_state, default_wgpu_setup},
};
use egui_wgpu::RendererOptions;
use std::{
    env, fs,
    path::{Path, absolute},
    process,
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant, SystemTime},
};
use vblub_app::{
    apply_style,
    full::Menu,
    model::{
        Action, AssistantChange, AssistantSwitch, ChosenImage, ClosedUsb, DiskInUse, FileFor, Job,
        JobKind, LastVersions, Licence, Machine, MachineChange, Model, Moment, NewDisk, Page,
        Power, Preference, ProgramTab, Screen, ScreenPicture, Secret, Share, ShareQuestion,
        SnapshotUse, Status, Tab, Told, Trash, UsbQuestion, WebPage,
    },
    picture::{self, Change},
    shortcut::{Listening, Purpose, Shortcuts},
    views,
};
use vblub_control::{
    CommandKey, Usage, graphics,
    picture::{PictureReader, PictureWriter},
};
use vblub_manager::{
    Abilities, Ability, AssistantChoice, AssistantDeed, AssistantSettings, AssistantSetup,
    Automatic, CAN_HAND_OVER, CardRom, ChosenDisk, CloneKind, Controller, Deed, Disk, DiskCheck,
    DiskCondition, DiskImage, Elsewhere, Graphics, Group, Heard, HistoryStep, HomeNetwork,
    KeptFiles, Layout, MacAddress, MachineAssistants, Near, Network, Often, OnlyHere, Openness,
    OwnAddresses, Priority, Processor, Proof, Quality, RealDisk, RealDiskNews, RealDiskState,
    RealDisks, RefusedUsbDevice, Settings, ShareState, ShareWriting, SharedNetwork, SnapshotSize,
    Sound, StartFrom, System, Trashed, UnseenNotice, UsbAdvice, UsbDevice, UsbDevices, UsbNews,
    UsbSerial, UsbState, ViewerSettings, Want, date, untried_writing_on,
};

fn path(name: &str) -> String {
    let path = Path::new("/images").join(name);
    absolute(path).unwrap().to_str().unwrap().into()
}

fn machine(name: &str, status: Status, memory: u32) -> Machine {
    // One for each length is enough here.
    let mac_address = format!("02:12:34:56:78:{:02x}", name.len());
    let mac_address = MacAddress::try_from(mac_address);
    let system = match name {
        _ if name.contains("Leopard") || name.contains("Tiger") => System::MacOsX,
        _ if name.contains("Classic") => System::MacOs9,
        _ => System::Other,
    };
    Machine {
        id: name.to_lowercase().replace(' ', "-"),
        settings: Ok(Settings {
            name: name.into(),
            system,
            locked: false,
            template: false,
            discards_changes: false,
            firmware: path("openbios.elf"),
            memory,
            disk: Disk::Growing,
            second_disk: Disk::None,
            real_disk: None,
            network: Network::Isolated,
            quality: Quality::Full,
            addresses: None,
            reach: vec![],
            forwards: vec![],
            open_to: None,
            shared_folder: None,
            shared_network: None,
            mac_address: mac_address.unwrap(),
            sound: Sound::None,
            controller: Controller::None,
            usb_ports: false,
            processor: system.suggested_processor(),
            priority: Priority::Normal,
            dvd: Some(path("leopard.iso")),
            boot_arguments: None,
            gpu_rom: None,
            group: None,
        }),
        newer: None,
        status,
        folder: "/machines/one".into(),
        graphics: Graphics::Simple,
        disk_sizes: [Some(20 << 30), None],
        snapshots: Ok(vec![]),
        now: HistoryStep::default(),
        automatic: Ok(None),
        assistants: Ok(MachineAssistants::default()),
        share: Share::default(),
        viewers: Ok(ViewerSettings {
            is_on: false,
            port: 5910,
            only_looks: false,
            layout: Layout::Us,
        }),
        elsewhere: None,
        unsure: None,
        shows_rom: true,
    }
}

fn example() -> Model {
    let mut model = Model::default();
    model.set_machines(vec![
        machine("Leopard", Status::Running, 2048),
        machine("Classic games", Status::Paused, 512),
        machine("Tiger", Status::Suspended, 768),
        machine("Clean Leopard", Status::Off, 1024),
    ]);
    // As on macOS, wherever the tests run
    model.has_real_disks = true;
    model
}

/// Two of the machines are in a group.
fn grouped() -> Model {
    let mut model = example();
    for (id, place) in [("tiger", 1), ("leopard", 2)] {
        let mut machines = model.machines.iter_mut().flatten();
        let machine = machines.find(|machine| machine.id == id).unwrap();
        machine.settings.as_mut().unwrap().group = Some(Group {
            place,
            head_start: 5,
            ..Group::new("Daily use")
        });
    }
    model
}

/// The model and what was wanted since somebody looked
type State = (Model, Vec<Action>);

/// Only one test at a time may use Vulkan. If several begin or end with it at once, the
/// system's Vulkan loader can crash.
fn turn_to_draw() -> MutexGuard<'static, ()> {
    static TURN: Mutex<()> = Mutex::new(());
    TURN.lock().unwrap_or_else(PoisonError::into_inner)
}

fn use_pages(model: Model, size: [f32; 2]) -> Harness<'static, State> {
    use_pages_at(model, size, 0.25)
}

/// `seconds` pass in each step.
fn use_pages_at(model: Model, size: [f32; 2], seconds: f32) -> Harness<'static, State> {
    let builder = Harness::builder()
        .with_size(size)
        .with_step_dt(seconds)
        .with_context_setup(apply_style);
    builder.build_ui_state(
        |ui, (model, actions): &mut State| actions.extend(views::show(ui, model)),
        (model, vec![]),
    )
}

const SIZE: [f32; 2] = [1280.0, 1600.0];

fn click(harness: &mut Harness<'static, State>, name: &str) -> Vec<Action> {
    harness.get_by_role_and_label(Role::Button, name).click();
    harness.run_steps(3);
    std::mem::take(&mut harness.state_mut().1)
}

fn open(id: &str) -> Page {
    Page::Machine(id.into())
}

#[test]
fn cards_control_machines() {
    let mut harness = use_pages(with_screen(example(), "leopard"), SIZE);
    let power = |id: &str, power| vec![Action::Power(id.into(), power)];
    assert_eq!(click(&mut harness, "Pause"), power("leopard", Power::Pause));
    assert_eq!(
        click(&mut harness, "Start"),
        power("clean-leopard", Power::Start)
    );
    // The picture is on a card, but nobody types into cards.
    assert!(harness.state().0.shown.is_empty());
    let settings = harness.get_all_by_role_and_label(Role::Button, "Settings");
    settings.last().unwrap().click();
    harness.run_steps(3);
    let settings = std::mem::take(&mut harness.state_mut().1);
    assert_eq!(settings, [Action::OpenSettings("tiger".into())]);
    // One paused, one suspended
    assert_eq!(
        harness
            .get_all_by_role_and_label(Role::Button, "Resume")
            .count(),
        2
    );
    let action = vec![Action::Open(open("tiger"))];
    assert_eq!(click(&mut harness, "Open Tiger"), action);
    assert_eq!(
        click(&mut harness, "New machine"),
        [Action::Open(Page::New)]
    );
}

#[test]
fn people_are_asked_before_a_loss() {
    let mut model = example();
    model.open(open("leopard"));
    let mut harness = use_pages(model, SIZE);
    // The system asks itself.
    let action = [Action::Power("leopard".into(), Power::ShutDown)];
    assert_eq!(click(&mut harness, "Shut down…"), action);
    assert!(harness.state_mut().0.confirm("leopard", Power::ShutDown));
    let action = [Action::Power("leopard".into(), Power::Off)];
    assert_eq!(click(&mut harness, "Force off"), action);
    assert!(!harness.state_mut().0.confirm("leopard", Power::Off));
    harness.run_steps(2);
    assert_eq!(click(&mut harness, "Really force off?"), action);
    assert!(harness.state_mut().0.confirm("leopard", Power::Off));
}

/// The texture is not there, so this cannot be drawn.
fn with_screen(mut model: Model, id: &str) -> Model {
    let picture = ScreenPicture {
        texture: 0,
        size: [640, 480],
    };
    let screen = Screen {
        is_relative: false,
        picture: Some(picture),
    };
    model.screens.insert(id.into(), screen);
    model
}

#[test]
fn groups_start_and_stop() {
    let mut harness = use_pages(grouped(), SIZE);
    let name = || "Daily use".to_string();
    let wanted = click(&mut harness, "Start in order: Daily use");
    assert_eq!(wanted, [Action::StartGroup(name())]);
    harness.state_mut().0.starting.insert("daily use".into());
    harness.run_steps(2);
    let wanted = click(&mut harness, "Stop starting: Daily use");
    assert_eq!(wanted, [Action::StopStarting(name())]);
    let wanted = click(&mut harness, "Suspend group: Daily use");
    assert_eq!(wanted, [Action::SuspendGroup(name())]);
    assert_eq!(click(&mut harness, "Pause all"), [Action::PauseAll]);

    harness.state_mut().0 = grouped();
    harness.state_mut().0.open(open("tiger"));
    harness.state_mut().0.shows_everything = true;
    harness.run_steps(3);
    assert_eq!(click(&mut harness, "Head start: more"), []);
    // 1 is the least.
    assert_eq!(click(&mut harness, "Place in the group: less"), []);
    let draft = &harness.state().0.drafts["tiger"];
    assert_eq!((draft.place, draft.head_start), (1, 10));
    assert_eq!(click(&mut harness, "Save"), [Action::SaveSettings]);
}

#[test]
fn tables_control_machines() {
    let mut harness = use_pages(grouped(), SIZE);
    assert_eq!(click(&mut harness, "Table"), [Action::ShowTable(true)]);
    let (_, model) = pages().into_iter().find(|page| page.0 == "table").unwrap();
    harness.state_mut().0 = model;
    harness.run_steps(3);
    for text in ["62 %", "4.4 MB/s", "12 KB/s"] {
        assert!(harness.query_by_label(text).is_some(), "{text}");
    }
    let summary = "Mac OS X, G4 7455, 2 GB, simple graphics";
    assert!(harness.query_by_label(summary).is_some());
    let power = Action::Power("leopard".into(), Power::Pause);
    assert_eq!(click(&mut harness, "Pause"), [power]);
    assert_eq!(
        click(&mut harness, "Open Tiger"),
        [Action::Open(open("tiger"))]
    );
    assert_eq!(click(&mut harness, "Cards"), [Action::ShowTable(false)]);
}

#[test]
fn screen_is_used_and_shown() {
    let mut model = example();
    model.open(open("leopard"));
    let mut harness = use_pages(model, SIZE);
    harness.run_steps(2);
    // Nothing to use the mouse on
    assert!(harness.state().0.shown.is_empty());
    harness.state_mut().0 = with_screen(example(), "leopard");
    harness.state_mut().0.open(open("leopard"));
    harness.run_steps(2);
    let shown = harness.state().0.shown[0].clone();
    assert_eq!((shown.id.as_str(), shown.is_hovered), ("leopard", false));
    assert_eq!(shown.area.width * 3, shown.area.height * 4);
    let screen = harness.get_by_role_and_label(Role::Button, "Screen of Leopard");
    let rect = screen.rect();
    let start = [rect.left(), rect.top()].map(|place| f64::from(place).ceil());
    assert_eq!(shown.origin, start);

    // A program for blind people can press it, too.
    assert_eq!(
        click(&mut harness, "Screen of Leopard"),
        [Action::UseScreen("leopard".into())]
    );
    assert!(harness.state().0.shown[0].is_hovered);
    harness.state_mut().0.keyboard = Some("leopard".into());
    harness.run_steps(2);
    let hint = format!("The machine has the keyboard. Control+{ALT} gives it back.");
    assert!(harness.query_by_label(&hint).is_some());
    harness.state_mut().0.preferences.shortcuts.release = Some("control+shift+g".into());
    harness.run_steps(2);
    let hint = "The machine has the keyboard. Control+Shift+G gives it back.";
    assert!(harness.query_by_label(hint).is_some());
    assert_eq!(click(&mut harness, "Screen of Leopard"), []);

    let settings = [Action::Show(Tab::Settings)];
    assert_eq!(click(&mut harness, "Settings"), settings);
    harness.state_mut().0.tab = Tab::Settings;
    harness.run_steps(2);
    assert!(harness.state().0.shown.is_empty());
    assert_eq!(click(&mut harness, "Screen"), [Action::Show(Tab::Screen)]);
}

/// The mouse goes there, and `steps` of a quarter second pass.
fn move_mouse(harness: &mut Harness<State>, x: f32, y: f32, steps: usize) {
    harness.event(egui::Event::PointerMoved(egui::pos2(x, y)));
    harness.run_steps(steps);
}

/// Option on a Mac
const ALT: &str = if cfg!(target_os = "macos") {
    "Option"
} else {
    "Alt"
};

fn ways_out() -> String {
    format!("Control+{ALT} shows a bar. Control+{ALT}+Return leaves full screen.")
}

#[test]
fn machine_fills_the_display() {
    for (page, count) in [(open("leopard"), 1), (Page::Running, 2)] {
        let mut model = with_screen(with_screen(example(), "leopard"), "classic-games");
        model.open(page);
        model.use_screen("leopard");
        let mut harness = use_pages(model, SIZE);
        harness.run_steps(2);
        assert_eq!(harness.state().0.shown.len(), count);
        let enter = Action::EnterFullScreen("leopard".into());
        assert_eq!(click(&mut harness, "Full screen"), [enter]);
        harness.state_mut().0.enter_full_screen("leopard");
        harness.run_steps(2);
        // Nothing of vBlub but the way out, which goes after some seconds
        assert_eq!(harness.state().0.shown.len(), 1);
        assert!(harness.query_by_label("All machines").is_none());
        assert!(harness.query_by_role(Role::Button).is_some());
        assert!(harness.query_by_label(&ways_out()).is_some());
        harness.run_steps(20);
        assert!(harness.query_by_label(&ways_out()).is_none());
        harness.state_mut().0.leave_full_screen();
        harness.run_steps(2);
        assert_eq!(harness.state().0.shown.len(), count);
    }
    // Only a machine that runs
    let mut model = with_screen(example(), "classic-games");
    model.open(open("classic-games"));
    let mut harness = use_pages(model, SIZE);
    harness.run_steps(2);
    assert!(harness.query_by_label("Full screen").is_none());
}

#[test]
fn full_screen_keeps_the_shape() {
    // Width and height of the display, and of the black edges on each side
    let displays = [
        ([1920.0, 1080.0], [240, 0]),
        ([1280.0, 800.0], [107, 0]),
        ([1024.0, 768.0], [0, 0]),
        ([1200.0, 1600.0], [0, 350]),
    ];
    for (size, edges) in displays {
        let mut model = with_screen(example(), "leopard");
        model.open(open("leopard"));
        model.enter_full_screen("leopard");
        // The harness has edges that the window does not have.
        const EDGE: f32 = 8.0;
        let mut harness = use_pages(model, size.map(|length| length + 2.0 * EDGE));
        harness.run_steps(2);
        let shown = &harness.state().0.shown[0];
        assert_eq!(shown.origin, [f64::from(EDGE); 2]);
        assert_eq!([shown.area.left, shown.area.top], edges);
        let error = (shown.area.width * 3).abs_diff(shown.area.height * 4);
        assert!(error < 4, "{:?}", shown.area);
    }
}

#[test]
fn bar_of_the_full_screen_comes_only_with_keys() {
    let mut model = with_screen(example(), "leopard");
    model.open(open("leopard"));
    model.enter_full_screen("leopard");
    let [width, height] = SIZE;
    let mut harness = use_pages(model, SIZE);
    harness.run_steps(2);
    // What is shown at first does not get between the mouse and the guest.
    let hint = harness.get_by_label(&ways_out()).rect().center();
    move_mouse(&mut harness, hint.x, hint.y, 2);
    assert!(harness.state().0.shown[0].is_hovered);
    let has_bar = |harness: &Harness<State>| harness.query_by_label("Leave").is_some();
    let edges = [
        (width / 2.0, 0.0),
        (width / 2.0, height - 1.0),
        (0.0, height / 2.0),
        (width - 1.0, height / 2.0),
        (0.0, 0.0),
    ];
    for (x, y) in edges {
        move_mouse(&mut harness, x, y, 20);
        assert!(!has_bar(&harness));
        // Only the screen
        assert!(harness.query_by_role(Role::Button).is_some());
        assert!(harness.query_by_role(Role::Label).is_none());
    }

    let (model, _) = harness.state_mut();
    model.keyboard = None;
    harness.run_steps(2);
    assert!(has_bar(&harness));
    // The guest does not get what is meant for the bar.
    let bar = harness.get_by_label("Leave").rect().center();
    move_mouse(&mut harness, bar.x, bar.y, 2);
    assert!(!harness.state().0.shown[0].is_hovered);
    let pause = Action::Power("leopard".into(), Power::Pause);
    assert_eq!(click(&mut harness, "Pause"), [pause]);
    let leave = [Action::LeaveFullScreen];
    assert_eq!(click(&mut harness, "Leave"), leave);
    // It does not go by itself.
    move_mouse(&mut harness, width / 2.0, 400.0, 40);
    assert!(has_bar(&harness));
    let used = [Action::UseScreen("leopard".into())];
    assert_eq!(click(&mut harness, "Screen of Leopard"), used);
    harness.state_mut().0.use_screen("leopard");
    harness.run_steps(2);
    assert!(!has_bar(&harness));

    // A paused machine cannot have the keyboard.
    let (model, _) = harness.state_mut();
    model.set_status("leopard", Status::Paused);
    model.keyboard = None;
    harness.run_steps(2);
    let resume = Action::Power("leopard".into(), Power::Resume);
    assert_eq!(click(&mut harness, "Resume"), [resume]);
}

/// A machine whose bar is open in full screen
fn with_bar(mut model: Model, id: &str) -> Model {
    model.open(open(id));
    model.enter_full_screen(id);
    model.keyboard = None;
    model.check_full_screen();
    model
}

/// All that the bar can show
fn busy_bar() -> Model {
    let mut model = with_screen(with_speeds(), "video-work");
    for n in 0..70_u64 {
        let usage = Usage {
            processor: 60 + (n * 7 % 23) as u8,
            disks: n % 9 * 400_000,
            network: n % 5 * 30_000,
            speed: Some(if n < 40 { 100 } else { 63 }),
            busy: Some(90),
            ..Usage::default()
        };
        model.usage.insert("video-work".into(), usage);
        model.remember_usage();
    }
    model.muted.insert("video-work".into(), false);
    with_bar(model, "video-work")
}

const BAR: [&str; 10] = [
    "Pause", "Suspend", "Snapshot", "Disc", "Mute", "Paste", "Picture", "More", "Graphs", "Leave",
];

#[test]
fn buttons_of_the_bar_are_in_one_row() {
    for width in [1920.0, 1280.0, 1024.0, 800.0, 640.0, 480.0, 360.0] {
        let mut harness = use_pages(busy_bar(), [width, 700.0]);
        harness.run_steps(3);
        let places = BAR.map(|name| harness.get_by_role_and_label(Role::Button, name).rect());
        for (before, after) in places.iter().zip(&places[1..]) {
            assert_eq!(before.top(), after.top(), "{width}");
            assert!(before.right() <= after.left(), "{width}");
        }
        assert!(
            places[0].left() >= 0.0 && places[9].right() <= width,
            "{width}"
        );
        for value in ["Speed: 63 %", "Disks: 2.4 MB/s"] {
            assert!(harness.query_by_label(value).is_some(), "{width}: {value}");
        }
    }
}

#[test]
fn bar_controls_the_machine() {
    let id = || String::from("video-work");
    let mut harness = use_pages(busy_bar(), SIZE);
    harness.run_steps(3);
    let snapshot = harness.state().0.machine("video-work").unwrap();
    let snapshot = snapshot.suggested_snapshot_name();
    let expected = [
        ("Pause", Action::Power(id(), Power::Pause)),
        ("Suspend", Action::Power(id(), Power::Suspend)),
        ("Snapshot", Action::TakeSnapshot(id(), snapshot)),
        ("Disc", Action::ShowInFullScreen(Some(Menu::Disc))),
        ("Mute", Action::Mute(id(), true)),
        ("Paste", Action::TypeClipboard(id())),
        ("Picture", Action::SavePicture(id())),
        ("More", Action::ShowInFullScreen(Some(Menu::More))),
        ("Graphs", Action::Prefer(Preference::FoldsGraphs(true))),
        ("Leave", Action::LeaveFullScreen),
    ];
    for (name, action) in expected {
        assert_eq!(click(&mut harness, name), [action]);
    }

    let set = |harness: &mut Harness<State>, menu| {
        harness.state_mut().0.full_screen.as_mut().unwrap().menu = menu;
        harness.run_steps(3);
    };
    set(&mut harness, Some(Menu::Disc));
    let close = || Action::ShowInFullScreen(None);
    assert_eq!(click(&mut harness, "Disc"), [close()]);
    let choose = [Action::ChooseFile(FileFor::OtherDisc), close()];
    assert_eq!(click(&mut harness, "Choose a disc…"), choose);
    assert!(harness.query_by_label("leopard.iso").is_some());
    let take_out = [Action::ChangeDisc(id(), None), close()];
    assert_eq!(click(&mut harness, "Take it out"), take_out);
    let mut machines = harness.state().0.machines.clone().unwrap();
    let machine = machines.iter_mut().find(|machine| machine.id == id());
    machine.unwrap().settings.as_mut().unwrap().dvd = None;
    harness.state_mut().0.set_machines(machines);
    harness.run_steps(3);
    assert!(harness.query_by_label("No disc").is_some());
    assert!(harness.query_by_label("Take it out").is_none());

    set(&mut harness, Some(Menu::More));
    let reset = Action::Power(id(), Power::Reset);
    assert_eq!(click(&mut harness, "Reset"), [reset]);
    let settings = [Action::OpenSettings(id())];
    assert_eq!(click(&mut harness, "Settings of the machine"), settings);
    harness.key_press(egui::Key::Escape);
    harness.run_steps(3);
    assert_eq!(std::mem::take(&mut harness.state_mut().1), [close()]);
}

const DISC_BUTTON: &str = "CD or DVD…";

#[test]
fn the_disc_is_next_to_the_power() {
    // On the page of the screen, of the settings, and of all that run
    for (page, model) in pages_with_disc_button() {
        let mut harness = use_pages(model, SIZE);
        harness.run_steps(3);
        assert!(harness.query_by_label("Choose a disc…").is_none(), "{page}");
        assert_eq!(click(&mut harness, DISC_BUTTON), [], "{page}");
        let choose = [Action::ChooseFile(FileFor::OtherDisc)];
        assert_eq!(click(&mut harness, "Choose a disc…"), choose, "{page}");
        // That closed it.
        assert!(harness.query_by_label("Take it out").is_none(), "{page}");
        click(&mut harness, DISC_BUTTON);
        let take_out = [Action::ChangeDisc("leopard".into(), None)];
        assert_eq!(click(&mut harness, "Take it out"), take_out, "{page}");
    }
}

#[test]
fn the_disc_changes_with_keys_alone() {
    let mut model = example();
    model.open(open("leopard"));
    let mut harness = use_pages(model, SIZE);
    harness.run_steps(3);
    let press = |harness: &mut Harness<State>, key| {
        harness.key_press(key);
        harness.run_steps(4);
    };
    let has_focus = |harness: &Harness<State>, name: &str| {
        let button = harness.get_by_role_and_label(Role::Button, name);
        button.accesskit_node().is_focused()
    };
    harness
        .get_by_role_and_label(Role::Button, DISC_BUTTON)
        .focus();
    harness.run_steps(3);
    press(&mut harness, egui::Key::Enter);
    press(&mut harness, egui::Key::ArrowDown);
    while !has_focus(&harness, "Take it out") {
        assert!(has_focus(&harness, "Choose a disc…"));
        press(&mut harness, egui::Key::ArrowDown);
    }
    press(&mut harness, egui::Key::Escape);
    assert!(harness.query_by_label("Take it out").is_none());
    assert_eq!(std::mem::take(&mut harness.state_mut().1), []);
    harness
        .get_by_role_and_label(Role::Button, DISC_BUTTON)
        .focus();
    harness.run_steps(3);
    press(&mut harness, egui::Key::Space);
    while !has_focus(&harness, "Choose a disc…") {
        press(&mut harness, egui::Key::ArrowDown);
    }
    press(&mut harness, egui::Key::Enter);
    let choose = [Action::ChooseFile(FileFor::OtherDisc)];
    assert_eq!(std::mem::take(&mut harness.state_mut().1), choose);
}

#[test]
fn only_machines_that_are_on_change_their_disc_there() {
    for (id, is_there) in [
        ("leopard", true),
        ("classic-games", true),
        ("tiger", false),
        ("clean-leopard", false),
    ] {
        let mut model = example();
        model.open(open(id));
        let harness = use_pages(model, SIZE);
        let button = harness.query_by_role_and_label(Role::Button, DISC_BUTTON);
        assert_eq!(button.is_some(), is_there, "{id}");
    }

    // A lock is told, and an empty drive has nothing to take out.
    let changed = |id| {
        let mut model = example();
        for machine in model.machines.iter_mut().flatten() {
            let settings = machine.settings.as_mut().unwrap();
            settings.locked = machine.id == "leopard";
            settings.dvd = None;
        }
        model.open(open(id));
        use_pages(model, SIZE)
    };
    let mut harness = changed("leopard");
    click(&mut harness, DISC_BUTTON);
    let reason = "The settings are locked against accidents.";
    assert!(harness.query_all_by_label(reason).count() > 0);
    assert!(harness.query_by_label("Choose a disc…").is_none());
    let mut harness = changed("classic-games");
    click(&mut harness, DISC_BUTTON);
    assert!(harness.query_by_label("Choose a disc…").is_some());
    assert!(harness.query_by_label("No disc").is_some());
    assert!(harness.query_by_label("Take it out").is_none());
}

/// Also while one of them asks, which makes it wider
#[test]
fn power_and_disc_fit_at_every_width() {
    for width in (760..=1500).step_by(20) {
        for power in [None, Some(Power::Reset), Some(Power::Off)] {
            for (page, mut model) in pages_with_disc_button() {
                model.sure = power.map(|power| ("leopard".into(), power));
                let mut harness = use_pages(model, [width as f32, 2400.0]);
                harness.run_steps(3);
                assert_eq!(find_overlap(&harness), None, "{page}, {width}, {power:?}");
                for node in harness.query_all_by_role(Role::Button) {
                    let right = node.rect().right();
                    let fits = right <= width as f32 - MARGIN;
                    assert!(fits, "{page}, {width}, {power:?}: {node:?} ends at {right}");
                }
            }
        }
    }
}

#[test]
fn bar_mutes_only_machines_with_sound() {
    let id = || String::from("video-work");
    let mut harness = use_pages(busy_bar(), SIZE);
    harness.state_mut().0.muted.insert(id(), true);
    harness.run_steps(3);
    assert!(harness.query_by_label("Mute").is_none());
    assert_eq!(click(&mut harness, "Unmute"), [Action::Mute(id(), false)]);
    harness.state_mut().0.muted.clear();
    harness.run_steps(3);
    for name in ["Mute", "Unmute"] {
        assert!(harness.query_by_label(name).is_none(), "{name}");
    }
}

/// The bar with the menu of the others: more than fit on a small display
fn with_others() -> Model {
    let mut model = busy_bar();
    let mut machines = model.machines.clone().unwrap();
    for n in 1..=9 {
        let status = if n % 3 == 0 {
            Status::Suspended
        } else {
            Status::Off
        };
        machines.push(machine(&format!("Another machine {n}"), status, 512));
    }
    model.set_machines(machines);
    model.full_screen.as_mut().unwrap().menu = Some(Menu::Machines);
    model
}

#[test]
fn bar_goes_to_other_machines() {
    let mut harness = use_pages(busy_bar(), SIZE);
    harness.run_steps(3);
    let open = [Action::ShowInFullScreen(Some(Menu::Machines))];
    assert_eq!(click(&mut harness, "Other machines"), open);

    let mut harness = use_pages(with_others(), SIZE);
    harness.run_steps(3);
    let close = || Action::ShowInFullScreen(None);
    assert_eq!(click(&mut harness, "Other machines"), [close()]);
    for (name, id) in [
        ("Leopard: Running", "leopard"),
        ("Another machine 1: Off, starts", "another-machine-1"),
        (
            "Another machine 3: Suspended, continues",
            "another-machine-3",
        ),
    ] {
        let go = [close(), Action::FillWith(id.into())];
        assert_eq!(click(&mut harness, name), go);
    }
    assert!(harness.query_by_label_contains("Video work:").is_none());
    let leave = [Action::LeaveFullScreen, Action::Open(Page::All)];
    assert_eq!(click(&mut harness, "All machines"), leave);

    let (model, _) = harness.state_mut();
    model.fill_when_running("another-machine-1");
    harness.run_steps(2);
    let text = "Another machine 1 starts. You go there as soon as it runs.";
    assert!(harness.query_by_label(text).is_some());

    // On a small display, the list scrolls, and the way out stays there.
    let mut harness = use_pages(with_others(), [800.0, 500.0]);
    harness.run_steps(3);
    let button = harness.get_by_role_and_label(Role::Button, "All machines");
    assert!(button.rect().bottom() <= 500.0, "{:?}", button.rect());
}

#[test]
fn name_of_the_next_machine_is_shown() {
    let mut model = busy_bar();
    model.go_to_next(true);
    let id = model.full_screen.as_ref().unwrap().id.clone();
    let name = model.machine(&id).unwrap().name().to_string();
    assert_ne!(id, "video-work");
    let mut harness = use_pages(model, SIZE);
    harness.run_steps(3);
    assert!(harness.query_by_label(&name).is_some());
    harness.run_steps(10);
    assert!(harness.query_by_label(&name).is_none());
}

#[test]
fn bar_tells_what_happened() {
    let mut harness = use_pages(busy_bar(), SIZE);
    harness.run_steps(3);
    let has = |harness: &Harness<State>, text: &str| harness.query_by_label(text).is_some();
    let (model, _) = harness.state_mut();
    model.tell("Took the snapshot “Snapshot 1”");
    model.check_full_screen();
    harness.run_steps(2);
    assert!(has(&harness, "Took the snapshot “Snapshot 1”"));
    harness.run_steps(30);
    assert!(!has(&harness, "Took the snapshot “Snapshot 1”"));
    let (model, _) = harness.state_mut();
    model.complain("The disk is full");
    model.check_full_screen();
    harness.run_steps(40);
    assert!(has(&harness, "The disk is full") && has(&harness, "Speed: 63 %"));

    let (model, _) = harness.state_mut();
    model.sure_text = Some(("video-work".into(), "one\ntwo".into()));
    harness.run_steps(2);
    assert_eq!(click(&mut harness, "Type it"), [Action::TypeLines]);
    assert_eq!(click(&mut harness, "Cancel"), [Action::CancelQuestion]);
    let (model, _) = harness.state_mut();
    model.sure_text = None;
    model.typing.insert("video-work".into());
    harness.run_steps(2);
    let stop = [Action::StopTyping("video-work".into())];
    assert_eq!(click(&mut harness, "Stop typing"), stop);

    let (model, _) = harness.state_mut();
    model.preferences.folds_graphs = true;
    harness.run_steps(2);
    assert!(!has(&harness, "Speed: 63 %"));
    let unfold = [Action::Prefer(Preference::FoldsGraphs(false))];
    assert_eq!(click(&mut harness, "Graphs"), unfold);
}

#[test]
fn shortcuts_are_chosen() {
    let mut model = example();
    model.open(Page::Settings);
    let mut harness = use_pages(model, SIZE);
    harness.run_steps(2);
    let has = |harness: &Harness<State>, text: &str| harness.query_by_label(text).is_some();
    assert!(has(&harness, &format!("Control+{ALT}")));
    assert!(has(&harness, &format!("Control+{ALT}+Return")));
    assert!(!has(&harness, "Use the usual ones"));
    let change = "Change the keys for “Full screen”";
    let listen = Action::ListenForKeys(Purpose::FullScreen);
    assert_eq!(click(&mut harness, change), [listen]);
    harness.state_mut().0.listening = Some(Listening::new(Purpose::FullScreen));
    harness.run_steps(2);
    assert!(has(&harness, "Press the new keys…"));
    assert!(!has(&harness, change));
    let own = harness.state_mut().0.listening.as_mut().unwrap();
    own.problem = Some("Shift+A is needed for typing.".into());
    harness.run_steps(2);
    assert!(has(&harness, "Shift+A is needed for typing."));
    assert_eq!(click(&mut harness, "Cancel"), [Action::StopListening]);

    let (model, _) = harness.state_mut();
    model.listening = None;
    model.preferences.shortcuts.full_screen = Some("shift+f5".into());
    harness.run_steps(2);
    assert!(has(&harness, "Shift+F5"));
    let usual = || Action::Prefer(Preference::Shortcuts(Shortcuts::default()));
    assert_eq!(click(&mut harness, "Use the usual ones"), [usual()]);

    // One that the system keeps on every computer. It stays, with a hint.
    let kept = match cfg!(target_os = "macos") {
        true => "command+space",
        false => "alt+tab",
    };
    let system = match cfg!(any(target_os = "macos", windows)) {
        true => "Your system",
        false => "Your desktop",
    };
    let hint = format!("{system} keeps this one for itself, so it may do nothing here.");
    assert!(!has(&harness, &hint));
    let (model, _) = harness.state_mut();
    model.preferences.shortcuts.full_screen = Some(kept.into());
    harness.run_steps(2);
    assert!(has(&harness, &hint));
    let not_understood =
        "vBlub does not understand the shortcuts in its settings, so the usual ones count.";
    assert!(!has(&harness, not_understood));

    // Somebody wrote something else into the file.
    let (model, _) = harness.state_mut();
    model.preferences.shortcuts.full_screen = Some("teapot".into());
    harness.run_steps(2);
    assert!(has(&harness, not_understood));
    assert!(has(&harness, &format!("Control+{ALT}+Return")));
    assert_eq!(click(&mut harness, "Use the usual ones"), [usual()]);
}

#[test]
fn command_key_is_chosen() {
    let mut model = example();
    model.open(Page::Settings);
    let mut harness = use_pages(model, SIZE);
    harness.run_steps(2);
    let right_control = "Right Control";
    if cfg!(target_os = "macos") {
        // Its keyboards have one.
        assert!(harness.query_by_label(right_control).is_none());
        return;
    }
    let keeps =
        |harness: &Harness<State>, text: &str| harness.query_by_label_contains(text).is_some();
    let menu = "the Windows key alone, which opens its menu.";
    assert!(!keeps(&harness, menu));
    let prefer = |key| [Action::Prefer(Preference::CommandKey(key))];
    let wanted = click(&mut harness, right_control);
    assert_eq!(wanted, prefer(CommandKey::RightControl));
    harness.state_mut().0.preferences.command_key = CommandKey::RightControl;
    harness.run_steps(2);
    // It is chosen already.
    assert_eq!(click(&mut harness, right_control), []);
    assert!(keeps(&harness, "for the shortcuts above"));
    let wanted = click(&mut harness, "Alt, with the Windows key as Option");
    assert_eq!(wanted, prefer(CommandKey::Alt));
    harness.state_mut().0.preferences.command_key = CommandKey::Alt;
    harness.run_steps(2);
    assert!(keeps(&harness, menu));
    let wanted = click(&mut harness, "Windows key");
    assert_eq!(wanted, prefer(CommandKey::Windows));
}

#[test]
fn whole_keyboard_is_offered_where_it_is_possible() {
    let mut model = example();
    model.open(Page::Settings);
    let mut harness = use_pages(model, SIZE);
    harness.run_steps(2);
    let has =
        |harness: &Harness<State>, text: &str| harness.query_by_label_contains(text).is_some();
    let name = "Machines get every key";
    if cfg!(not(target_os = "linux")) {
        assert!(!has(&harness, name));
        return;
    }
    assert!(has(
        &harness,
        "only the desktop decides which keys it keeps"
    ));
    let find = |harness: &Harness<State>| {
        let own = harness.query_by_role_and_label(Role::Switch, name);
        own.map(|own| own.click()).is_some()
    };
    assert!(!find(&harness));
    let (model, _) = harness.state_mut();
    model.can_take_keyboard = true;
    model.preferences.shortcuts.release = Some("control+f12".into());
    harness.run_steps(2);
    assert!(has(&harness, "Until you press Control+F12, your desktop"));
    assert!(has(&harness, "Save, Open and Print do not reach your Macs"));
    assert!(find(&harness));
    harness.run_steps(3);
    let wanted = std::mem::take(&mut harness.state_mut().1);
    let expected = [Action::Prefer(Preference::TakesWholeKeyboard(true))];
    assert_eq!(wanted, expected);
    let (model, _) = harness.state_mut();
    model.preferences.takes_whole_keyboard = true;
    harness.run_steps(2);
    assert!(has(&harness, "Your desktop keeps no key"));
    assert!(!has(
        &harness,
        "Save, Open and Print do not reach your Macs"
    ));
}

#[test]
fn running_machines_are_side_by_side() {
    let mut model = with_screen(with_screen(example(), "leopard"), "classic-games");
    model.open(Page::Running);
    model.consoles.entry("leopard".into()).or_default();
    let mut harness = use_pages(model, SIZE);
    harness.run_steps(2);
    assert_eq!(harness.state().0.shown.len(), 2);
    // The first one is chosen. It is paused, so nobody can type into it.
    let title = "Serial console, Classic games";
    assert!(harness.query_by_label(title).is_some());
    let field = harness.get_by_role(Role::TextInput);
    assert!(field.accesskit_node().is_disabled());

    let id = || String::from("leopard");
    let name = "Screen of Leopard";
    assert_eq!(click(&mut harness, name), [Action::UseScreen(id())]);
    harness.state_mut().0.use_screen("leopard");
    harness.run_steps(2);
    assert_eq!(harness.state().0.keyboard, Some(id()));
    let field = harness.get_by_role_and_label(Role::TextInput, "Serial console, Leopard");
    field.focus();
    field.type_text("boot cd:");
    harness.run_steps(2);
    assert_eq!(harness.state().0.consoles["leopard"].line, "boot cd:");
    harness.key_press(egui::Key::Enter);
    harness.run_steps(2);
    let sent = std::mem::take(&mut harness.state_mut().1);
    assert_eq!(sent, [Action::SendSerial(id())]);
    assert_eq!(click(&mut harness, "Send"), [Action::SendSerial(id())]);

    let hidden = [Action::ShowSerial(false)];
    assert_eq!(click(&mut harness, "Hide the serial console"), hidden);
    harness.state_mut().0.shows_serial = false;
    harness.run_steps(2);
    assert!(harness.query_by_role(Role::TextInput).is_none());
    let larger = [Action::Open(open("leopard"))];
    assert_eq!(click(&mut harness, "Larger screen"), larger);

    harness.state_mut().0.set_machines(vec![]);
    harness.run_steps(2);
    let action = [Action::Open(Page::All)];
    assert_eq!(click(&mut harness, "Choose one to start"), action);
}

/// Tells the speed and how busy it is, once for each second.
fn tell_speed(model: &mut Model, id: &str, values: impl IntoIterator<Item = (u8, u8)>) {
    for (speed, busy) in values {
        let usage = Usage {
            speed: Some(speed),
            busy: Some(busy),
            ..Usage::default()
        };
        model.usage.insert(id.into(), usage);
        model.remember_usage();
    }
}

/// One machine for each way to show the speed. The numbers are only for the test.
fn with_speeds() -> Model {
    let mut model = example();
    let mut machines = model.machines.clone().unwrap();
    machines.push(machine("Video work", Status::Running, 512));
    machines.push(machine("Resting", Status::Running, 512));
    machines.push(machine("Not measured", Status::Running, 512));
    model.set_machines(machines);
    let fall = (0..22).map(|n| (100, 70 + n % 4 * 5));
    let slow = (0..32).map(|n| (38 + n % 3 * 2, 100));
    tell_speed(&mut model, "leopard", [(100, 80); 6]);
    tell_speed(&mut model, "resting", [(99, 4); 6]);
    tell_speed(&mut model, "video-work", fall.chain([(85, 100), (60, 100)]));
    tell_speed(&mut model, "video-work", slow);
    model
}

/// With graphs and serial output, but without pictures
fn side_by_side() -> Model {
    let mut model = example();
    model.open(Page::Running);
    model.use_screen("leopard");
    for n in 0..90_u64 {
        let usage = Usage {
            processor: (50 + n * 7 % 40) as u8,
            disks: if n % 30 < 9 { 3_000_000 + n * 9_000 } else { 0 },
            network: n * 50,
            ..Usage::default()
        };
        model.usage.insert("leopard".into(), usage);
        model.remember_usage();
    }
    let console = model.consoles.entry("leopard".into()).or_default();
    for n in 1..40 {
        console
            .log
            .add(&format!("AppleMacRiscPCI: message {n}\r\n"));
    }
    console.log.add("0 > ");
    model
}

#[test]
fn settings_change_only_while_a_machine_is_off() {
    for (id, name_works, others_work) in [
        ("clean-leopard", true, true),
        ("tiger", true, false),
        ("leopard", false, false),
    ] {
        let mut model = example();
        model.open(open(id));
        model.tab = Tab::Settings;
        let harness = use_pages(model, SIZE);
        let memory = harness.get_by_role_and_label(Role::Button, "256 MB");
        assert_eq!(memory.accesskit_node().is_disabled(), !others_work, "{id}");
        let name = harness.get_by_role_and_label(Role::TextInput, "Name");
        assert_eq!(name.accesskit_node().is_disabled(), !name_works, "{id}");
    }

    // A machine that is off can start from its disc, but not without one.
    let mut model = example();
    model.open(open("clean-leopard"));
    let mut harness = use_pages(model, SIZE);
    let start = Action::Power("clean-leopard".into(), Power::StartFromDisc);
    assert_eq!(click(&mut harness, "Start from the disc"), [start]);
    for (id, removes) in [
        ("clean-leopard", true),
        ("tiger", false),
        ("leopard", false),
    ] {
        let mut model = example();
        for machine in model.machines.iter_mut().flatten() {
            if let Ok(settings) = &mut machine.settings {
                settings.dvd = (!removes).then(|| "/discs/system.iso".into());
            }
        }
        model.open(open(id));
        model.tab = Tab::Settings;
        let harness = use_pages(model, SIZE);
        assert!(
            harness.query_by_label("Start from the disc").is_none(),
            "{id}"
        );
        let holds_c = harness.query_by_label_contains("hold the C key").is_some();
        assert_eq!(holds_c, id == "leopard", "{id}");
    }

    // Only the disc of a running one changes, at once.
    let mut model = example();
    model.open(open("leopard"));
    model.tab = Tab::Settings;
    let mut harness = use_pages(model, SIZE);
    let choose = [Action::ChooseFile(FileFor::OtherDisc)];
    assert_eq!(click(&mut harness, "Change disc…"), choose);
    let remove = [Action::ChangeDisc("leopard".into(), None)];
    assert_eq!(click(&mut harness, "Take disc out"), remove);

    let mut model = example();
    model.open(open("clean-leopard"));
    // High enough to click everything without scrolling
    let mut harness = use_pages(model, [1280.0, 2600.0]);
    assert!(harness.query_by_label("Save").is_none());
    click(&mut harness, "Everything");
    click(&mut harness, "256 MB");
    click(&mut harness, "Remove disc");
    click(&mut harness, "These");
    let field = harness.get_by_role_and_label(Role::TextInput, "Boot arguments");
    field.focus();
    field.type_text("-v");
    harness.run_steps(3);
    assert!(harness.query_by_label("3 changes not saved yet.").is_some());
    let (id, settings) = harness.state().0.changed_settings().unwrap().unwrap();
    assert_eq!(id, "clean-leopard");
    assert_eq!((settings.memory, settings.dvd), (256, None));
    assert_eq!(settings.boot_arguments.as_deref(), Some("-v"));
    assert_eq!(click(&mut harness, "Save"), [Action::SaveSettings]);
    assert_eq!(click(&mut harness, "Discard"), [Action::DiscardChanges]);
}

#[test]
fn settings_are_found_and_locked() {
    let mut model = example();
    let mut machines = model.machines.iter_mut().flatten();
    let clean = machines.find(|m| m.id == "clean-leopard").unwrap();
    clean.settings.as_mut().unwrap().system = System::Other;
    model.open(open("clean-leopard"));
    let mut harness = use_pages(model, [SIZE[0], 2600.0]);
    let has = |harness: &Harness<'static, State>, label: &str| {
        harness.query_all_by_label(label).next().is_some()
    };
    assert!(has(&harness, "Memory") && !has(&harness, "Boot arguments"));
    let field = harness.get_by_role_and_label(Role::TextInput, "Find");
    field.focus();
    field.type_text("DISC image");
    harness.run_steps(3);
    assert!(has(&harness, "CD or DVD") && !has(&harness, "Memory"));
    harness.state_mut().0.query = "teapot".into();
    harness.run_steps(3);
    assert!(has(&harness, "No setting has these words."));
    harness.state_mut().0.query.clear();
    harness.run_steps(3);
    // One of them is only on Linux.
    let count = 14 + usize::from(CAN_HAND_OVER);
    click(&mut harness, &format!("Show {count} more settings"));
    assert!(has(&harness, "Boot arguments"));

    // Leopard does not run with so little.
    click(&mut harness, "Mac OS X");
    click(&mut harness, "256 MB");
    assert!(
        harness
            .get_by_label("Lock settings")
            .accesskit_node()
            .is_disabled()
    );
    click(&mut harness, "Set 512 MB");
    let draft = &harness.state().0.drafts["clean-leopard"];
    assert_eq!(draft.memory, 512);
    let command = "vblub-manager change 'Clean Leopard' --system mac-os-x --memory 512";
    assert!(cfg!(windows) || has(&harness, command));

    harness.state_mut().0.drafts.clear();
    harness.run_steps(3);
    click(&mut harness, "Speakers");
    let command = "vblub-manager change 'Clean Leopard' --sound speakers";
    assert!(cfg!(windows) || has(&harness, command));

    harness.state_mut().0.drafts.clear();
    harness.run_steps(3);
    click(&mut harness, "Lowest");
    let help = "The machine only gets what all other programs leave. It can become very slow.";
    assert!(has(&harness, help));
    let command = "vblub-manager change 'Clean Leopard' --priority lowest";
    assert!(cfg!(windows) || has(&harness, command));

    harness.state_mut().0.drafts.clear();
    harness.run_steps(3);
    click(&mut harness, "7400");
    let command = "vblub-manager change 'Clean Leopard' --processor 7400";
    assert!(cfg!(windows) || has(&harness, command));

    harness.state_mut().0.drafts.clear();
    harness.run_steps(3);
    harness.state_mut().0.query = "cable".into();
    harness.run_steps(3);
    let help = "The machine gets an address, but there is nothing to reach.";
    assert!(has(&harness, help));
    click(&mut harness, "Internet");
    let help = "The machine reaches the internet, but neither this computer nor its neighbours. \
                Nobody reaches the machine. It uses this computer's connection, including a VPN.";
    assert!(has(&harness, help));
    let command = "vblub-manager change 'Clean Leopard' --network nat";
    assert!(cfg!(windows) || has(&harness, command));
    harness.state_mut().0.query.clear();

    harness.state_mut().0.drafts.clear();
    harness.run_steps(3);
    let action = |locked| [Action::Lock("clean-leopard".into(), locked)];
    assert_eq!(click(&mut harness, "Lock settings"), action(true));
    let machines = harness.state_mut().0.machines.iter_mut().flatten();
    for machine in machines {
        machine.settings.as_mut().unwrap().locked = true;
    }
    harness.run_steps(3);
    let memory = harness.get_by_role_and_label(Role::Button, "256 MB");
    assert!(memory.accesskit_node().is_disabled());
    assert_eq!(click(&mut harness, "Unlock settings"), action(false));
}

/// Names come from people, so the two fonts of vBlub are not enough.
#[test]
fn other_characters_are_found() {
    let harness = use_pages(example(), SIZE);
    let families = harness.ctx.fonts(|fonts| fonts.families());
    assert_eq!(families.len(), 4);
    for family in families {
        let font = egui::FontId::new(15.0, family);
        let has = |c| harness.ctx.fonts_mut(|fonts| fonts.has_glyph(&font, c));
        let text = "Büro – Größe… Привет Ωμέγα";
        let missing: Vec<_> = text.chars().filter(|c| !has(*c)).collect();
        assert!(missing.is_empty(), "{font:?}: {missing:?}");
    }
}

/// Without the weights, a font would have the same width in all families.
#[test]
fn titles_and_buttons_are_bolder() {
    let harness = use_pages(example(), SIZE);
    let width = |family| {
        let font = egui::FontId::new(100.0, family);
        let color = egui::Color32::BLACK;
        let layout = harness
            .ctx
            .fonts_mut(|fonts| fonts.layout_no_wrap("machines".into(), font, color));
        layout.size().x
    };
    let named = |name: &str| width(egui::FontFamily::Name(name.into()));
    let (text, button) = (width(egui::FontFamily::Proportional), named("semibold"));
    assert!(text < button && button < named("bold"));
}

#[test]
fn second_disk_comes_and_goes() {
    let mut model = example();
    model.open(open("clean-leopard"));
    model.shows_everything = true;
    for machine in model.machines.iter_mut().flatten() {
        // The choice of larger sizes has the same words.
        machine.disk_sizes = [None; 2];
    }
    let mut harness = use_pages(model, [SIZE[0], 2600.0]);
    click(&mut harness, "40 GB");
    let add = [Action::AddDisk("clean-leopard".into(), 40)];
    assert_eq!(click(&mut harness, "Add disk"), add);
    let machines = harness.state_mut().0.machines.iter_mut().flatten();
    for machine in machines {
        machine.settings.as_mut().unwrap().second_disk = Disk::Growing;
    }
    harness.run_steps(3);
    assert!(harness.query_by_label("disk2.qcow2").is_some());
    let remove = [Action::Power("clean-leopard".into(), Power::RemoveDisk)];
    assert_eq!(click(&mut harness, "Move this disk to trash"), remove);
    // One that is suspended needs its disks.
    assert!(!Status::Suspended.allows(Power::RemoveDisk));
}

/// Something is wrong with the disk of a machine.
fn with_disk_trouble(state: RealDiskState, message: Option<&str>) -> Model {
    let mut model = example();
    model.open(open("classic-games"));
    model.tab = Tab::Screen;
    let news = RealDiskNews {
        state,
        disk: "QUANTUM FIREBALL (40.0 GB)".into(),
        message: message.map(String::from),
    };
    model.real_disk_news.insert("classic-games".into(), news);
    model
}

/// The words about disks depend on the system of this computer.
const IS_LINUX: bool = cfg!(target_os = "linux");

/// Its window names neither the machine nor the disk, so the page does.
#[test]
fn the_question_for_the_password_is_explained() {
    let starting = |status, disk: Option<&str>| {
        let mut model = example();
        let mut one = machine("Clean Leopard", status, 1024);
        one.settings.as_mut().unwrap().real_disk = disk.map(|disk| ChosenDisk {
            model: disk.into(),
            serial: None,
            size: 40_020_664_320,
        });
        model.set_machines(vec![one]);
        model.open(open("clean-leopard"));
        model
    };
    let system = if IS_LINUX { "Linux" } else { "macOS" };
    let text = format!(
        "{system} may ask for the password of an administrator, so that Clean Leopard can read \
         QUANTUM (40.0 GB). vBlub does not see the password."
    );
    for tab in [Tab::Screen, Tab::Settings] {
        let mut model = starting(Status::Starting, Some("QUANTUM"));
        model.tab = tab;
        let mut harness = use_pages(model, SIZE);
        harness.get_by_label(&text);
        if IS_LINUX {
            let expected = [Action::DoNotStart("clean-leopard".into())];
            assert_eq!(click(&mut harness, "Do not start"), expected);
        } else {
            assert!(harness.query_by_label("Do not start").is_none());
        }
    }
    for (status, disk) in [
        (Status::Starting, None),
        (Status::Running, Some("QUANTUM")),
        (Status::Off, Some("QUANTUM")),
    ] {
        let harness = use_pages(starting(status, disk), SIZE);
        assert!(
            harness
                .query_by_label_contains("vBlub does not see")
                .is_none()
        );
    }
}

#[test]
fn trouble_with_real_disks_is_told() {
    let id = || "classic-games".to_string();
    for (state, text, can_look) in [
        (
            RealDiskState::Missing,
            "its disk could not be used: /Volumes/Old. Look again",
            true,
        ),
        (
            RealDiskState::Mounted,
            if IS_LINUX {
                "This computer started to use the disk"
            } else {
                "This Mac started to use the disk"
            },
            true,
        ),
        (RealDiskState::Changed, "This is not the disk as", true),
        (RealDiskState::Opening, "Opening the disk again", false),
    ] {
        for tab in [Tab::Screen, Tab::Settings] {
            let mut model = with_disk_trouble(state, Some("/Volumes/Old"));
            model.tab = tab;
            let mut harness = use_pages(model, SIZE);
            harness.get_by_label_contains(text);
            let is_shown = harness.query_by_label_contains("/Volumes/Old").is_some();
            let is_known = matches!(state, RealDiskState::Changed | RealDiskState::Opening);
            assert_eq!(is_shown, !is_known, "{state:?}");
            let look = harness.query_by_label("Look again").is_some();
            assert_eq!(look, can_look, "{state:?}");
            if can_look {
                let expected = [Action::Power(id(), Power::Resume)];
                assert_eq!(click(&mut harness, "Look again"), expected);
            }
            let expected = [Action::GoOnWithoutDisk(id())];
            assert_eq!(click(&mut harness, "Go on without the disk"), expected);

            let eject = "Unmount and go on";
            let can_eject = IS_LINUX && state == RealDiskState::Mounted;
            assert_eq!(harness.query_by_label(eject).is_some(), can_eject);
            if can_eject {
                assert_eq!(click(&mut harness, eject), [Action::EjectAndGoOn(id())]);
                // Once is enough.
                harness.state_mut().0.ejecting.insert(id());
                harness.run_steps(3);
                assert!(harness.query_by_label(eject).is_none());
                harness.get_by_label("Unmounting");
            }
        }
    }
    for state in [RealDiskState::There, RealDiskState::GivenUp] {
        let model = with_disk_trouble(state, None);
        assert_eq!(model.disk_trouble("classic-games"), None);
        let harness = use_pages(model, SIZE);
        assert!(harness.query_by_label("Go on without the disk").is_none());
        let is_told = harness.query_by_label_contains("goes on without").is_some();
        assert_eq!(is_told, state == RealDiskState::GivenUp);
    }

    // The bar cannot ask that.
    let mut model = example();
    model.open(open("leopard"));
    model.tab = Tab::Screen;
    model.enter_full_screen("leopard");
    model.check_full_screen();
    assert!(model.full_screen.is_some());
    let news = with_disk_trouble(RealDiskState::Missing, None).real_disk_news;
    // Another machine does not matter here.
    model.real_disk_news = news.clone();
    model.check_full_screen();
    assert!(model.full_screen.is_some());
    model.real_disk_news = [("leopard".to_string(), news["classic-games"].clone())].into();
    model.check_full_screen();
    assert!(model.full_screen.is_none());
}

/// The manager refuses all of this, so nobody should be able to press it.
#[test]
fn machines_without_their_disk_cannot_be_saved() {
    let is_off = |harness: &Harness<'static, State>, name: &str| {
        let button = harness.get_by_role_and_label(Role::Button, name);
        button.accesskit_node().is_disabled()
    };
    for (state, can_save, can_reset) in [
        (RealDiskState::There, true, true),
        (RealDiskState::Missing, false, false),
        (RealDiskState::GivenUp, false, true),
    ] {
        let mut harness = use_pages(with_disk_trouble(state, None), SIZE);
        assert_eq!(is_off(&harness, "Suspend to disk"), !can_save, "{state:?}");
        assert_eq!(is_off(&harness, "Reset"), !can_reset, "{state:?}");
        assert!(!is_off(&harness, "Force off"), "{state:?}");
        harness.state_mut().0.tab = Tab::Copies;
        harness.run_steps(3);
        assert_eq!(is_off(&harness, "Take snapshot"), !can_save, "{state:?}");
        let why = "without its real disk.";
        let is_told = harness.query_by_label_contains(why).is_some();
        assert_eq!(is_told, !can_save, "{state:?}");
        // The others would be suspended, and then the window stayed open.
        harness.state_mut().0.asks_to_close = true;
        harness.run_steps(3);
        assert_eq!(is_off(&harness, "Suspend and close"), !can_save);
        let why = "Not possible now without a real disk: ";
        let is_told = harness.query_by_label_contains(why).is_some();
        assert_eq!(is_told, !can_save, "{state:?}");
    }
}

fn looking_viewers() -> Want {
    Want::Viewers {
        port: 5910,
        can_use: false,
        password: "01234567".into(),
    }
}

/// These machines came from elsewhere.
fn with_strangers(names: &[&str]) -> Model {
    let mut model = example();
    let mut machines = model.machines.take().unwrap();
    for name in names {
        let machine = machines.iter_mut().find(|machine| machine.name() == *name);
        machine.unwrap().elsewhere = Some(Elsewhere {
            wants: vec![
                Want::Folder(path("shared with all of my machines")),
                Want::Disc(path("leopard.iso")),
                Want::Internet,
                Want::Forwards {
                    ports: vec![8022, 8080],
                    network: Some("192.168.1.0/24".into()),
                },
                looking_viewers(),
                Want::Assistants(Abilities::from([Ability::See])),
            ],
            agreed: None,
            is_refused: false,
        });
    }
    model.set_machines(machines);
    model
}

fn on_page(mut model: Model, id: &str) -> Model {
    model.open(open(id));
    model
}

#[test]
fn machines_from_elsewhere_lead_to_one_question() {
    const YES: &str = "Give it these things";
    const NO: &str = "Leave them out";
    let tiger = || "tiger".to_string();
    // Nobody is asked about the others.
    let mut harness = use_pages(example(), SIZE);
    assert!(harness.query_by_label_contains("from elsewhere").is_none());

    harness.state_mut().0 = with_strangers(&["Tiger"]);
    harness.run_steps(3);
    harness.get_by_label("Tiger comes from elsewhere");
    let actions = click(&mut harness, "See what it wants");
    assert_eq!(actions, [Action::OpenSettings(tiger())]);
    harness.state_mut().0.open(open("tiger"));
    harness.run_steps(3);
    harness.get_by_label_contains(
        "Connections from your home network 192.168.1.0/24, at ports 8022, 8080",
    );
    // The yes is for what stands there.
    let shown = with_strangers(&["Tiger"])
        .machine("tiger")
        .unwrap()
        .elsewhere
        .clone();
    let shown = vec![(tiger(), shown.unwrap().wants)];
    assert_eq!(click(&mut harness, YES), [Action::AcceptMachines(shown)]);
    assert_eq!(click(&mut harness, NO), [Action::LeaveOut(tiger())]);
    harness.state_mut().0.open(open("clean-leopard"));
    harness.run_steps(3);
    assert!(harness.query_by_label(YES).is_none());

    // After a move of all machines, one answer is enough.
    harness.state_mut().0 = with_strangers(&["Tiger", "Leopard", "Clean Leopard"]);
    harness.run_steps(3);
    harness.get_by_label("3 machines come from elsewhere");
    let actions = click(&mut harness, "They are all mine");
    let [Action::AcceptMachines(ids)] = &actions[..] else {
        panic!("{actions:?}");
    };
    assert_eq!(ids.len(), 3);

    // Whoever said no is not asked again while the machine is still suspended.
    let mut model = with_strangers(&["Tiger"]);
    let mut machines = model.machines.take().unwrap();
    for machine in &mut machines {
        if let Some(elsewhere) = &mut machine.elsewhere {
            elsewhere.is_refused = true;
        }
    }
    model.set_machines(machines);
    harness.state_mut().0 = model;
    harness.run_steps(3);
    assert!(harness.query_by_label_contains("from elsewhere").is_none());
    harness.state_mut().0.open(open("tiger"));
    harness.run_steps(3);
    harness.get_by_label("These things are left out");
    assert!(harness.query_by_label(NO).is_none());
    harness.get_by_label(YES);
}

/// Somebody wanted to start a machine whose disk this computer uses.
fn with_disk_in_use() -> Model {
    let mut model = example();
    model.disk_in_use = Some(DiskInUse {
        machine: "clean-leopard".into(),
        from: StartFrom::Usual,
        volumes: vec!["/Volumes/Old".into(), "/Volumes/Work".into()],
        is_ejecting: false,
    });
    model
}

/// One of the machines, as an older version of vBlub finds it
fn from_a_newer_version(mut model: Model) -> Model {
    let machines = model.machines.as_mut().unwrap();
    let machine = machines.iter_mut().find(|one| one.id == "clean-leopard");
    let machine = machine.unwrap();
    machine.newer = Some("Clean Leopard".into());
    machine.settings = Err("A newer version of vBlub made or changed this machine".into());
    machine.status = Status::Newer;
    model
}

#[test]
fn machines_of_newer_versions_are_not_damaged() {
    let mut harness = use_pages(from_a_newer_version(example()), SIZE);
    harness.run_steps(3);
    harness.get_by_label("Only a newer version of vBlub can use it");
    assert!(harness.query_by_label("Damaged").is_none());
    harness.state_mut().0.open(open("clean-leopard"));
    harness.run_steps(3);
    harness.get_by_label_contains("A newer version of vBlub made or changed this machine");
    assert!(harness.query_by_label("Start").is_none());
    harness.get_by_label("Move to trash");
}

#[test]
fn disks_in_use_are_ejected_on_request() {
    let mut harness = use_pages(with_disk_in_use(), SIZE);
    harness.get_by_label_contains("uses its disk: /Volumes/Old, /Volumes/Work");
    let (eject, ejecting) = match IS_LINUX {
        true => ("Unmount and start", "Unmounting"),
        false => ("Eject from this Mac and start", "Ejecting"),
    };
    assert_eq!(click(&mut harness, eject), [Action::EjectAndStart]);
    assert_eq!(click(&mut harness, "Do not start"), [Action::KeepDisk]);
    // Once is enough.
    let question = &mut harness.state_mut().0.disk_in_use;
    question.as_mut().unwrap().is_ejecting = true;
    harness.run_steps(3);
    assert!(harness.query_by_label(eject).is_none());
    harness.get_by_label(ejecting);
}

/// The settings of a machine that is off, and what this computer offers
fn with_real_disks() -> Model {
    let mut model = example();
    model.open(open("clean-leopard"));
    model.shows_everything = true;
    let disk = |name: &str, model: &str, mounted: &[&str]| RealDisk {
        name: name.into(),
        plugged_in: 1,
        device: (1, 4),
        model: model.into(),
        serial: Some("Y3K9".into()),
        size: 40_020_664_320,
        bus: "USB",
        partitions: vec!["Macintosh HD".into()],
        mounted: mounted.iter().map(|place| (*place).into()).collect(),
    };
    model.real_disks = Some(Ok(RealDisks {
        offered: vec![
            disk("disk4", "QUANTUM FIREBALL", &[]),
            disk("disk5", "Maxtor", &["/Volumes/Old"]),
        ],
        refused: vec![],
    }));
    model
}

#[test]
fn real_disks_are_chosen() {
    let mut model = with_real_disks();
    let offered = model.real_disks.take();
    let mut harness = use_pages(model, [1280.0, 2400.0]);
    let look = [Action::LookForDisks];
    assert_eq!(click(&mut harness, "Choose disk…"), look);
    harness.state_mut().0.real_disks = offered;
    harness.run_steps(3);
    let words = if IS_LINUX { "unmount it" } else { "eject it" };
    harness.get_by_label_contains(&format!("vBlub asks you to {words}"));
    let chosen = |harness: &Harness<State>| {
        let draft = &harness.state().0.drafts["clean-leopard"];
        draft.real_disk.as_ref().map(|disk| disk.model.clone())
    };
    click(&mut harness, "Use disk 1: QUANTUM FIREBALL (40.0 GB)");
    assert_eq!(chosen(&harness).as_deref(), Some("QUANTUM FIREBALL"));
    harness.get_by_label_contains("--real-disk disk4");
    // It waits for "Save", like the others.
    assert_eq!(click(&mut harness, "Save"), [Action::SaveSettings]);
    click(&mut harness, "Do not use this disk");
    assert_eq!(chosen(&harness), None);

    // Where vBlub cannot do it, nothing offers it.
    let mut model = with_real_disks();
    model.has_real_disks = false;
    let harness = use_pages(model, [1280.0, 2400.0]);
    assert!(harness.query_by_label("Disk of this computer").is_none());
}

fn usb_device(plugged_in: u64, name: &str, mounted: &[&str]) -> UsbDevice {
    UsbDevice {
        plugged_in,
        name: name.into(),
        vendor: 0x1234,
        product: 1,
        serial: None,
        location: plugged_in as u32,
        socket: Some(format!("1-{plugged_in}")),
        mounted: mounted.iter().map(|place| (*place).into()).collect(),
        keeps_files: name.contains("Stick"),
        is_empty: false,
        proof: None,
        machine: None,
    }
}

const STICK: u64 = 2;

/// A machine that runs, and what this computer could give it
fn with_usb(state: Option<UsbState>) -> Model {
    let mut model = example();
    model.open(open("leopard"));
    model.tab = Tab::Settings;
    model.query = "usb devices".into();
    model.has_usb = true;
    let mut machines = model.machines.iter_mut().flatten();
    let machine = machines.find(|machine| machine.id == "leopard").unwrap();
    machine.settings.as_mut().unwrap().usb_ports = true;
    let stick = usb_device(STICK, "Example Stick", &["/Volumes/Photos"]);
    let mut offered = vec![usb_device(1, "Example Printer", &[])];
    // The system does not list one that is gone.
    let is_gone = matches!(
        state,
        Some(UsbState::PulledOut | UsbState::Failed { is_here: false, .. })
    );
    if !is_gone {
        offered.push(stick.clone());
    }
    model.usb_devices = Some(Ok(UsbDevices {
        offered,
        refused: vec![RefusedUsbDevice {
            name: "Example Keyboard".into(),
            location: Some(0x1420_0000),
            why: "it is a keyboard, a mouse or a trackpad, or has a part that is one".into(),
        }],
    }));
    if let Some(state) = state {
        let device = stick;
        model.tell_of_usb("leopard", UsbNews { device, state });
    }
    model
}

fn asked_usb(gives: bool) -> Model {
    let mut model = with_usb((!gives).then_some(UsbState::InMachine));
    model.sure_usb = Some(UsbQuestion {
        machine: "leopard".into(),
        device: usb_device(STICK, "Example Stick", &["/Volumes/Photos"]),
        gives,
    });
    model
}

const TALL: [f32; 2] = [1280.0, 1400.0];

#[test]
fn usb_devices_are_given_after_a_question() {
    let mut model = with_usb(None);
    let devices = model.usb_devices.take().unwrap();
    let mut harness = use_pages(model, TALL);
    harness.run_steps(2);
    // The page looks by itself, and only once.
    assert!(harness.state().1.contains(&Action::LookForUsb));
    harness.state_mut().0.looks_for_usb = true;
    harness.state_mut().1.clear();
    harness.run_steps(3);
    assert!(harness.state().1.is_empty());
    harness.state_mut().0.set_usb_devices(devices);
    harness.run_steps(3);
    harness.get_by_label_contains("Stays here: it is a keyboard");
    let switch = "“Example Stick” in the machine";
    let stick = usb_device(STICK, "Example Stick", &["/Volumes/Photos"]);
    let id = || "leopard".to_string();
    let ask = Action::AskUsb(id(), stick, true);
    assert_eq!(flip(&mut harness, switch), [ask]);

    let mut harness = use_pages(asked_usb(true), TALL);
    for text in [
        "Give “Example Stick” to Leopard?",
        "This computer cannot use it meanwhile",
        "are 1234:0001.",
        "can change or delete all files on it",
        "can also change the device itself for good. Afterwards, the device can also harm this",
        "Close programs that use it",
        "closes this first: “/Volumes/Photos”. Do not eject it yourself",
        "asks for the password of an administrator",
    ] {
        harness.get_by_label_contains(text);
    }
    for part in [
        "Its window says that vBlub wants to give a USB device to a machine",
        "has to come right after your click",
        "at any other time, or says something else, press Cancel there",
    ] {
        let is_said = harness.query_by_label_contains(part).is_some();
        assert_eq!(is_said, cfg!(target_os = "linux"), "{part}");
    }
    harness.run_steps(60);
    let give = [Action::GiveUsb(id(), STICK)];
    assert_eq!(click(&mut harness, "Give it to the machine"), give);
    let no = [Action::CancelQuestion];
    assert_eq!(click(&mut harness, "Keep it here"), no);
    // Where files can get lost, Enter changes nothing.
    let asked = |device: UsbDevice, gives: bool| {
        let mut model = with_usb(None);
        let known = model.usb_devices.iter_mut().flatten();
        let mut known = known.flat_map(|known| &mut known.offered);
        let known = known.find(|known| known.plugged_in == device.plugged_in);
        *known.unwrap() = device.clone();
        let machine = id();
        model.sure_usb = Some(UsbQuestion {
            machine,
            device,
            gives,
        });
        use_pages(model, TALL)
    };
    let enter = |device: UsbDevice, gives: bool| {
        let mut harness = asked(device, gives);
        harness.run_steps(60);
        harness.state_mut().1.clear();
        harness.key_press(egui::Key::Enter);
        harness.run_steps(3);
        std::mem::take(&mut harness.state_mut().1)
    };
    let stick = usb_device(STICK, "Example Stick", &["/Volumes/Photos"]);
    assert_eq!(enter(stick, true), [Action::CancelQuestion]);
    let printer = usb_device(1, "Example Printer", &[]);
    assert_eq!(enter(printer.clone(), true), [Action::CancelQuestion]);
    let mut asks = asked(printer.clone(), true);
    asks.run_steps(60);
    let give = [Action::GiveUsb(id(), printer.plugged_in)];
    assert_eq!(click(&mut asks, "Give it to the machine"), give);
    // Something that somebody could act with for this person says so.
    for (proof, texts) in [
        (Proof::Key, ["log in as you", "erase the key"]),
        (
            Proof::CardReader,
            ["use the card in it as you", "block the card"],
        ),
    ] {
        let mut device = printer.clone();
        device.proof = Some(proof);
        assert_eq!(enter(device.clone(), true), [Action::CancelQuestion]);
        let harness = asked(device, true);
        for text in texts {
            harness.get_by_label_contains(text);
        }
        harness.get_by_label_contains("the device can also harm this computer");
    }
    for text in ["log in as you", "use the card in it"] {
        assert!(harness.query_by_label_contains(text).is_none());
    }

    // An answer must not be about something that nobody saw.
    let model = &mut harness.state_mut().0;
    let mut devices = model.usb_devices.clone().unwrap().unwrap();
    model.set_usb_devices(Ok(devices.clone()));
    assert!(model.sure_usb.is_some());
    devices.offered[1].mounted.push("/Volumes/More".into());
    model.set_usb_devices(Ok(devices));
    assert!(model.sure_usb.is_none());

    let mut harness = use_pages(asked_usb(false), TALL);
    harness.get_by_label_contains("eject it in the machine first");
    harness.run_steps(60);
    let back = [Action::TakeUsbBack(id(), STICK)];
    assert_eq!(click(&mut harness, "Take it back now"), back);
}

/// The desktop opens a stick some seconds after it is there, also one that comes back.
#[test]
fn the_question_about_usb_is_up_to_date() {
    let told = |model: &mut Model| {
        let notice = model.notice.take();
        notice.is_some_and(|notice| notice.text.contains("press its switch again"))
    };
    let is_asked = |harness: &Harness<'static, State>| {
        let title = harness.query_by_label_contains("Give “Example Stick” to Leopard?");
        title.is_some()
    };
    let mut model = with_usb(Some(UsbState::GivenBack));
    let Some(Ok(late)) = model.usb_devices.clone() else {
        unreachable!()
    };
    let mut early = late.clone();
    early.offered[1].mounted.clear();
    let look = model.begin_usb_look();
    model.end_usb_look(look, Ok(early.clone()), None);
    let mut harness = use_pages(model, TALL);
    let ask = flip(&mut harness, "“Example Stick” in the machine");
    let [Action::AskUsb(machine, device, true)] = &ask[..] else {
        panic!("{ask:?}")
    };
    // An older look is still under way.
    let model = &mut harness.state_mut().0;
    let older = model.begin_usb_look();
    model.wish_usb(machine.clone(), device.plugged_in);
    let look = model.begin_usb_look();
    harness.run_steps(3);
    harness.get_by_label("Looking…");
    assert!(!is_asked(&harness));
    let model = &mut harness.state_mut().0;
    model.end_usb_look(older, Ok(early.clone()), None);
    assert!(model.looks_for_usb && model.sure_usb.is_none());
    model.end_usb_look(look, Ok(late.clone()), None);
    harness.run_steps(3);
    assert!(is_asked(&harness));
    harness.get_by_label_contains("closes this first: “/Volumes/Photos”");
    assert!(harness.query_by_label("Looking…").is_none());
    // An older answer after that changes nothing.
    let model = &mut harness.state_mut().0;
    model.end_usb_look(older, Ok(early.clone()), None);
    assert!(model.sure_usb.is_some());
    // A new look closes the question if something else is true, and opens no other one.
    let look = model.begin_usb_look();
    assert!(model.notice.is_none());
    model.end_usb_look(look, Ok(early.clone()), None);
    assert!(model.sure_usb.is_none());
    assert!(told(model));

    // It opens for nothing that is gone, that another machine got, or that nobody can give.
    let gone = UsbDevices {
        offered: vec![late.offered[0].clone()],
        ..UsbDevices::default()
    };
    let mut given = late.clone();
    given.offered[1].machine = Some("classic-games".into());
    let advice = UsbAdvice {
        text: "Something is missing.".into(),
        command: None,
    };
    // The page itself shows a problem, and what is missing.
    for (devices, advice, is_told) in [
        (Ok(gone), None, true),
        (Ok(given), None, true),
        (Err("nobody knows".into()), None, false),
        (Ok(late.clone()), Some(advice), false),
    ] {
        model.wish_usb("leopard".into(), STICK);
        let look = model.begin_usb_look();
        model.end_usb_look(look, devices, advice);
        assert!(model.sure_usb.is_none() && model.wished_usb.is_none());
        assert_eq!(told(model), is_told);
    }
    // Nor if somebody does something else meanwhile
    model.wish_usb("leopard".into(), STICK);
    let look = model.begin_usb_look();
    model.cancel_question();
    model.end_usb_look(look, Ok(late), None);
    assert!(model.sure_usb.is_none() && !told(model));
}

#[test]
fn a_missing_usb_helper_is_told_and_not_asked_for() {
    let command = "sudo /bin/sh '/home/a b/usb-helper.sh' install";
    let advice = |command: Option<&str>| UsbAdvice {
        text: "No machine can get a USB device yet: something is missing.".into(),
        command: command.map(Into::into),
    };
    let mut model = with_usb(None);
    model.usb_advice = Some(advice(Some(command)));
    let mut harness = use_pages(model, TALL);
    harness.run_steps(3);
    harness.get_by_label_contains("something is missing");
    harness.get_by_label(command);
    // It is copied, and nothing else happens.
    let copy = "Copy the line for the terminal";
    harness.get_by_label(copy).click();
    harness.step();
    let commands = &harness.output().platform_output.commands;
    let copied = egui::OutputCommand::CopyText(command.into());
    assert!(commands.contains(&copied), "{commands:?}");
    assert!(harness.state().1.is_empty());
    // The switches do nothing now.
    let switch = "“Example Stick” in the machine";
    assert_eq!(flip(&mut harness, switch), []);
    // Without a line, there is nothing to copy.
    harness.state_mut().0.usb_advice = Some(advice(None));
    harness.run_steps(3);
    assert!(harness.query_by_label(copy).is_none());

    // It can go away while the question is open, or while a machine has a device.
    let mut model = asked_usb(true);
    model.usb_advice = Some(advice(None));
    let mut harness = use_pages(model, TALL);
    let asks = harness.query_by_label_contains("Give “Example Stick” to Leopard?");
    assert!(asks.is_none());
    let model = &mut harness.state_mut().0;
    let devices = model.usb_devices.clone().unwrap();
    model.set_usb_devices(devices);
    assert!(model.sure_usb.is_none());
    let mut model = with_usb(Some(UsbState::InMachine));
    model.usb_advice = Some(advice(None));
    let mut harness = use_pages(model, TALL);
    let stick = usb_device(STICK, "Example Stick", &["/Volumes/Photos"]);
    let ask = Action::AskUsb("leopard".into(), stick, false);
    assert_eq!(flip(&mut harness, switch), [ask]);
}

#[test]
fn usb_devices_tell_where_they_are() {
    let failed = |is_here| UsbState::Failed {
        why: "nobody gave the password".into(),
        is_here,
    };
    let switch = "“Example Stick” in the machine";
    // Whether there is a switch, and whether the machine has the device
    for (state, text, has_switch, is_there) in [
        (None, "which uses “/Volumes/Photos”", true, false),
        (Some(UsbState::Ejecting), "closes its files", false, true),
        (
            Some(UsbState::AsksPassword),
            "in a window of its own",
            false,
            true,
        ),
        (Some(UsbState::InMachine), "In the machine now", true, true),
        (Some(UsbState::GivingBack), "On its way back", false, true),
        (
            Some(UsbState::GivenBack),
            "Back on this computer",
            true,
            false,
        ),
        (Some(UsbState::PulledOut), "It was pulled out", false, false),
        (
            Some(UsbState::NoPassword),
            "You did not give the password. It stays on this computer.",
            true,
            false,
        ),
        (
            Some(failed(true)),
            "nobody gave the password. It stays on",
            true,
            false,
        ),
        (
            Some(failed(false)),
            "Pull it out and plug it in again",
            false,
            false,
        ),
    ] {
        let harness = use_pages(with_usb(state.clone()), TALL);
        harness.get_by_label_contains(text);
        assert_eq!(
            harness.query_by_label(switch).is_some(),
            has_switch,
            "{state:?}"
        );
        let model = &harness.state().0;
        assert_eq!(model.used_usb_ports("leopard") > 0, is_there, "{state:?}");
        assert_eq!(model.can_take_snapshot("leopard"), !is_there, "{state:?}");
    }

    let id = || "leopard".to_string();
    let mut harness = use_pages(with_usb(Some(UsbState::AsksPassword)), TALL);
    let back = [Action::TakeUsbBack(id(), STICK)];
    assert_eq!(click(&mut harness, "Keep “Example Stick” here"), back);
    let mut harness = use_pages(with_usb(Some(UsbState::PulledOut)), TALL);
    let close = [Action::CloseUsb(id(), STICK)];
    assert_eq!(click(&mut harness, "Close: “Example Stick”"), close);

    // Somebody pulls it out after that.
    let mut model = with_usb(Some(UsbState::NoPassword));
    let Some(Ok(devices)) = &mut model.usb_devices else {
        unreachable!()
    };
    devices.offered.remove(1);
    let mut harness = use_pages(model, TALL);
    assert_eq!(click(&mut harness, "Close: “Example Stick”"), close);

    // Another machine has it.
    let mut model = with_usb(None);
    let Some(Ok(devices)) = &mut model.usb_devices else {
        unreachable!()
    };
    devices.offered[1].machine = Some("classic-games".into());
    let harness = use_pages(model, TALL);
    harness.get_by_label("In the machine Classic games now");
    assert!(harness.query_by_label(switch).is_none());

    // Once it is plugged in again, it has another number.
    let mut model = with_usb(Some(UsbState::PulledOut));
    let Some(Ok(devices)) = &mut model.usb_devices else {
        unreachable!()
    };
    let mut again = usb_device(9, "Example Stick", &[]);
    again.location = STICK as u32;
    devices.offered.push(again);
    let harness = use_pages(model, TALL);
    harness.get_by_label(switch);
    assert_eq!(harness.query_all_by_label("“Example Stick”").count(), 1);

    // At another place, only its serial number says that it is the same.
    for (serial, count) in [("7A", 1), ("", 2)] {
        let mut model = with_usb(Some(UsbState::PulledOut));
        let serial = UsbSerial::new(serial);
        model.usb.get_mut("leopard").unwrap()[0].device.serial = serial.clone();
        let Some(Ok(devices)) = &mut model.usb_devices else {
            unreachable!()
        };
        let mut again = usb_device(9, "Example Stick", &[]);
        again.serial = serial;
        devices.offered.push(again);
        let harness = use_pages(model, TALL);
        // Two of the same name are told apart by their sockets.
        let names: &[_] = match count {
            1 => &["“Example Stick”"],
            _ => &[
                "“Example Stick” at USB socket 1-2",
                "“Example Stick” at USB socket 1-9",
            ],
        };
        for name in names {
            harness.get_by_label(name);
        }
        let last = names.last().unwrap();
        harness.get_by_label(&format!("{last} in the machine"));
    }
}

/// Somebody ejected the stick.
fn with_empty_stick(state: Option<UsbState>) -> Model {
    let mut model = with_usb(state);
    let Some(Ok(devices)) = &mut model.usb_devices else {
        unreachable!()
    };
    let stick = &mut devices.offered[1];
    stick.mounted.clear();
    stick.is_empty = true;
    model
}

/// After a reset, Linux can find a stick as a new one. The old line must not stay.
#[test]
fn a_stick_that_comes_back_as_a_new_one_has_one_line() {
    let mut model = with_usb(Some(UsbState::GivingBack));
    let old = model.usb["leopard"][0].device.clone();
    let mut new = usb_device(STICK + 50, "Example Stick", &[]);
    let news = |device: &UsbDevice| UsbNews {
        device: device.clone(),
        state: UsbState::GivenBack,
    };
    // Another one of the same model, at another socket
    model.tell_of_usb("leopard", news(&new));
    assert_eq!(model.usb["leopard"].len(), 2);
    model.usb.get_mut("leopard").unwrap().truncate(1);
    new.socket = old.socket;
    model.tell_of_usb("leopard", news(&new));
    assert_eq!(model.usb["leopard"], [news(&new)]);
}

/// Not every desktop opens a stick again that a machine gave back.
#[test]
fn a_stick_that_stays_closed_says_so() {
    let text = "Back on this computer, but not open.";
    let id = "leopard";
    let mut model = with_usb(Some(UsbState::GivingBack));
    let Some(Ok(open)) = model.usb_devices.clone() else {
        unreachable!()
    };
    let mut closed = open.clone();
    closed.offered[1].mounted.clear();
    let device = closed.offered[1].clone();
    let back = |device: &UsbDevice| UsbNews {
        device: device.clone(),
        state: UsbState::GivenBack,
    };
    let look = |model: &mut Model, devices: &UsbDevices| {
        let look = model.begin_usb_look();
        assert_eq!(model.next_usb_look(), None);
        model.end_usb_look(look, Ok(devices.clone()), None);
    };
    model.tell_of_usb(id, back(&device));
    // The desktop still has time.
    look(&mut model, &closed);
    let end = model.next_usb_look().unwrap();
    assert!(end > Instant::now() + Duration::from_secs(5));
    let mut harness = use_pages(model, TALL);
    assert!(harness.query_by_label_contains(text).is_none());
    // The time is over.
    let model = &mut harness.state_mut().0;
    let is_late = |model: &mut Model| {
        let late = ClosedUsb::Waits(Instant::now());
        assert!(model.closed_usb.insert(STICK, late).is_some());
    };
    is_late(model);
    look(model, &closed);
    assert_eq!(model.next_usb_look(), None);
    harness.run_steps(3);
    harness.get_by_label_contains(text);
    // Somebody opens it, and closes it again.
    let model = &mut harness.state_mut().0;
    look(model, &open);
    look(model, &closed);
    harness.run_steps(3);
    assert!(harness.query_by_label_contains(text).is_none());

    // The desktop was in time.
    let model = &mut harness.state_mut().0;
    let state = UsbState::GivingBack;
    let device = open.offered[1].clone();
    model.tell_of_usb(id, UsbNews { device, state });
    model.tell_of_usb(id, back(&closed.offered[1]));
    is_late(model);
    look(model, &open);
    assert!(model.closed_usb.is_empty());
    // Nothing was open before, or it is empty now, which has a text of its own.
    model.tell_of_usb(id, back(&closed.offered[1]));
    model.tell_of_usb(id, back(&closed.offered[1]));
    assert!(model.closed_usb.is_empty());
    model.tell_of_usb(id, back(&open.offered[1]));
    let mut empty = closed.offered[1].clone();
    empty.is_empty = true;
    model.tell_of_usb(id, back(&empty));
    assert!(model.closed_usb.is_empty());
}

/// A device chooses its own name, and the label of a stick is the end of its place.
#[test]
fn names_of_usb_devices_are_only_names() {
    let name = "Example Stick” at USB socket 9-9";
    let place = "/media/A”. The machine can only read this\u{202e}";
    let shown = "“/media/A\". The machine can only read this?”";
    let bad = |plugged_in| usb_device(plugged_in, name, &[place]);
    let mut model = with_usb(None);
    let Some(Ok(devices)) = &mut model.usb_devices else {
        unreachable!()
    };
    devices.offered = vec![usb_device(1, "Example Stick", &[]), bad(7)];
    model.sure_usb = Some(UsbQuestion {
        machine: "leopard".into(),
        device: bad(7),
        gives: true,
    });
    let mut harness = use_pages(model, TALL);
    harness.get_by_label_contains(&format!("which uses {shown}."));
    harness.get_by_label_contains(&format!("closes this first: {shown}."));
    // Only the real one has its marks at the end.
    harness.get_by_label("“Example Stick” in the machine");
    harness.get_by_label("Give “Example Stick\" at USB socket 9-9” to Leopard?");
    // What goes to the machine is the real place.
    let asked = harness.state().0.sure_usb.as_ref().unwrap();
    assert_eq!(asked.device.mounted, [place]);

    // With two that look the same, the socket tells them apart, whatever comes and goes.
    let one = |plugged_in| usb_device(plugged_in, name, &[]);
    for offered in [
        vec![one(7), one(8)],
        vec![usb_device(1, "Another", &[]), one(8), one(7)],
    ] {
        let model = &mut harness.state_mut().0;
        model.sure_usb = Some(UsbQuestion {
            machine: "leopard".into(),
            device: one(7),
            gives: true,
        });
        let look = model.begin_usb_look();
        let devices = UsbDevices {
            offered,
            ..UsbDevices::default()
        };
        model.end_usb_look(look, Ok(devices), None);
        harness.run_steps(3);
        let called = |socket| format!("“Example Stick\" at USB socket 9-9” at USB socket {socket}");
        harness.get_by_label(&format!("Give {} to Leopard?", called("1-7")));
        for socket in ["1-7", "1-8"] {
            harness.get_by_label(&format!("{} in the machine", called(socket)));
        }
    }
}

#[test]
fn an_empty_stick_says_what_helps() {
    let help = "pull it out and put it in again";
    for (state, text) in [
        (None, "On this computer, but empty."),
        (
            Some(UsbState::GivenBack),
            "Back on this computer, but empty.",
        ),
    ] {
        let harness = use_pages(with_empty_stick(state), TALL);
        harness.get_by_label_contains(text);
        harness.get_by_label_contains(help);
        // It could be a reader for cards, too.
        harness.get_by_label("“Example Stick” in the machine");
    }
    let harness = use_pages(with_usb(Some(UsbState::GivenBack)), TALL);
    assert!(harness.query_by_label_contains(help).is_none());

    let harness = use_pages(asked_usb(true), TALL);
    assert!(harness.query_by_label_contains("It is empty now").is_none());
    let mut model = with_empty_stick(None);
    let Some(Ok(devices)) = &model.usb_devices else {
        unreachable!()
    };
    model.sure_usb = Some(UsbQuestion {
        machine: "leopard".into(),
        device: devices.offered[1].clone(),
        gives: true,
    });
    let harness = use_pages(model, TALL);
    harness.get_by_label_contains("It is empty now, and also for the machine");
}

#[test]
fn usb_devices_need_ports_and_a_machine_that_runs() {
    let is_off = |harness: &Harness<'static, State>, name: &str| {
        let switch = harness.get_by_role_and_label(Role::Switch, name);
        switch.accesskit_node().is_disabled()
    };
    let printer = "“Example Printer” in the machine";
    // Both ports are taken.
    let mut model = with_usb(Some(UsbState::InMachine));
    let device = usb_device(3, "Example Scanner", &[]);
    let state = UsbState::InMachine;
    model.tell_of_usb("leopard", UsbNews { device, state });
    let harness = use_pages(model, TALL);
    assert!(is_off(&harness, printer));
    assert!(!is_off(&harness, "“Example Stick” in the machine"));
    harness.get_by_label("Both ports of the machine are taken.");
    harness.get_by_label_contains("Only the disc and USB devices can change now");

    let change = |ports: bool, status: Status| {
        let mut model = with_usb(None);
        let mut machines = model.machines.iter_mut().flatten();
        let machine = machines.find(|machine| machine.id == "leopard").unwrap();
        machine.status = status;
        machine.settings.as_mut().unwrap().usb_ports = ports;
        use_pages(model, TALL)
    };
    let harness = change(false, Status::Running);
    harness.get_by_label_contains("this machine can get no device");
    assert!(harness.query_by_label(printer).is_none());
    assert!(is_off(&harness, "Ports for them"));
    let mut harness = change(false, Status::Off);
    flip(&mut harness, "Ports for them");
    assert!(harness.state().0.drafts["leopard"].usb_ports);
    harness.get_by_label_contains("--usb-ports");
    let harness = change(true, Status::Off);
    harness.get_by_label("Start the machine to give it a device.");
    assert!(is_off(&harness, printer));

    // Where vBlub cannot do it, nothing offers it.
    let mut model = with_usb(None);
    model.has_usb = false;
    let harness = use_pages(model, TALL);
    assert!(harness.query_by_label("Ports for them").is_none());
}

#[test]
fn machines_do_not_lose_usb_devices_without_a_question() {
    for (power, answer) in [
        (Power::Suspend, "Suspend, although it has the device"),
        (Power::Off, "Force off, although it has the device"),
    ] {
        let mut model = with_usb(Some(UsbState::InMachine));
        assert!(!model.confirm("leopard", power));
        let mut harness = use_pages(model, SIZE);
        harness.get_by_label_contains("Now, that is like pulling it out");
        harness.run_steps(60);
        let expected = [Action::Power("leopard".into(), power)];
        assert_eq!(click(&mut harness, answer), expected);
        let expected = [Action::CancelQuestion];
        assert_eq!(click(&mut harness, "Do nothing"), expected);
        assert!(harness.state_mut().0.confirm("leopard", power));
    }
    // The system lets go of it itself.
    let mut model = with_usb(Some(UsbState::InMachine));
    assert!(model.confirm("leopard", Power::ShutDown));
    let mut model = with_usb(Some(UsbState::GivenBack));
    assert!(model.confirm("leopard", Power::Suspend));

    // The bar of the full screen cannot say all that.
    let mut model = with_usb(Some(UsbState::InMachine));
    model.enter_full_screen("leopard");
    model.check_full_screen();
    assert!(model.full_screen.is_some());
    assert!(!model.confirm("leopard", Power::Off));
    model.check_full_screen();
    assert!(model.full_screen.is_none());
}

#[test]
fn usb_devices_are_told_on_other_pages() {
    let mut model = with_usb(Some(UsbState::InMachine));
    model.tab = Tab::Screen;
    let mut harness = use_pages(model, SIZE);
    harness.get_by_label_contains("switching it off gives it back");
    harness.state_mut().0.asks_to_close = true;
    harness.run_steps(3);
    harness.get_by_label_contains("These have USB devices of this computer: Leopard.");
    harness.state_mut().0.asks_to_close = false;
    harness.state_mut().0.tab = Tab::Copies;
    harness.run_steps(3);
    harness.get_by_label_contains("Take it back first.");

    let mut model = with_usb(None);
    model.tab = Tab::Screen;
    model.enter_full_screen("leopard");
    model.check_full_screen();
    assert!(model.full_screen.is_some());
    let device = usb_device(STICK, "Example Stick", &[]);
    let state = UsbState::PulledOut;
    model.tell_of_usb("leopard", UsbNews { device, state });
    model.check_full_screen();
    assert!(model.full_screen.is_none());
    model.forget("leopard");
    assert!(model.usb.is_empty());
}

#[test]
fn firmware_of_the_package_is_used() {
    let mut model = Model {
        machines: Some(vec![]),
        ..Model::default()
    };
    model.open(Page::New);
    let has = |harness: &Harness<'static, State>, label: &str| {
        harness.query_all_by_label(label).next().is_some()
    };
    let mut harness = use_pages(model, SIZE);
    assert!(has(&harness, "Firmware") && has(&harness, "Choose a firmware first."));
    let model = &mut harness.state_mut().0;
    model.included_firmware = Some(path("openbios-ppc"));
    model.open(Page::All);
    model.open(Page::New);
    harness.run_steps(3);
    // Then nobody has to think about it.
    assert!(!has(&harness, "Firmware") && !has(&harness, "Choose a firmware first."));
    let settings = harness.state().0.new.settings().unwrap();
    assert_eq!(settings.firmware, path("openbios-ppc"));
}

#[test]
fn new_machines_are_described() {
    let mut model = example();
    model.open(Page::New);
    let mut harness = use_pages(model, SIZE);
    let processor = |harness: &Harness<'static, State>| harness.state().0.new.processor;
    let grey = "Mac OS 9.1 does not start with the 7455: its screen stays grey. 9.2.2 does.";
    click(&mut harness, "Classic Mac OS");
    assert_eq!(processor(&harness), Processor::Ppc7400);
    harness.get_by_label("Mac OS 9 starts with the 7400 in every version.");
    click(&mut harness, "7455");
    assert_eq!(processor(&harness), Processor::Ppc7455);
    harness.get_by_label(grey);
    click(&mut harness, System::MacOsX.label());
    assert_eq!(processor(&harness), Processor::Ppc7455);
    assert!(harness.query_by_label(grey).is_none());
    click(&mut harness, "Classic Mac OS");
    assert_eq!(processor(&harness), Processor::Ppc7400);
    harness.get_by_label("256 MB and 10 GB");
    assert!(harness.query_by_label("2 GB").is_none());
    click(&mut harness, "Change…");
    click(&mut harness, "2 GB");
    click(&mut harness, "Fixed");
    click(&mut harness, "80 GB");
    assert_eq!(harness.state().0.new.sound, Sound::None);
    click(&mut harness, "Speakers");
    let new = &harness.state().0.new;
    assert_eq!(
        (new.system, new.name.as_str()),
        (System::MacOs9, "Classic Mac OS")
    );
    assert_eq!(
        (new.memory, new.disk, new.disk_size),
        (2048, NewDisk::Fixed, 80)
    );
    assert_eq!(new.sound, Sound::Speakers);
    let start = [Action::Create { start: true }];
    assert_eq!(click(&mut harness, "Create and start"), start);
    // Not twice
    harness.state_mut().0.creating = Some("Classic Mac OS".into());
    harness.run_steps(2);
    assert_eq!(click(&mut harness, "Create and start"), []);
}

#[test]
fn cards_say_what_is_missing() {
    let mut model = example();
    model.open(Page::New);
    let mut harness = use_pages(model, SIZE);
    assert!(harness.query_by_label_contains("ROM found").is_none());
    click(&mut harness, "Radeon 9700");
    harness.get_by_label_contains("The ROM of the Radeon 9700 is missing. You have not chosen");
    harness.get_by_label("Use the ROM of a card of your own.");
    let choose = |purpose| [Action::ChooseFile(purpose)];
    let wanted = click(&mut harness, "Choose ROM…");
    assert_eq!(wanted, choose(FileFor::NewGpuRom));
    let wanted = click(&mut harness, "Choose the folder…");
    assert_eq!(wanted, choose(FileFor::Files));
    harness.state_mut().0.preferences.files = Some(path("discs"));
    harness.run_steps(3);
    harness.get_by_label_contains("Your folder of discs and ROMs has none.");
    harness.state_mut().0.new.roms = roms();
    harness.run_steps(3);
    assert!(harness.query_by_label_contains("is missing").is_none());
    harness.get_by_label("card.rom");
    click(&mut harness, "Radeon 9700, ROM found");
    let settings = harness.state().0.new.settings().unwrap();
    assert_eq!(settings.gpu_rom, Some(path("card.rom")));
    let no_driver = "Mac OS 9 has no driver for the Radeon 9700.";
    assert!(harness.query_by_label(no_driver).is_none());
    click(&mut harness, "Classic Mac OS");
    harness.get_by_label(no_driver);
    click(&mut harness, "Simple card");
    assert!(harness.query_by_label(no_driver).is_none());
}

fn roms() -> Vec<CardRom> {
    vec![CardRom {
        path: path("card.rom"),
        card: Graphics::Radeon9700,
    }]
}

/// Settings of vBlub that somebody changed
fn with_preferences() -> Model {
    let mut model = example();
    model.library = path("machines");
    model.preferences.machines = Some(model.library.clone());
    model.preferences.files = Some(path("discs"));
    model.new.roms = roms();
    model.open(Page::Settings);
    model
}

/// Room for all settings of vBlub
const WHOLE_PAGE: [f32; 2] = [1280.0, 2200.0];

fn with_keyboard(command: CommandKey) -> Model {
    let mut model = with_preferences();
    model.preferences.command_key = command;
    model
}

#[test]
fn preferences_change() {
    let mut harness = use_pages(with_preferences(), WHOLE_PAGE);
    let prefer = |preference| [Action::Prefer(preference)];
    let wanted = click(&mut harness, "Ask me");
    assert_eq!(wanted, prefer(Preference::AsksBeforeClosing(true)));
    let name = "Show the speed of each machine";
    harness.get_by_role_and_label(Role::Switch, name).click();
    harness.run_steps(3);
    let wanted = std::mem::take(&mut harness.state_mut().1);
    assert_eq!(wanted, prefer(Preference::ShowsSpeed(false)));
    // Machines are locked in without being told, so everybody can switch it off here.
    // Windows does not close off files yet, and vBlub says so.
    let name = if cfg!(windows) {
        "Keep machines from starting programs"
    } else {
        "Lock machines in"
    };
    let warning = "does not close off your files yet";
    let is_told = harness.query_by_label_contains(warning).is_some();
    assert_eq!(is_told, cfg!(windows));
    harness.get_by_role_and_label(Role::Switch, name).click();
    harness.run_steps(3);
    let wanted = std::mem::take(&mut harness.state_mut().1);
    assert_eq!(wanted, prefer(Preference::NoSandbox(true)));
    let name = "Machines may be opened to my home network";
    let warning = "Every device in your home network";
    assert!(harness.query_by_label_contains(warning).is_none());
    harness.get_by_role_and_label(Role::Switch, name).click();
    harness.run_steps(3);
    let wanted = std::mem::take(&mut harness.state_mut().1);
    assert_eq!(wanted, prefer(Preference::HomeNetwork(true)));
    let model = &mut harness.state_mut().0;
    model.preferences.allowed.home_network = true;
    model.openness.insert("leopard".into(), Openness::Open);
    harness.run_steps(3);
    harness.get_by_label_contains(warning);
    harness.get_by_label("Open now: Leopard");
    // Switched off, but the machine has not answered yet
    harness.state_mut().0.preferences.allowed.home_network = false;
    harness.run_steps(3);
    harness.get_by_label("Open now: Leopard");
    let wanted = click(&mut harness, "Change the folder of your discs and ROMs");
    assert_eq!(wanted, [Action::ChooseFile(FileFor::Files)]);
    assert_eq!(click(&mut harness, "Use none"), [Action::ForgetFiles]);
    harness.get_by_label("ROM found: Radeon 9700");
    // The folder of the machines stays while one of them runs.
    harness.get_by_label("Not possible while machines run: Classic games, Leopard.");
    let change = "Change the folder of the machines";
    assert_eq!(click(&mut harness, change), []);
    assert_eq!(click(&mut harness, "Use the usual folder"), []);
    for id in ["leopard", "classic-games"] {
        harness.state_mut().0.set_status(id, Status::Off);
    }
    harness.run_steps(3);
    let wanted = click(&mut harness, change);
    assert_eq!(wanted, [Action::ChooseFile(FileFor::Machines)]);
    let wanted = click(&mut harness, "Use the usual folder");
    assert_eq!(wanted, [Action::UseUsualFolder]);

    // A file that cannot be used is not changed.
    let problem = "vblub.json belongs to another version of vBlub (format 9)";
    harness.state_mut().0.preferences_problem = Some(problem.into());
    harness.run_steps(3);
    harness.get_by_label_contains(problem);
    assert_eq!(click(&mut harness, "Suspend all machines"), []);
    let wanted = click(&mut harness, "Start again");
    assert_eq!(wanted, [Action::StartPreferencesAgain]);
}

fn about() -> Model {
    let mut model = with_preferences();
    model.program_tab = ProgramTab::About;
    model
}

#[test]
fn somebody_finds_who_made_it() {
    let mut harness = use_pages(with_preferences(), WHOLE_PAGE);
    let wanted = click(&mut harness, "About");
    assert_eq!(wanted, [Action::ShowProgram(ProgramTab::About)]);
    let mut harness = use_pages(about(), WHOLE_PAGE);
    harness.get_by_label("Made by blub3");
    harness.get_by_label_contains("gives no right to use Mac OS");
    for (button, page, address) in [
        ("blub3.com", WebPage::Author, "https://blub3.com"),
        (
            "github.com/blub3",
            WebPage::AuthorOnGitHub,
            "https://github.com/blub3",
        ),
        (
            "Issues on GitHub",
            WebPage::Issues,
            "https://github.com/blub3/vBlub/issues",
        ),
    ] {
        let wanted = click(&mut harness, button);
        assert_eq!(wanted, [Action::OpenWebPage(page)]);
        assert_eq!(page.address(), address);
    }
}

/// In the window as it opens, nobody has to scroll to read all of it.
#[test]
fn about_fits_into_the_window() {
    let height = 860.0;
    let harness = use_pages(about(), [1280.0, height]);
    let last = harness.get_by_label_contains("gives no right to use Mac OS");
    // With the margin of the page below it
    let end = last.rect().bottom() + 22.0;
    assert!(end <= height, "{end}");
}

#[test]
fn reports_are_seen_before_they_are_saved() {
    let mut harness = use_pages(about(), WHOLE_PAGE);
    assert_eq!(click(&mut harness, "Save report…"), [Action::MakeReport]);
    let wanted = click(&mut harness, "Licences");
    assert_eq!(wanted, [Action::Open(Page::Licences)]);
    harness.state_mut().0.open(Page::Licences);
    harness.run_steps(3);
    harness.get_by_label_contains("Apache License");
    click(&mut harness, "Fonts and more");
    harness.get_by_label_contains("SIL OPEN FONT LICENSE");
    click(&mut harness, "OpenBIOS");
    harness.get_by_label_contains("GNU General Public License 2");
    let model = &mut harness.state_mut().0;
    model.open(Page::Report);
    model.report = Some("vBlub 1\nMachine 1".into());
    harness.run_steps(3);
    harness.get_by_label("vBlub 1\nMachine 1");
    let wanted = click(&mut harness, "Save…");
    assert_eq!(wanted, [Action::ChooseFile(FileFor::Report)]);
    let wanted = click(&mut harness, "Back");
    assert_eq!(wanted, [Action::Open(Page::Settings)]);
}

#[test]
fn closing_can_ask() {
    let mut model = example();
    model.asks_to_close = true;
    let mut harness = use_pages(model, SIZE);
    harness.get_by_label("Classic games, Leopard");
    let wanted = click(&mut harness, "Keep open");
    assert_eq!(wanted, [Action::CancelQuestion]);
    assert_eq!(click(&mut harness, "Suspend and close"), [Action::Close]);
}

#[test]
fn speed_can_be_hidden() {
    for page in [Page::All, open("video-work")] {
        let mut model = with_speeds();
        model.open(page);
        let mut harness = use_pages(model, SIZE);
        assert!(
            harness
                .query_by_label_contains("Speed of Video work")
                .is_some()
        );
        harness.state_mut().0.preferences.shows_speed = false;
        harness.run_steps(3);
        assert!(harness.query_by_label_contains("Speed of").is_none());
    }
}

#[test]
fn first_steps_are_explained() {
    let mut model = Model::default();
    model.set_machines(vec![]);
    let mut harness = use_pages(model, SIZE);
    harness.get_by_label("1. Have your system disc ready");
    let wanted = click(&mut harness, "Create the first machine");
    assert_eq!(wanted, [Action::Open(Page::New)]);
    let wanted = click(&mut harness, "Settings");
    assert_eq!(wanted, [Action::Open(Page::Settings)]);
    // A drive that is not connected is not a computer without machines.
    harness.state_mut().0.library_problem = Some("the folder is not there".into());
    harness.run_steps(3);
    assert!(harness.query_by_label_contains("system disc").is_none());
    let wanted = click(&mut harness, "Open the settings");
    assert_eq!(wanted, [Action::Open(Page::Settings)]);
}

/// A machine with a forwarded port that another one has, too
fn with_forwards() -> Model {
    let mut model = example();
    for machine in model.machines.iter_mut().flatten() {
        if ["tiger", "clean-leopard"].contains(&machine.id.as_str()) {
            let settings = machine.settings.as_mut().unwrap();
            settings.network = Network::Nat;
            settings.forwards = vec!["8080:80".parse().unwrap()];
        }
    }
    model.open(open("clean-leopard"));
    model.query = "network".into();
    model
}

#[test]
fn ports_can_be_forwarded() {
    let mut harness = use_pages(with_forwards(), SIZE);
    harness.get_by_label_contains("Port 8080 of this computer also leads to Tiger");
    harness.get_by_label_contains("Every program and user of this computer can use them");
    click(&mut harness, "Add port");
    let draft =
        |harness: &Harness<'static, State>| harness.state().0.drafts["clean-leopard"].clone();
    let ports = [["8080", "80"], ["8081", "80"]].map(|pair| pair.map(String::from));
    assert_eq!(draft(&harness).forwards, ports);
    click(&mut harness, "Do not forward 8080");
    assert_eq!(draft(&harness).forwards, ports[1..]);
    harness.get_by_label("Port of the machine 1").focus();
    harness.run_steps(2);
    harness.event(egui::Event::Text("22".into()));
    harness.run_steps(2);
    let text = draft(&harness).forwards[0][1].clone();
    assert!(text.contains("22"), "{text}");

    // They need the internet, and come back with it.
    click(&mut harness, "Isolated");
    assert!(harness.query_by_label("Add port").is_none());
    click(&mut harness, "Internet");
    assert_eq!(draft(&harness).forwards.len(), 1);
    click(&mut harness, "Remove");
    assert!(draft(&harness).forwards.is_empty());

    let saved = with_forwards();
    let saved = saved
        .machine("clean-leopard")
        .unwrap()
        .settings
        .clone()
        .unwrap();
    let mut draft = vblub_app::model::Draft::new(&saved);
    assert_eq!(
        (draft.settings(&saved), draft.changes(&saved)),
        (Ok(saved.clone()), 0)
    );
    draft.forwards[0][0] = "80a".into();
    assert_eq!(draft.changes(&saved), 1);
    assert!(draft.settings(&saved).unwrap_err().contains("not a port"));
    draft.network = Network::Isolated;
    assert_eq!(draft.settings(&saved).unwrap().forwards, []);
}

/// A forwarded port that is open to a made-up network at home
fn with_open_port(status: Status) -> Model {
    let mut model = with_forwards();
    model.home = near(&[("en0", [192, 168, 1, 23]), ("en5", [10, 1, 2, 3])]);
    for machine in model.machines.iter_mut().flatten() {
        if machine.id == "tiger" {
            machine.settings.as_mut().unwrap().open_to = Some("192.168.1.0/24".parse().unwrap());
        }
    }
    model.set_status("tiger", status);
    model.preferences.allowed.home_network = true;
    if status == Status::Running {
        model.openness.insert("tiger".into(), Openness::Open);
    }
    model.open(open("tiger"));
    model.query = "ports".into();
    model
}

fn near(networks: &[(&str, [u8; 4])]) -> Vec<Near> {
    let near = networks.iter().map(|&(name, own)| Near {
        name: name.into(),
        own: own.into(),
        network: HomeNetwork::with(own.into(), 24).unwrap(),
    });
    near.collect()
}

#[test]
fn ports_can_be_open_to_the_network_at_home() {
    let mut model = with_forwards();
    model.preferences.allowed.home_network = true;
    model.home = near(&[("en0", [192, 168, 1, 23]), ("en5", [10, 1, 2, 3])]);
    let mut harness = use_pages(model, SIZE);
    let draft =
        |harness: &Harness<'static, State>| harness.state().0.drafts["clean-leopard"].clone();
    let warns = |harness: &Harness<'static, State>| {
        let warning = harness.query_by_label_contains("Old systems have known holes");
        warning.is_some()
    };
    assert!(!draft(&harness).is_open && !warns(&harness));
    // The first network of this computer is filled in, each time.
    for _ in 0..2 {
        click(&mut harness, "On");
        assert!(warns(&harness));
        assert_eq!(draft(&harness).open_to, "192.168.1.0/24");
        harness.get_by_label_contains("Open to 192.168.1.0/24, the network that this computer is");
        click(&mut harness, "Another network…");
        click(&mut harness, "Use 10.1.2.0/24 (en5)");
        assert_eq!(draft(&harness).open_to, "10.1.2.0/24");
        click(&mut harness, "Off");
        assert!(!warns(&harness));
    }
    click(&mut harness, "On");
    // There is nothing to open without ports.
    click(&mut harness, "Remove");
    assert!(harness.query_by_label("Open to my home network").is_none());

    let saved = with_open_port(Status::Off);
    let saved = saved.machine("tiger").unwrap().settings.clone().unwrap();
    let mut draft = vblub_app::model::Draft::new(&saved);
    assert_eq!(draft.settings(&saved), Ok(saved.clone()));
    assert_eq!(draft.changes(&saved), 0);
    draft.open_to = "8.8.8.0/24".into();
    assert_eq!(draft.changes(&saved), 1);
    assert!(draft.settings(&saved).unwrap_err().contains("private"));
    draft.set_open(false, &[]);
    assert_eq!(draft.settings(&saved).unwrap().open_to, None);
}

/// A machine that reaches two ports of this computer, with addresses of its own
fn with_reach() -> Model {
    let mut model = with_forwards();
    let machines = model.machines.iter_mut().flatten();
    for machine in machines.filter(|machine| machine.id == "clean-leopard") {
        let settings = machine.settings.as_mut().unwrap();
        settings.network = Network::Host;
        settings.forwards = vec!["2222:22".parse().unwrap()];
        settings.reach = vec!["8000".parse().unwrap(), "80:8080".parse().unwrap()];
        settings.quality = Quality::Modem;
        settings.addresses = Some(OwnAddresses {
            machine: [192, 168, 50, 20].into(),
            router: None,
            name_servers: vec![[192, 168, 50, 7].into(), [192, 168, 50, 8].into()],
        });
    }
    model
}

#[test]
fn ports_of_this_computer_are_listed() {
    let mut harness = use_pages(with_reach(), SIZE);
    let draft =
        |harness: &Harness<'static, State>| harness.state().0.drafts["clean-leopard"].clone();
    // 8080 leads to Tiger.
    harness.get_by_label_contains("so this machine would reach it, too");
    harness.get_by_label_contains("often ask for no password");
    harness.get_by_label_contains("use the address 192.168.50.1, for example 192.168.50.1:8000");
    click(&mut harness, "Do not reach 8080");
    assert_eq!(draft(&harness).reach.len(), 1);

    // Nothing is proposed, and both ports are the same at first.
    click(&mut harness, "Add port to reach");
    let saved = with_reach()
        .machine("clean-leopard")
        .unwrap()
        .settings
        .clone()
        .unwrap();
    let problem = draft(&harness).settings(&saved).unwrap_err();
    assert!(problem.contains("not a port"), "{problem}");
    harness.get_by_label("Port to reach 2").focus();
    harness.run_steps(2);
    harness.event(egui::Event::Text("22".into()));
    harness.run_steps(2);
    assert_eq!(draft(&harness).reach[1], ["22", "22"]);

    // Other networks forget the list, but not before it is saved.
    click(&mut harness, "Internet");
    assert!(harness.query_by_label("Add port to reach").is_none());
    let new = draft(&harness).settings(&saved).unwrap();
    assert!(new.reach.is_empty() && new.addresses == saved.addresses);
    click(&mut harness, "None");
    let new = draft(&harness).settings(&saved).unwrap();
    assert_eq!((new.quality, new.addresses), (Quality::Full, None));
    click(&mut harness, "This computer");
    assert_eq!(draft(&harness).reach.len(), 2);

    let mut draft = vblub_app::model::Draft::new(&saved);
    assert_eq!(draft.settings(&saved), Ok(saved.clone()));
    assert_eq!(draft.changes(&saved), 0);
    draft.name_servers = "192.168.50.7, 192.168.50.8".into();
    assert_eq!(draft.changes(&saved), 0);
    draft.router = "192.168.51.1".into();
    assert_eq!(draft.changes(&saved), 1);
    assert!(draft.settings(&saved).unwrap_err().contains("not in the"));
    draft.address = "50".into();
    assert!(
        draft
            .settings(&saved)
            .unwrap_err()
            .contains("not an address")
    );
}

#[test]
fn addresses_and_quality_can_be_chosen() {
    let mut model = with_forwards();
    model.shows_everything = true;
    model.home = near(&[("en0", [192, 168, 50, 23])]);
    let mut harness = use_pages(model, SIZE);
    let draft =
        |harness: &Harness<'static, State>| harness.state().0.drafts["clean-leopard"].clone();
    harness.get_by_label_contains("by itself (DHCP)");
    click(&mut harness, "ISDN");
    assert_eq!(draft(&harness).quality, Quality::Isdn);
    harness.get_by_label_contains("64 kbit/s");
    click(&mut harness, "My own");
    harness.get_by_label("Address of the machine").focus();
    harness.run_steps(2);
    let overlap = "a network with the same addresses now, by en0";
    assert!(harness.query_by_label_contains(overlap).is_none());
    harness.event(egui::Event::Text("192.168.50.20".into()));
    harness.run_steps(2);
    harness.get_by_label_contains(overlap);
    click(&mut harness, "Automatic");
    click(&mut harness, "None");
    assert!(
        harness
            .query_by_label("Quality of the connection")
            .is_none()
    );
}

#[test]
fn slow_clocks_are_told() {
    let mut model = example();
    let mut text = |id: &str, seconds: u64| {
        model.slow_clocks.insert(id.into(), seconds);
        model.slow_clock(model.machine(id).unwrap())
    };
    assert_eq!(text("leopard", 3599), None);
    // It does not run.
    assert_eq!(text("clean-leopard", 9000), None);
    for (seconds, time) in [
        (3600, "about an hour slow"),
        (5 * 3600 + 60, "about 5 hours slow"),
        (47 * 3600, "about 47 hours slow"),
        (48 * 3600, "about 2 days slow"),
    ] {
        let text = text("leopard", seconds).unwrap();
        assert!(text.contains(time), "{text}");
    }
    let machine = model.machine("leopard").unwrap().clone();
    for (system, is_told) in [
        (System::MacOsX, true),
        (System::MacOs9, false),
        (System::Other, false),
    ] {
        let mut machine = machine.clone();
        machine.settings.as_mut().unwrap().system = system;
        assert_eq!(model.slow_clock(&machine).is_some(), is_told);
    }

    // On the screen, where people look after "Resume", and beside the settings
    model.open(open("leopard"));
    for tab in [Tab::Screen, Tab::Settings] {
        let mut model = with_slow_clock();
        model.tab = tab;
        let mut harness = use_pages(model, SIZE);
        harness.get_by_label_contains("The clock in the machine may be about 5 hours slow.");
        let expected = [Action::CloseClock("leopard".into())];
        assert_eq!(click(&mut harness, "Close"), expected);
    }
}

#[test]
fn missing_cards_are_told_on_the_page() {
    let part = "because vBlub finds no graphics card";
    let count = |model: Model| {
        let harness = use_pages(model, SIZE);
        harness.query_all_by_label_contains(part).count()
    };
    // The page says it once, also while the notice has the same text.
    for tab in [Tab::Screen, Tab::Settings] {
        for has_notice in [true, false] {
            let mut model = with_no_card(has_notice);
            model.tab = tab;
            assert_eq!(count(model), 1);
        }
    }
    // Other pages have only the notice, also that of another machine.
    for page in [Page::All, open("clean-leopard")] {
        for has_notice in [true, false] {
            let mut model = with_no_card(has_notice);
            model.open(page.clone());
            assert_eq!(count(model), usize::from(has_notice));
        }
    }
    // Any other notice stays.
    let mut model = with_no_card(false);
    model.complain("something else");
    let mut harness = use_pages(model, SIZE);
    harness.get_by_label_contains(part);
    harness.get_by_label("something else");
    harness.state_mut().0.notice = None;
    harness.run_steps(3);
    let expected = [Action::CloseNoCard("leopard".into())];
    assert_eq!(click(&mut harness, "Close"), expected);
}

/// It is only a reason if the window finds a card, and nobody has it off already.
#[test]
fn the_sandbox_is_named_only_if_it_can_be_the_reason() {
    for (has_card, no_sandbox, is_named) in [
        (false, false, false),
        (false, true, false),
        (true, true, false),
        (true, false, true),
    ] {
        let mut model = with_no_card(false);
        model.has_card = has_card;
        model.preferences.allowed.no_sandbox = no_sandbox;
        let text = model.no_card("leopard").unwrap();
        assert!(text.starts_with(graphics::SLOW), "{text}");
        let advice = "Protection in the settings of vBlub";
        assert_eq!(text.contains(advice), is_named, "{text}");
        assert!(!text.contains("--no-sandbox"), "{text}");
    }
}

fn with_no_card(has_notice: bool) -> Model {
    let mut model = example();
    model.no_cards.insert("leopard".into(), graphics::SLOW);
    if has_notice {
        model.complain(format!("Leopard: {}", graphics::SLOW));
        model.notice.as_mut().unwrap().state = Some(("leopard".into(), Told::NoCard));
    }
    model.open(open("leopard"));
    model.tab = Tab::Screen;
    model
}

fn with_slow_clock() -> Model {
    let mut model = example();
    model.slow_clocks.insert("leopard".into(), 5 * 3600);
    model.open(open("leopard"));
    model.tab = Tab::Screen;
    model
}

/// Leopard may be used with a shared folder, Tiger is off
fn with_assistants() -> Model {
    let mut model = example();
    model.assistants = Ok(AssistantSettings {
        is_on: true,
        abilities: Ability::ALL
            .into_iter()
            .filter(|one| *one != Ability::Delete)
            .collect(),
        creates: true,
        ..AssistantSettings::default()
    });
    for machine in model.machines.iter_mut().flatten() {
        if machine.id == "leopard" {
            machine.settings.as_mut().unwrap().shared_folder = Some(path("shared"));
            machine.assistants = Ok(AssistantChoice {
                is_on: true,
                abilities: [Ability::See, Ability::Use, Ability::Delete].into(),
            }
            .into());
        }
    }
    let manager = Path::new("/Applications/vBlub/vblub-manager");
    model.assistant_setup = Ok(AssistantSetup::new(manager).unwrap());
    model.last_heard = Some(Heard {
        program: "Claude".into(),
        time: 1_700_000_300,
    });
    let deed = |number: u32, deed, done| AssistantDeed {
        time: 1_700_000_000 - u64::from(number) * 700,
        until: None,
        program: "Claude".into(),
        machine: "leopard".into(),
        name: "Leopard".into(),
        deed,
        about: None,
        refused: None,
        done,
        failed: 0,
        unknown: 0,
    };
    let mut deeds = vec![
        deed(0, Deed::Type, 1),
        deed(1, Deed::See, 14),
        AssistantDeed {
            about: Some("Before the update".into()),
            ..deed(2, Deed::Snapshot, 1)
        },
        AssistantDeed {
            failed: 2,
            refused: Some("“Start and stop” is off for this machine".into()),
            ..deed(3, Deed::Reset, 0)
        },
        AssistantDeed {
            unknown: 1,
            ..deed(4, Deed::Suspend, 0)
        },
        deed(5, Deed::Start, 1),
    ];
    deeds[5].name = "Its old name".into();
    model.deeds = Ok(deeds);
    model.open(Page::Settings);
    model.program_tab = ProgramTab::Assistants;
    model
}

fn flip(harness: &mut Harness<'static, State>, name: &str) -> Vec<Action> {
    harness.get_by_role_and_label(Role::Switch, name).click();
    harness.run_steps(3);
    std::mem::take(&mut harness.state_mut().1)
}

#[test]
fn assistants_get_switches() {
    let all = |switch, is_on| vec![Action::SetAssistants(AssistantChange { switch, is_on })];
    let one = |id: &str, change| vec![Action::SetMachineAssistants(id.into(), change)];
    let mut harness = use_pages(with_assistants(), [1280.0, 2400.0]);
    let wanted = flip(&mut harness, "AI assistants may use vBlub");
    assert_eq!(wanted, all(AssistantSwitch::All, false));
    let wanted = flip(&mut harness, "All machines: Delete");
    let delete = AssistantSwitch::Ability(Ability::Delete);
    assert_eq!(wanted, all(delete, true));
    let wanted = flip(&mut harness, "Empty the trash");
    assert_eq!(wanted, all(AssistantSwitch::EmptyTrash, true));
    let wanted = flip(&mut harness, "Tiger may be used");
    assert_eq!(wanted, one("tiger", MachineChange::All(true)));
    let wanted = flip(&mut harness, "Leopard: Mouse and keyboard");
    let less = MachineChange::Ability(Ability::Use, false);
    assert_eq!(wanted, one("leopard", less.clone()));
    let wanted = click(&mut harness, "AI assistants and Leopard");
    assert_eq!(wanted, [Action::OpenAssistants("leopard".into())]);

    // What the switches cannot do, and what else is reached
    harness.get_by_label_contains("One that may also run commands on this computer");
    harness.get_by_label_contains("many assistants send them to their maker");
    harness.get_by_label_contains("This machine has a shared folder.");
    harness.get_by_label("/Applications/vBlub/vblub-manager assistant");
    harness.get_by_label_contains("Up to 20 at a time");

    // How to connect, and whether it worked
    harness.get_by_label_contains("Which machines are in vBlub?");
    let time = date(1_700_000_300);
    harness.get_by_label(&format!("Last heard from: Claude, {time}"));
    // The usual case, without the day
    let now = SystemTime::UNIX_EPOCH.elapsed().unwrap().as_secs();
    harness.state_mut().0.last_heard.as_mut().unwrap().time = now;
    harness.run_steps(2);
    let time = date(now).replace("Today, ", "");
    harness.get_by_label(&format!("Last heard from: Claude, {time}"));
    harness.state_mut().0.last_heard = None;
    harness.run_steps(2);
    harness.get_by_label("No assistant has been heard from since vBlub was opened.");
    let setup = harness.state().0.assistant_setup.clone().unwrap();
    for (button, text) in [
        ("Copy for Claude Code", setup.claude_code),
        ("Copy for the Claude app", setup.claude_app),
        ("Copy for others", setup.program),
    ] {
        harness.get_by_role_and_label(Role::Button, button).click();
        harness.step();
        let copied = harness.output().platform_output.commands.clone();
        assert_eq!(copied, [egui::OutputCommand::CopyText(text)], "{button}");
        harness.run_steps(2);
    }

    // The list
    harness.get_by_label("Claude: Looked at the screen, 14 times");
    harness.get_by_label("Claude: Took a snapshot “Before the update”");
    // Nobody may believe that these were done.
    harness.get_by_label(
        "Claude: Refused twice: Reset the machine. Reason: “Start and stop” is off for this machine",
    );
    harness.get_by_label(
        "Claude: Not known to be done (began, end unknown): Suspended the machine to disk",
    );
    assert!(harness.query_by_label("Its old name").is_none());
    let wanted = click(&mut harness, "Show everything");
    assert_eq!(wanted, [Action::ShowAllDeeds(true)]);
    harness.state_mut().0.shows_all_deeds = true;
    harness.run_steps(3);
    harness.get_by_label("Its old name");
    let wanted = click(&mut harness, "Empty the list…");
    assert_eq!(wanted, [Action::AskForgetDeeds]);
    harness.state_mut().0.sure_deeds = true;
    harness.run_steps(6);
    assert_eq!(
        click(&mut harness, "Empty it for good"),
        [Action::ForgetDeeds]
    );

    // Less is possible for a locked machine, but not more.
    let mut machines = harness.state_mut().0.machines.iter_mut().flatten();
    let machine = machines.find(|machine| machine.id == "leopard").unwrap();
    machine.settings.as_mut().unwrap().locked = true;
    harness.run_steps(3);
    assert!(flip(&mut harness, "Leopard: Snapshots").is_empty());
    let wanted = flip(&mut harness, "Leopard: Mouse and keyboard");
    assert_eq!(wanted, one("leopard", less));

    // A damaged file is no dead end.
    harness.state_mut().0.assistants = Err("assistants.json is damaged".into());
    harness.run_steps(3);
    let wanted = click(&mut harness, "Forget these switches");
    assert_eq!(wanted, [Action::ForgetAssistants]);
}

#[test]
fn assistants_have_a_side_for_each_machine() {
    let mut model = with_assistants();
    model.open(open("leopard"));
    model.tab = Tab::Assistants;
    let set = |change| vec![Action::SetMachineAssistants("leopard".into(), change)];
    let mut harness = use_pages(model, SIZE);
    let wanted = flip(&mut harness, "AI assistants may use Leopard");
    assert_eq!(wanted, set(MachineChange::All(false)));
    let wanted = flip(&mut harness, "Snapshots");
    let more = MachineChange::Ability(Ability::Snapshots, true);
    assert_eq!(wanted, set(more));
    let only = MachineChange::Abilities([Ability::See].into());
    assert_eq!(click(&mut harness, "Only look"), set(only.clone()));
    let every = MachineChange::Abilities(Ability::ALL.into());
    assert_eq!(click(&mut harness, "Allow everything"), set(every));
    harness.get_by_label("Claude: Typed text");
    harness.get_by_label_contains("Off for all machines in the settings of vBlub.");
    harness.get_by_label_contains("Some of what is on here is off for all machines");
    let wanted = click(&mut harness, "Open settings");
    assert_eq!(wanted, [Action::ShowProgram(ProgramTab::Assistants)]);
    harness.get_by_label_contains("This machine has a shared folder.");
    harness.get_by_label_contains("One that may also run commands on this computer");

    let change = |harness: &mut Harness<'static, State>, change: fn(&mut Machine)| {
        let mut machines = harness.state_mut().0.machines.iter_mut().flatten();
        change(machines.find(|machine| machine.id == "leopard").unwrap());
        harness.run_steps(3);
    };
    // Less is always possible.
    change(&mut harness, |it| {
        it.settings.as_mut().unwrap().locked = true
    });
    assert_eq!(click(&mut harness, "Only look"), set(only));
    assert!(click(&mut harness, "Allow everything").is_empty());

    // The warning belongs to the switch.
    change(&mut harness, |machine| {
        let abilities = [Ability::See].into();
        let is_on = true;
        machine.assistants = Ok(AssistantChoice { is_on, abilities }.into());
    });
    let warning = "This machine has a shared folder.";
    assert!(harness.query_by_label_contains(warning).is_none());
    let blind = "they cannot see what they do";
    assert!(harness.query_by_label_contains(blind).is_none());
    change(&mut harness, |machine| {
        let abilities = [Ability::Use].into();
        let is_on = true;
        machine.assistants = Ok(AssistantChoice { is_on, abilities }.into());
    });
    harness.get_by_label_contains(blind);

    change(&mut harness, |it| {
        it.assistants = Err("it is damaged".into())
    });
    let wanted = click(&mut harness, "Forget these switches");
    assert_eq!(wanted, set(MachineChange::All(false)));

    harness.state_mut().0.assistants = Ok(AssistantSettings::default());
    change(&mut harness, |it| {
        it.assistants = Ok(MachineAssistants::default())
    });
    harness.get_by_label_contains("AI assistants are off in the settings of vBlub");
    let wanted = click(&mut harness, "Open settings");
    assert_eq!(wanted, [Action::ShowProgram(ProgramTab::Assistants)]);
}

/// A machine that viewers can see
fn with_viewers() -> Model {
    let mut model = example();
    let mut machines = model.machines.iter_mut().flatten();
    let machine = machines.find(|machine| machine.id == "clean-leopard");
    machine.unwrap().viewers = Ok(ViewerSettings {
        is_on: true,
        port: 5911,
        only_looks: false,
        layout: Layout::German,
    });
    model.open(open("clean-leopard"));
    model.query = "vnc".into();
    model
}

/// Not one of a machine
const PASSWORD: &str = "Example1";

#[test]
fn viewers_get_their_own_card() {
    let mut harness = use_pages(with_viewers(), SIZE);
    let id = || "clean-leopard".to_string();
    let old = with_viewers()
        .machine(&id())
        .unwrap()
        .viewers
        .clone()
        .unwrap();
    let set = |new: ViewerSettings| vec![Action::SetViewers(id(), new)];
    harness.get_by_label("vnc://127.0.0.1:5911");
    harness.get_by_label("ssh -N -L 5911:127.0.0.1:5911 NAME@COMPUTER");
    let only_looks = ViewerSettings {
        only_looks: true,
        ..old.clone()
    };
    assert_eq!(click(&mut harness, "Only look"), set(only_looks));
    let us = ViewerSettings {
        layout: Layout::Us,
        ..old.clone()
    };
    assert_eq!(click(&mut harness, "US"), set(us));
    harness.get_by_label("Port for viewers").focus();
    harness.run_steps(2);
    harness.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    harness.run_steps(2);
    harness.event(egui::Event::Text("6000".into()));
    harness.run_steps(2);
    let port = ViewerSettings { port: 6000, ..old };
    assert_eq!(click(&mut harness, "Change port"), set(port));
    // None of it waits for "Save".
    assert!(harness.query_by_label_contains("not saved yet").is_none());

    let is_shown = |harness: &Harness<'static, State>| harness.query_by_label(PASSWORD).is_some();
    assert!(!is_shown(&harness));
    let wanted = click(&mut harness, "Show password");
    assert_eq!(wanted, [Action::ShowPassword(id())]);
    let give = |harness: &mut Harness<'static, State>| {
        let password = Secret(PASSWORD.into());
        assert!(!format!("{password:?}").contains(PASSWORD));
        harness.state_mut().0.password = Some((id(), password));
        harness.run_steps(3);
    };
    give(&mut harness);
    assert!(is_shown(&harness));
    assert_eq!(click(&mut harness, "Hide password"), [Action::HidePassword]);
    // It does not wait on another page.
    for leave in [
        |model: &mut Model| model.open(Page::All),
        |model: &mut Model| model.open(open("tiger")),
        |model: &mut Model| model.tab = Tab::Copies,
        |model: &mut Model| model.query = "memory".into(),
    ] {
        give(&mut harness);
        leave(&mut harness.state_mut().0);
        harness.run_steps(3);
        let model = &mut harness.state_mut().0;
        assert!(model.password.is_none());
        model.open(open("clean-leopard"));
        model.tab = Tab::Settings;
        model.query = "vnc".into();
        harness.run_steps(3);
        assert!(!is_shown(&harness));
    }

    // Nothing of a damaged file can be used, but it is no dead end.
    let viewers = |harness: &mut Harness<'static, State>, new| {
        let mut machines = harness.state_mut().0.machines.iter_mut().flatten();
        let machine = machines.find(|machine| machine.id == id()).unwrap();
        machine.viewers = new;
        harness.run_steps(3);
    };
    viewers(&mut harness, Err("vnc.json is damaged".into()));
    harness.get_by_label("vnc.json is damaged");
    let actions = click(&mut harness, "Forget port and password");
    assert!(matches!(&actions[..], [Action::SetViewers(_, new)] if !new.is_on));
    viewers(
        &mut harness,
        with_viewers().machine(&id()).unwrap().viewers.clone(),
    );

    // Whoever locked the machine can still switch it off.
    let mut machines = harness.state_mut().0.machines.iter_mut().flatten();
    let machine = machines.find(|machine| machine.id == id()).unwrap();
    machine.settings.as_mut().unwrap().locked = true;
    harness.run_steps(3);
    assert!(click(&mut harness, "Only look").is_empty());
    assert!(click(&mut harness, "New password").is_empty());
    harness.get_by_role(Role::Switch).click();
    harness.run_steps(3);
    let actions = std::mem::take(&mut harness.state_mut().1);
    assert!(matches!(&actions[..], [Action::SetViewers(_, new)] if !new.is_on));
}

/// Nobody can connect to a machine that the person has not accepted.
#[test]
fn viewers_of_a_stranger_have_no_address() {
    let page = |set: fn(&mut Machine)| {
        let mut model = with_viewers();
        let mut machines = model.machines.iter_mut().flatten();
        set(machines.find(|one| one.id == "clean-leopard").unwrap());
        // As if it was shown before
        model.password = Some(("clean-leopard".into(), Secret(PASSWORD.into())));
        use_pages(model, SIZE)
    };
    let has_all = |harness: &Harness<'static, State>| {
        ["vnc://", "ssh -N", PASSWORD, "Port of this computer"]
            .map(|text| harness.query_by_label_contains(text).is_some())
    };
    assert_eq!(has_all(&page(|_| ())), [true; 4]);
    for is_refused in [false, true] {
        let set: fn(&mut Machine) = match is_refused {
            false => |machine| machine.elsewhere = Some(only_viewers(false)),
            true => |machine| machine.elsewhere = Some(only_viewers(true)),
        };
        let mut harness = page(set);
        assert_eq!(has_all(&harness), [false; 4]);
        harness
            .get_by_label_contains("until you accept this machine with \"Give it these things\"");
        let accept = [Action::AcceptMachines(vec![(
            "clean-leopard".into(),
            vec![looking_viewers()],
        )])];
        assert_eq!(click(&mut harness, "Give it these things"), accept);
        // Switching it off goes without a yes.
        harness.get_by_role(Role::Switch).click();
        harness.run_steps(3);
        let actions = std::mem::take(&mut harness.state_mut().1);
        assert!(matches!(&actions[..], [Action::SetViewers(_, new)] if !new.is_on));
    }
    let harness = page(|machine| machine.unsure = Some("the file is damaged".into()));
    assert_eq!(has_all(&harness), [false; 4]);
    harness.get_by_label_contains("Nobody can connect while vBlub cannot tell");
}

fn only_viewers(is_refused: bool) -> Elsewhere {
    Elsewhere {
        wants: vec![looking_viewers()],
        agreed: None,
        is_refused,
    }
}

/// The page of a machine with only the card for its folder
fn with_share(id: &str, status: Status, is_on: bool) -> Model {
    let mut model = example();
    model.set_status(id, status);
    let mut machines = model.machines.iter_mut().flatten();
    let machine = machines.find(|machine| machine.id == id).unwrap();
    let settings = machine.settings.as_mut().unwrap();
    settings.shared_folder = is_on.then(|| path("vBlub Shared"));
    model.proposed_share = Some(path("vBlub Shared"));
    model.open(open(id));
    model.tab = Tab::Settings;
    model.query = "folder".into();
    model
}

#[test]
fn folders_can_be_shared() {
    let mut harness = use_pages(with_share("clean-leopard", Status::Off, false), SIZE);
    let flip = |harness: &mut Harness<'static, State>| {
        let switch = harness.get_by_role_and_label(Role::Switch, "Shared folder");
        switch.click();
        harness.run_steps(3);
    };
    let new = |harness: &Harness<'static, State>| {
        let model = &harness.state().0;
        let saved = model.machine("clean-leopard").unwrap().settings.clone();
        let saved = saved.unwrap();
        let draft = &model.drafts["clean-leopard"];
        (
            draft.settings(&saved).unwrap().shared_folder,
            draft.changes(&saved),
        )
    };
    assert!(harness.query_by_label("afp://10.0.2.4").is_none());
    flip(&mut harness);
    assert_eq!(new(&harness), (Some(path("vBlub Shared")), 1));
    harness.get_by_label_contains("sidebar of every window");
    harness.get_by_label("afp://10.0.2.4");
    harness.get_by_label_contains("“Connection failed”");
    // It may not be there before the settings are saved.
    let button = harness.get_by_role_and_label(Role::Button, "Open the shared folder");
    assert!(button.accesskit_node().is_disabled());
    let wanted = click(&mut harness, "Change the shared folder");
    assert_eq!(wanted, [Action::ChooseFile(FileFor::Shared)]);
    let model = &mut harness.state_mut().0;
    model.choose_file(FileFor::Shared, path("other"));
    harness.run_steps(2);
    assert_eq!(new(&harness), (Some(path("other")), 1));
    click(&mut harness, "Classic Mac OS");
    harness.get_by_label_contains("on the desktop, like a disk");
    harness.get_by_label("10.0.2.4");
    // The settings of Mac OS X
    assert!(
        harness
            .query_by_label_contains("“Connection failed”")
            .is_none()
    );
    flip(&mut harness);
    assert_eq!(new(&harness), (None, 0));

    // Without one of these networks, there is nothing to switch on.
    flip(&mut harness);
    for (network, can_share) in [
        (Network::Between, false),
        (Network::None, false),
        (Network::Nat, true),
    ] {
        let draft = harness.state_mut().0.drafts.get_mut("clean-leopard");
        draft.unwrap().network = network;
        harness.run_steps(3);
        let switch = harness.get_by_role_and_label(Role::Switch, "Shared folder");
        assert_eq!(switch.accesskit_node().is_disabled(), !can_share);
        harness.get_by_label_contains("It needs the connection “Isolated”");
        let steps = harness.query_by_label("How to open it in the machine");
        assert_eq!(steps.is_some(), can_share);
    }
}

const MAY_WRITE: &str = "The machine may change files here";

/// The page of a machine that is off, with the switch for writing
fn with_writing(writing: ShareWriting, has_assistant: bool) -> Model {
    let mut model = with_share("clean-leopard", Status::Off, true);
    model.untried_writing = None;
    let mut machines = model.machines.iter_mut().flatten();
    let machine = machines.find(|machine| machine.id == "clean-leopard");
    machine.unwrap().share = Share {
        writing: Some(writing),
        real_folder: Some(path("vBlub Shared").into()),
        has_assistant,
        notices: vec![],
        rescued: None,
    };
    model
}

/// As the program starts, without anything that the other tests here set
#[test]
fn the_switch_for_writing_is_there_only_on_linux() {
    let harness = use_pages(with_share("clean-leopard", Status::Off, true), SIZE);
    harness.get_by_label_contains("read and copy the files, not change them");
    let switch = harness.query_by_role_and_label(Role::Switch, MAY_WRITE);
    assert_eq!(switch.is_some(), cfg!(target_os = "linux"));
    // Nobody has said yes yet.
    let is_on = |node: egui_kittest::Node| {
        node.accesskit_node().toggled() == Some(egui::accesskit::Toggled::True)
    };
    assert!(!switch.is_some_and(is_on));
    assert!(harness.query_by_label("Allow").is_none());
}

/// Until the person has answered, nothing on the page looks for the folder that the machine
/// names. Counting the old versions in it would do that at once.
#[test]
fn nobody_looks_for_the_folder_of_a_stranger() {
    let counts = |model: Model| {
        let mut harness = use_pages(model, SIZE);
        let actions = std::mem::take(&mut harness.state_mut().1);
        let is_allowed = harness.query_by_label(MAY_WRITE).is_some();
        let open = harness.get_by_role_and_label(Role::Button, "Open the shared folder");
        let count = |action: &Action| matches!(action, Action::CountKept(_));
        let can_open = !open.accesskit_node().is_disabled();
        assert!(is_allowed == can_open);
        (actions.iter().any(count), can_open)
    };
    assert_eq!(counts(with_writing(ShareWriting::Off, false)), (true, true));
    for is_unsure in [false, true] {
        let mut model = with_writing(ShareWriting::Off, false);
        let mut machines = model.machines.iter_mut().flatten();
        let machine = machines.find(|machine| machine.id == "clean-leopard");
        let machine = machine.unwrap();
        if is_unsure {
            machine.unsure = Some("the file is damaged".into());
        } else {
            let wants = vec![Want::Folder(path("vBlub Shared"))];
            machine.elsewhere = Some(Elsewhere {
                wants,
                agreed: None,
                is_refused: false,
            });
        }
        assert_eq!(counts(model), (false, false));
    }
}

/// Something was put over a machine of the person.
#[test]
fn only_what_is_new_is_asked_about_as_new() {
    let mut model = with_strangers(&["Tiger"]);
    for machine in model.machines.iter_mut().flatten() {
        if let Some(elsewhere) = &mut machine.elsewhere {
            elsewhere.agreed = Some(vec![Want::Internet, looking_viewers()]);
        }
    }
    let harness = use_pages(on_page(model, "tiger"), SIZE);
    harness.get_by_label("This machine names more than you agreed to");
    let at = |text: &str| harness.get_by_label_contains(text).rect().top();
    let old = at("You agreed to these before");
    assert!(at("•  Your folder") < old && at("•  The disc") < old);
    assert!(at("•  The internet") > old && at("•  VNC viewers that only look") > old);
}

/// While nobody can tell, there is no question, because the answer would be lost.
#[test]
fn the_pages_say_that_nobody_knows_whose_the_machines_are() {
    let mut model = with_strangers(&["Tiger"]);
    for machine in model.machines.iter_mut().flatten() {
        machine.unsure = Some("the file is damaged".into());
    }
    let mut harness = use_pages(model, SIZE);
    for page in [None, Some("tiger"), Some("clean-leopard")] {
        if let Some(id) = page {
            harness.state_mut().0.open(open(id));
            harness.run_steps(3);
        }
        harness.get_by_label_contains("cannot tell at the moment which machines are yours");
        harness.get_by_label("the file is damaged");
        assert!(harness.query_by_label("Give it these things").is_none());
        assert!(harness.query_by_label("See what it wants").is_none());
    }
}

/// The page as on a system where nobody has tried it
fn with_untried_writing(system: &str, writing: ShareWriting) -> Model {
    let mut model = with_writing(writing, true);
    model.untried_writing = untried_writing_on(system);
    model.kept_files = Some((path("vBlub Shared"), None));
    model
}

#[test]
fn a_reason_stands_in_place_of_the_switch() {
    for (system, name) in [("macos", "macOS"), ("windows", "Windows")] {
        for writing in [
            ShareWriting::Off,
            ShareWriting::On,
            ShareWriting::AssistantToo,
        ] {
            let mut model = with_untried_writing(system, writing);
            let question = ShareQuestion::Write(path("vBlub Shared"));
            model.share_question = Some(("clean-leopard".into(), question));
            let harness = use_pages(model, SIZE);
            harness.get_by_label("The machine can only read the files here");
            harness.get_by_label_contains(&format!("not tried enough on {name} yet"));
            harness.get_by_label_contains("read and copy the files, not change them");
            assert!(harness.query_by_label(MAY_WRITE).is_none());
            for text in ["Allow", "Allow it with the assistant"] {
                assert!(harness.query_by_label(text).is_none(), "{text}");
            }
        }
    }
    let mut model = with_both();
    model.untried_writing = untried_writing_on("windows");
    let harness = use_pages(model, SIZE);
    assert!(harness.query_by_label("Allow both…").is_none());
}

#[test]
fn writing_is_allowed_only_after_a_question() {
    let id = || "clean-leopard".to_string();
    let flip = |harness: &mut Harness<'static, State>| {
        let switch = harness.get_by_role_and_label(Role::Switch, MAY_WRITE);
        switch.click();
        harness.run_steps(3);
        let actions = std::mem::take(&mut harness.state_mut().1);
        let count = |action: &Action| matches!(action, Action::CountKept(_));
        actions
            .into_iter()
            .filter(|it| !count(it))
            .collect::<Vec<_>>()
    };
    let ask = Action::AskShare(id(), ShareQuestion::Write(path("vBlub Shared")));
    for (has_assistant, allow) in [(false, "Allow"), (true, "Allow it with the assistant")] {
        let model = with_writing(ShareWriting::Off, has_assistant);
        let mut harness = use_pages(model, SIZE);
        assert_eq!(flip(&mut harness), std::slice::from_ref(&ask));
        let model = &mut harness.state_mut().0;
        model.share_question = Some((id(), ShareQuestion::Write(path("vBlub Shared"))));
        model.kept_files = Some((path("vBlub Shared"), None));
        harness.run_steps(3);
        harness.get_by_label_contains("can then change and delete everything in “vBlub Shared”");
        let warning = harness.query_by_label_contains("An assistant can control this machine");
        assert_eq!(warning.is_some(), has_assistant);
        // The answer is only for the folder that is shared now.
        let ask_about = |harness: &mut Harness<'static, State>, folder| {
            let question = ShareQuestion::Write(path(folder));
            harness.state_mut().0.share_question = Some((id(), question));
            harness.run_steps(3);
        };
        ask_about(&mut harness, "Another");
        assert!(harness.query_by_label(allow).is_none());
        ask_about(&mut harness, "vBlub Shared");
        let kept = click(&mut harness, "Keep it read-only");
        assert_eq!(kept, [Action::CancelQuestion]);
        let expected = Action::AllowShareWriting {
            id: id(),
            folder: path("vBlub Shared"),
            with_assistant: has_assistant,
        };
        assert_eq!(click(&mut harness, allow), [expected]);
    }

    // Taking it back needs no question, and works at any time.
    let forbid = [Action::ForbidShareWriting(id())];
    let mut harness = use_pages(with_writing(ShareWriting::On, false), SIZE);
    assert!(harness.query_by_label_contains("not change them").is_none());
    assert_eq!(flip(&mut harness), forbid);
    harness.state_mut().0.set_status(&id(), Status::Running);
    harness.run_steps(3);
    assert_eq!(flip(&mut harness), forbid);
    // Saying yes does not.
    for status in [Status::Running, Status::Suspended] {
        let mut model = with_writing(ShareWriting::Off, false);
        model.set_status(&id(), status);
        let harness = use_pages(model, SIZE);
        let switch = harness.get_by_role_and_label(Role::Switch, MAY_WRITE);
        assert!(switch.accesskit_node().is_disabled());
        harness.get_by_label_contains("Shut the machine down to allow it");
    }

    // The reason stands beside a switch that has no effect.
    let mut harness = use_pages(with_writing(ShareWriting::AssistantToo, true), SIZE);
    harness.get_by_label_contains("you have not allowed both together");
    std::mem::take(&mut harness.state_mut().1);
    assert!(click(&mut harness, "Allow both…").contains(&ask));
    let mut model = with_writing(ShareWriting::On, false);
    model.set_status(&id(), Status::Running);
    let refused = ShareState::Refused("the disk is too old".into());
    model.share_states.insert(id(), refused);
    let harness = use_pages(model, SIZE);
    harness.get_by_label_contains("only read the files now: the disk is too old.");
}

/// The question for Clean Leopard, while other machines, by their numbers, have a yes for
/// these folders
fn with_other_writers(others: &[(&str, &str)]) -> Model {
    let mut model = with_writing(ShareWriting::Off, false);
    for (id, folder) in others {
        let mut machines = model.machines.iter_mut().flatten();
        let machine = machines.find(|machine| machine.id == *id).unwrap();
        machine.share.writing = Some(ShareWriting::On);
        machine.share.real_folder = Some(path(folder).into());
    }
    let question = ShareQuestion::Write(path("vBlub Shared"));
    model.share_question = Some(("clean-leopard".into(), question));
    model
}

#[test]
fn the_question_names_others_that_write_there() {
    let said = |model| {
        let harness = use_pages(model, SIZE);
        let found = harness.query_by_label_contains("may change files here, too.");
        found.map(|node| node.accesskit_node().value().unwrap_or_default())
    };
    let one = |folder| said(with_other_writers(&[("tiger", folder)]));
    for near in ["vBlub Shared", "vBlub Shared/Letters", ""] {
        let expected = Some("Tiger may change files here, too.");
        assert_eq!(one(near).as_deref(), expected, "{near}");
    }
    assert_eq!(one("vBlub Shared 2"), None);
    let two = [("tiger", "vBlub Shared"), ("leopard", "vBlub Shared")];
    let expected = "Leopard and Tiger may change files here, too.";
    assert_eq!(said(with_other_writers(&two)).as_deref(), Some(expected));
    // One that can only read there says nothing.
    let mut model = with_other_writers(&two[..1]);
    for machine in model.machines.iter_mut().flatten() {
        machine.share.writing = Some(ShareWriting::OtherFolder);
    }
    assert_eq!(said(model), None);
}

/// Leopard may write, and then somebody lets an assistant use it.
fn with_both() -> Model {
    let mut model = with_assistants();
    model.untried_writing = None;
    let mut machines = model.machines.iter_mut().flatten();
    let machine = machines.find(|machine| machine.id == "leopard").unwrap();
    machine.share.writing = Some(ShareWriting::AssistantToo);
    machine.share.has_assistant = true;
    model.open(open("leopard"));
    model.tab = Tab::Assistants;
    model
}

#[test]
fn an_assistant_that_comes_second_needs_a_yes_too() {
    let mut harness = use_pages(with_both(), SIZE);
    harness.get_by_label_contains("Both together need a yes of their own");
    let id = || "leopard".to_string();
    let ask = Action::AskShare(id(), ShareQuestion::Write(path("shared")));
    assert_eq!(click(&mut harness, "Allow both…"), [ask]);
    harness.state_mut().0.share_question = Some((id(), ShareQuestion::Write(path("shared"))));
    harness.run_steps(3);
    harness.get_by_label_contains("so it can do all of that, too");
    let expected = Action::AllowShareWriting {
        id: id(),
        folder: path("shared"),
        with_assistant: true,
    };
    assert_eq!(
        click(&mut harness, "Allow it with the assistant"),
        [expected]
    );
    // Not where nobody has tried it
    harness.state_mut().0.untried_writing = untried_writing_on("macos");
    harness.run_steps(3);
    assert!(
        harness
            .query_by_label_contains("a yes of their own")
            .is_none()
    );
}

/// Only the running machine has a version of the owner. The texts are those of the program
/// and the manager.
fn without_its_version(is_full: bool) -> Model {
    let mut model = with_writing(ShareWriting::On, false);
    let id = || "clean-leopard".to_string();
    model.set_status(&id(), Status::Running);
    let (why, reason) = match is_full {
        true => (
            "the disk was full when it saved, so a version of yours had no place",
            "the disk is full. Make room on the disk.",
        ),
        false => (
            "a version of yours could not be written again when it saved",
            "yours could not be written again yet. It is tried again all the time. Do not change \
             the folder .vblub-kept meanwhile.",
        ),
    };
    let refused = ShareState::Refused(why.into());
    model.share_states.insert(id(), refused);
    let mut machines = model.machines.iter_mut().flatten();
    let machine = machines.find(|machine| machine.id == id()).unwrap();
    let text = format!(
        "Your version of “Letter.txt” is only in the running machine now: old versions were \
         removed while the machine saved, and {reason} Leave the machine on until a line here \
         says that the file is back. If this computer shuts down before that, your version is \
         lost."
    );
    machine.share.notices = vec![UnseenNotice {
        time: 1_798_430_000,
        text,
    }];
    model
}

fn held(files: Vec<String>) -> OnlyHere {
    OnlyHere {
        files,
        are_returning: false,
        is_unknown: false,
    }
}

/// Something would take the last version of the owner along.
fn with_last_version(power: Power, is_off: bool) -> Model {
    let mut model = without_its_version(true);
    let id = || "clean-leopard".to_string();
    let files = || vec!["Letter.txt".to_string()];
    if power == Power::Delete {
        model.set_status(&id(), Status::Off);
        let mut machines = model.machines.iter_mut().flatten();
        let machine = machines.find(|machine| machine.id == id()).unwrap();
        let place = path("vBlub/machines/clean-leopard/rescued");
        machine.share.rescued = Some((place.into(), vec!["1 Letter.txt".into()]));
    } else if is_off {
        model.set_status(&id(), Status::SwitchingOff);
        model.holding.insert(id(), held(files()));
    }
    model.ask_for_versions(LastVersions {
        machine: id(),
        files: files(),
        are_returning: false,
        is_unknown: false,
        power,
        closes: false,
    });
    model
}

/// Switched off while the process still writes the version back
fn with_version_on_its_way() -> Model {
    let mut model = with_last_version(Power::Off, true);
    model.last_versions[0].are_returning = true;
    let holding = model.holding.get_mut("clean-leopard");
    holding.unwrap().are_returning = true;
    model.share_states.clear();
    let mut machines = model.machines.iter_mut().flatten();
    let machine = machines.find(|machine| machine.id == "clean-leopard");
    machine.unwrap().share.notices.clear();
    model
}

/// The machine does not answer, so nobody knows whether it has one.
fn with_unknown_version(power: Power, is_off: bool) -> Model {
    let mut model = with_last_version(power, is_off);
    model.last_versions[0].files.clear();
    model.last_versions[0].is_unknown = true;
    if let Some(holding) = model.holding.get_mut("clean-leopard") {
        holding.files.clear();
        holding.is_unknown = true;
    }
    let mut machines = model.machines.iter_mut().flatten();
    let machine = machines.find(|machine| machine.id == "clean-leopard");
    machine.unwrap().share.notices.clear();
    model
        .share_states
        .insert("clean-leopard".into(), ShareState::Writes);
    model
}

#[test]
fn a_silent_machine_that_can_write_is_a_question() {
    let id = || "clean-leopard".to_string();
    let anyway = "Switch it off anyway";
    for (power, is_off, closes, keep, lose, text) in [
        (
            Power::Off,
            false,
            false,
            "Leave it on",
            anyway,
            "try again.",
        ),
        (
            Power::Suspend,
            false,
            false,
            "Leave it on",
            anyway,
            "It cannot be suspended like this.",
        ),
        (
            Power::Suspend,
            false,
            true,
            "Leave it on",
            "Switch it off and close",
            "try again.",
        ),
        (
            Power::Off,
            true,
            false,
            "Keep trying",
            anyway,
            "If you wait, vBlub asks it again.",
        ),
    ] {
        let mut model = with_unknown_version(power, is_off);
        model.last_versions[0].closes = closes;
        model.kept_files = Some((path("vBlub Shared"), None));
        let mut harness = use_pages(model, SIZE);
        harness.get_by_label("vBlub does not know whether a file of yours is safe");
        harness.get_by_label_contains(text);
        assert!(harness.get_by_label(keep).accesskit_node().is_focused());
        assert_eq!(click(&mut harness, lose), [Action::LoseVersions(id())]);
        assert_eq!(click(&mut harness, keep), [Action::KeepVersions(id())]);
    }
    let mut model = with_unknown_version(Power::Off, true);
    model.last_versions.clear();
    model.kept_files = Some((path("vBlub Shared"), None));
    let mut harness = use_pages(model, SIZE);
    harness.get_by_label_contains("its process does not answer, and could have the only copy");
    let ask = [Action::AskForVersions(id())];
    assert_eq!(click(&mut harness, "End it…"), ask);
}

#[test]
fn the_last_version_goes_only_with_a_clear_answer() {
    let id = || "clean-leopard".to_string();
    for (power, is_off, keep, lose) in [
        (Power::Suspend, false, "Leave it on", "Lose it and suspend"),
        (Power::Off, false, "Leave it on", "Lose it and switch off"),
        (Power::Off, true, "Keep trying", "Lose it and switch off"),
        (Power::Delete, false, "Keep the machine", "Delete both"),
    ] {
        let mut model = with_last_version(power, is_off);
        model.kept_files = Some((path("vBlub Shared"), None));
        let mut harness = use_pages(model, SIZE);
        harness.get_by_label("Lose your version of “Letter.txt”?");
        // The return key takes the safe one.
        assert!(harness.get_by_label(keep).accesskit_node().is_focused());
        assert_eq!(click(&mut harness, lose), [Action::LoseVersions(id())]);
        assert_eq!(click(&mut harness, keep), [Action::KeepVersions(id())]);
    }
    let mut model = with_last_version(Power::Off, true);
    model.last_versions.clear();
    model.kept_files = Some((path("vBlub Shared"), None));
    let mut harness = use_pages(model, SIZE);
    harness.get_by_label_contains("its process stays: only there is your version");
    let ask = [Action::AskForVersions(id())];
    assert_eq!(click(&mut harness, "End it…"), ask);

    // Several files
    let files = || vec!["a.txt".to_string(), "b.txt".to_string()];
    for (power, lose, text) in [
        (
            Power::Suspend,
            "Lose them and suspend",
            "If that ends, your versions are gone for good.",
        ),
        (
            Power::Delete,
            "Delete all",
            "Your versions are only in the folder of Clean Leopard",
        ),
    ] {
        let mut model = with_last_version(power, false);
        model.last_versions[0].files = files();
        model.kept_files = Some((path("vBlub Shared"), None));
        let mut harness = use_pages(model, SIZE);
        harness.get_by_label("Lose your versions of “a.txt” and “b.txt”?");
        harness.get_by_label_contains(text);
        assert_eq!(click(&mut harness, lose), [Action::LoseVersions(id())]);
    }
    let mut model = with_last_version(Power::Off, true);
    model.last_versions.clear();
    model.holding.insert(id(), held(files()));
    model.kept_files = Some((path("vBlub Shared"), None));
    let harness = use_pages(model, SIZE);
    harness.get_by_label_contains("only there are your versions of “a.txt” and “b.txt”");

    // Nothing has failed yet, and room would not help.
    let mut model = with_version_on_its_way();
    model.kept_files = Some((path("vBlub Shared"), None));
    let harness = use_pages(model, SIZE);
    harness.get_by_label_contains("over your version, and it is still being written back.");
    assert!(harness.query_by_label_contains("could not").is_none());
    let mut model = with_version_on_its_way();
    model.kept_files = Some((path("vBlub Shared"), None));
    model.last_versions.clear();
    let harness = use_pages(model, SIZE);
    harness.get_by_label_contains("“Letter.txt”. Wait a little, and it comes back.");
}

/// All that the page can say at once
fn with_old_versions() -> Model {
    let mut model = with_writing(ShareWriting::On, false);
    let mut machines = model.machines.iter_mut().flatten();
    let machine = machines.find(|machine| machine.id == "clean-leopard");
    machine.unwrap().share.notices = vec![UnseenNotice {
        time: 1_800_000_000,
        text: "“Letter” was changed here while the machine wrote it. Yours stayed. The one of the \
               machine is beside it: “Letter (from Clean Leopard)”."
            .into(),
    }];
    let kept = KeptFiles {
        files: 3,
        bytes: 12_000_000,
    };
    model.kept_files = Some((path("vBlub Shared"), Some(Ok(kept))));
    model
}

#[test]
fn old_versions_and_notices_are_shown() {
    let id = || "clean-leopard".to_string();
    let mut model = with_writing(ShareWriting::Off, false);
    let notice = |text: &str| UnseenNotice {
        time: 1_800_000_000,
        text: text.into(),
    };
    let notices = vec![notice("first"), notice("second")];
    let mut machines = model.machines.iter_mut().flatten();
    let machine = machines.find(|machine| machine.id == id()).unwrap();
    machine.share.notices = notices.clone();
    let mut harness = use_pages(model, SIZE);
    let count = Action::CountKept(path("vBlub Shared"));
    assert!(harness.state().1.contains(&count));
    let kept = KeptFiles {
        files: 3,
        bytes: 12_000_000,
    };
    harness.state_mut().0.kept_files = Some((path("vBlub Shared"), Some(Ok(kept))));
    harness.run_steps(3);
    harness.state_mut().1.clear();
    harness.get_by_label_contains("Old versions: 3 files, 12 MB of 10");
    harness.get_by_label_contains(": second");
    let seen = click(&mut harness, "I have seen them");
    assert_eq!(seen, [Action::SeenShareNotices(id(), notices)]);
    let opened = click(&mut harness, "Open the old versions");
    let folder = std::path::Path::new(&path("vBlub Shared")).join(".vblub-kept");
    assert_eq!(opened, [Action::OpenFolder(folder.display().to_string())]);
    let asked = click(&mut harness, "Empty the old versions…");
    assert_eq!(
        asked,
        [Action::AskShare(
            id(),
            ShareQuestion::Empty(path("vBlub Shared"))
        )]
    );
    harness.state_mut().0.share_question = Some((id(), ShareQuestion::Empty(path("vBlub Shared"))));
    harness.run_steps(3);
    harness.get_by_label_contains("This removes 3 files for good");
    let removed = click(&mut harness, "Remove for good");
    assert_eq!(removed, [Action::EmptyKept(id(), path("vBlub Shared"))]);
    // Not while the machine could write
    let model = &mut harness.state_mut().0;
    model.share_question = None;
    model.set_status(&id(), Status::Running);
    harness.run_steps(3);
    let button = harness.get_by_role_and_label(Role::Button, "Empty the old versions…");
    assert!(button.accesskit_node().is_disabled());
}

/// Nobody has to look for the reason in another card, or gets an error.
#[test]
fn other_networks_take_the_shared_folder_away() {
    let mut model = with_share("clean-leopard", Status::Off, true);
    model.query = "connection".into();
    let mut harness = use_pages(model, SIZE);
    let warning = "cannot use its shared folder with this connection";
    for (button, is_lost) in [("Machines", true), ("Internet", false), ("None", true)] {
        click(&mut harness, button);
        let shown = harness.query_by_label_contains(warning).is_some();
        assert_eq!(shown, is_lost, "{button}");
        let model = &harness.state().0;
        let saved = model.machine("clean-leopard").unwrap().settings.clone();
        let saved = saved.unwrap();
        let new = model.drafts["clean-leopard"].settings(&saved).unwrap();
        assert_eq!(new.shared_folder.is_none(), is_lost, "{button}");
    }
}

/// Somebody reads the steps while the machine runs.
#[test]
fn shared_folder_is_explained_while_a_machine_runs() {
    let mut harness = use_pages(with_share("classic-games", Status::Running, true), SIZE);
    harness.get_by_label("AppleShare, Server IP Address…");
    click(&mut harness, "Mac OS X");
    harness.get_by_label("Click Guest, then Connect");
    let mut wanted = click(&mut harness, "Open the shared folder");
    // The page also asks how much the old versions take.
    wanted.retain(|action| !matches!(action, Action::CountKept(_)));
    assert_eq!(wanted, [Action::OpenFolder(path("vBlub Shared"))]);
    let change = harness.get_by_role_and_label(Role::Button, "Change the shared folder");
    assert!(change.accesskit_node().is_disabled());
    let switch = harness.get_by_role_and_label(Role::Switch, "Shared folder");
    assert!(switch.accesskit_node().is_disabled());
}

/// As long as a machine runs, and also on the page with its screen
#[test]
fn open_ports_are_always_shown() {
    let text = "Open to the network 192.168.1.0/24: 192.168.1.23, port 8080";
    let is_shown = |model: Model, text: &str| {
        let harness = use_pages(model, SIZE);
        harness.query_by_label(text).is_some()
    };
    assert!(!is_shown(with_open_port(Status::Off), text));
    for (page, tab) in [
        (open("tiger"), Tab::Settings),
        (open("tiger"), Tab::Screen),
        (Page::Running, Tab::Screen),
    ] {
        let with_page = || {
            let mut model = with_open_port(Status::Running);
            model.open(page.clone());
            model.tab = tab;
            model.chosen = Some("tiger".into());
            model
        };
        assert!(is_shown(with_page(), text), "{page:?}");
        let mut away = with_page();
        away.home.remove(0);
        let text = "Closed to others: this computer is not in 192.168.1.0/24 now";
        assert!(is_shown(away, text), "{page:?}");
    }
}

fn still_open() -> Openness {
    Openness::StillOpen("this vblub does not know the request".into())
}

/// What the machine has answered counts, not the switch.
#[test]
fn closed_machines_say_why() {
    let closed = "Closed to others: vBlub opens no machine to your home network";
    for (status, page, tab) in [
        (Status::Off, open("tiger"), Tab::Settings),
        (Status::Suspended, open("tiger"), Tab::Settings),
        (Status::Running, open("tiger"), Tab::Screen),
        (Status::Running, Page::Running, Tab::Screen),
    ] {
        let mut model = with_open_port(status);
        model.open(page);
        model.tab = tab;
        model.query.clear();
        model.chosen = Some("tiger".into());
        model.preferences.allowed.home_network = false;
        let mut harness = use_pages(model, SIZE);
        let count = |harness: &Harness<'static, State>, text| {
            harness.query_all_by_label_contains(text).count()
        };
        let is_on = status == Status::Running;
        assert_eq!(count(&harness, "your home network reach the machine"), 0);
        if is_on {
            // It has not answered yet.
            assert_eq!(count(&harness, closed), 0);
            assert_eq!(count(&harness, "Open to the network"), 1);
            let openness = &mut harness.state_mut().0.openness;
            openness.insert("tiger".into(), Openness::Closed);
            harness.run_steps(3);
        }
        assert!(count(&harness, closed) > 0, "{status:?}");
        let way = harness.query_all_by_label("Open the settings of vBlub");
        way.into_iter().next().unwrap().click();
        harness.run_steps(3);
        let wanted = std::mem::take(&mut harness.state_mut().1);
        assert_eq!(wanted, [Action::Open(Page::Settings)]);
        // Allowed again, but it has to start for that.
        harness.state_mut().0.preferences.allowed.home_network = true;
        harness.run_steps(3);
        assert_eq!(count(&harness, closed), 0);
        let later = count(&harness, "Closed to others until the next start");
        assert_eq!(later, usize::from(is_on));
    }
    // Another program runs it, so nobody here knows.
    let mut model = with_open_port(Status::InUse);
    model.preferences.allowed.home_network = false;
    model.query.clear();
    let harness = use_pages(model, SIZE);
    let opening = harness.query_all_by_label_contains("Open to the network");
    assert_eq!(opening.count(), 0);
}

#[test]
fn machines_that_stay_open_are_named() {
    let mut model = with_open_port(Status::Running);
    model.preferences.allowed.home_network = false;
    model.openness.insert("tiger".into(), still_open());
    // On every page, also beside another notice
    model.open(Page::All);
    model.tell("Something else");
    let mut harness = use_pages(model, SIZE);
    let name = harness
        .state()
        .0
        .machine("tiger")
        .unwrap()
        .name()
        .to_string();
    harness.get_by_label_contains(&format!("{name} is still open to your home network"));
    let wanted = click(&mut harness, "Suspend it");
    assert_eq!(wanted, [Action::Power("tiger".into(), Power::Suspend)]);
    harness.state_mut().0.open(open("tiger"));
    harness
        .state_mut()
        .0
        .set_status("tiger", Status::Suspending);
    harness.run_steps(3);
    // It is open until it is gone.
    harness.get_by_label_contains("Still open to the network 192.168.1.0/24: port 8080");
    assert_eq!(click(&mut harness, "Suspend it"), []);
    harness.state_mut().0.forget("tiger");
    harness.run_steps(3);
    let left = harness.query_all_by_label_contains("till open to");
    assert_eq!(left.count(), 0);
}

/// Two machines in one network, with the same number there
fn with_shared_network() -> Model {
    let mut model = example();
    for (id, name) in [
        ("tiger", "Office"),
        ("clean-leopard", "office"),
        ("leopard", "Home"),
    ] {
        let mut machines = model.machines.iter_mut().flatten();
        let machine = machines.find(|machine| machine.id == id).unwrap();
        let settings = machine.settings.as_mut().unwrap();
        settings.network = Network::Between;
        settings.shared_network = Some(SharedNetwork {
            name: name.into(),
            number: 2,
        });
    }
    model.open(open("clean-leopard"));
    model.query = "network".into();
    model
}

#[test]
fn machines_share_a_network() {
    let mut harness = use_pages(with_shared_network(), SIZE);
    let draft =
        |harness: &Harness<'static, State>| harness.state().0.drafts["clean-leopard"].clone();
    harness.get_by_label("This machine gets 10.0.3.2.");
    harness.get_by_label_contains("Tiger also gets the address 10.0.3.2 in this network.");
    click(&mut harness, "Take a free address");
    assert_eq!(draft(&harness).network_number, 0);
    click(&mut harness, "Home");
    assert_eq!(draft(&harness).shared_network, "Home");

    let saved = with_shared_network();
    // The first machine decides about capital letters.
    assert_eq!(saved.network_names(), ["Home", "office"]);
    let saved = saved.machine("clean-leopard").unwrap();
    let saved = saved.settings.clone().unwrap();
    let mut draft = vblub_app::model::Draft::new(&saved);
    assert_eq!(
        (draft.settings(&saved), draft.changes(&saved)),
        (Ok(saved.clone()), 0)
    );
    draft.shared_network = " ".into();
    assert!(draft.settings(&saved).is_err());
    draft.network = Network::Isolated;
    assert_eq!(draft.settings(&saved).unwrap().shared_network, None);

    // Who chooses such a network for the first time gets a name for it.
    let mut model = example();
    model.open(open("clean-leopard"));
    model.query = "network".into();
    let mut harness = use_pages(model, SIZE);
    click(&mut harness, "Machines");
    let name = &harness.state().0.drafts["clean-leopard"].shared_network;
    assert_eq!(name, "Machines");
}

#[test]
fn clipboard_can_be_typed() {
    let mut model = example();
    model.open(Page::Running);
    model.chosen = Some("leopard".into());
    let mut harness = use_pages(model, SIZE);
    let id = || String::from("leopard");
    assert_eq!(
        click(&mut harness, "Type clipboard text"),
        [Action::TypeClipboard(id())]
    );
    click(&mut harness, "German");
    assert_eq!(harness.state().0.layout, Layout::German);
    harness.state_mut().0.sure_text = Some((id(), "a\nb\n".into()));
    harness.run_steps(3);
    harness.get_by_label_contains("The text has 2 lines.");
    assert_eq!(click(&mut harness, "Type 2 lines"), [Action::TypeLines]);
    assert_eq!(click(&mut harness, "Cancel"), [Action::CancelQuestion]);
    harness.state_mut().0.cancel_question();
    harness.state_mut().0.typing.insert(id());
    harness.run_steps(3);
    assert_eq!(
        click(&mut harness, "Stop typing"),
        [Action::StopTyping(id())]
    );
}

/// The page for a new machine, with what is known about an image
fn with_image(check: Option<Result<DiskImage, String>>) -> Model {
    let mut model = example();
    model.open(Page::New);
    model.new.disk = NewDisk::Copy;
    model.new.shows_details = true;
    let path = path("leopard.img");
    model.new.image = Some(ChosenImage { path, check });
    model
}

fn image(has_partitions: bool) -> Option<Result<DiskImage, String>> {
    let size = 12 << 30;
    Some(Ok(DiskImage {
        size,
        has_partitions,
    }))
}

#[test]
fn disks_larger_than_the_free_space_are_told() {
    let warnings = |free_space, disk| {
        let mut model = example();
        model.open(Page::New);
        (model.free_space, model.new.disk, model.new.disk_size) = (free_space, disk, 40);
        let harness = use_pages(model, SIZE);
        let own = harness.query_by_label_contains("GB are free where the machines are");
        own.and_then(|label| {
            label
                .accesskit_node()
                .label()
                .or(label.accesskit_node().value())
        })
    };
    let little = Some(35 << 30);
    let text = "Only 35 GB are free where the machines are. ";
    let growing = format!("{text}The machine cannot fill the disk completely.");
    assert_eq!(warnings(little, NewDisk::Growing), Some(growing));
    let fixed = format!("{text}That is not enough.");
    assert_eq!(warnings(little, NewDisk::Fixed), Some(fixed));
    assert_eq!(warnings(little, NewDisk::None), None);
    assert_eq!(warnings(Some(40 << 30), NewDisk::Growing), None);
    assert_eq!(warnings(None, NewDisk::Growing), None);

    // The second disk of a machine
    let mut model = example();
    model.open(open("clean-leopard"));
    (model.shows_everything, model.free_space) = (true, little);
    model.second_disk_size = 40;
    let harness = use_pages(model, SIZE);
    harness.get_by_label_contains("GB are free where the machines are");
}

#[test]
fn new_machines_can_have_a_copy_of_a_disk() {
    let mut model = example();
    model.open(Page::New);
    let mut harness = use_pages(model, SIZE);
    assert!(harness.query_by_label("Choose image…").is_none());
    click(&mut harness, "Use existing disk…");
    let new = &harness.state().0.new;
    assert!(new.image_to_copy().is_err() && !new.lacks_install_disc());
    // Its size is that of the image.
    assert!(harness.query_by_label("80 GB").is_none());
    let choose = [Action::ChooseFile(FileFor::NewDisk)];
    assert_eq!(click(&mut harness, "Choose image…"), choose);

    let harness = use_pages(with_image(image(true)), SIZE);
    harness.get_by_label("12.9 GB");
    assert!(harness.query_by_label_contains("partition").is_none());
    let harness = use_pages(with_image(image(false)), SIZE);
    harness.get_by_label_contains("no partition table");

    let mut model = with_image(image(true));
    let address = |model: &Model| model.new.settings().map(|new| new.mac_address.to_string());
    assert_ne!(address(&model), address(&model));
    model.new.old_address = " 02:00:76:42:00:01".into();
    assert_eq!(address(&model), Ok("02:00:76:42:00:01".into()));
    model.new.old_address = "02:00".into();
    assert!(address(&model).unwrap_err().contains("not the address"));
    // The field is only there for a copy.
    model.new.disk = NewDisk::Growing;
    assert!(address(&model).is_ok());

    let model = with_image(Some(Err("it is packed".into())));
    assert_eq!(model.new.image_to_copy(), Err("it is packed".into()));
    use_pages(model, SIZE).get_by_label("it is packed");

    let mut harness = use_pages(copying(), SIZE);
    harness.get_by_label("Copying the disk: 3.2 GB of 12.9 GB");
    assert_eq!(click(&mut harness, "Create and start"), []);
    assert_eq!(click(&mut harness, "Cancel"), [Action::CancelCopying]);
}

fn copying() -> Model {
    let mut model = with_image(image(true));
    model.creating = Some("Leopard".into());
    model.copying = Some((3_200_000_000, 12 << 30));
    model
}

/// A machine with two snapshots, a template, and things in the trash
fn with_copies() -> Model {
    let mut model = example();
    let mut machines = model.machines.take().unwrap();
    let clean = machines.iter_mut().find(|m| m.id == "clean-leopard");
    let clean = clean.unwrap();
    let moment = |name: &str, time, before, disks: u64, memory| Moment {
        name: name.into(),
        time,
        differences: vec![],
        is_automatic: false,
        before,
        size: SnapshotSize { disks, memory },
    };
    clean.snapshots = Ok(vec![
        Moment {
            differences: vec!["the memory was 512 MB then, now 1 GB".into()],
            ..moment("After installing", 1_797_789_840, None, 5_900_000_000, None)
        },
        moment(
            "Before the update",
            1_798_018_200,
            Some(0),
            900_000_000,
            Some(400_000_000),
        ),
        moment("Only for games", 1_798_139_100, Some(0), 800_000_000, None),
    ]);
    clean.now = HistoryStep {
        before: Some(1),
        size: SnapshotSize {
            disks: 350_000_000,
            memory: None,
        },
    };
    let mut template = machine("Leopard 10.5.8", Status::Template, 1024);
    template.settings.as_mut().unwrap().template = true;
    machines.push(template);
    model.set_machines(machines);
    let item = |title: &str, time| Trashed {
        path: path(title).into(),
        title: title.into(),
        time,
    };
    model.trash = Ok(Trash {
        items: vec![
            item("Old Tiger", Some(1_798_000_000)),
            item("Clean Leopard, a deleted snapshot", None),
        ],
        space: 12_340_000_000,
    });
    model.open(open("clean-leopard"));
    model.tab = Tab::Copies;
    model
}

fn choose(harness: &mut Harness<'static, State>, name: &str) {
    // The question names it, too.
    let is_it = |node: &egui_kittest::Node<'_>| node.accesskit_node().role() == Role::Button;
    let button = harness.query_all_by_label_contains(name).find(is_it);
    button.unwrap().click();
    harness.run_steps(3);
}

#[test]
fn snapshots_are_taken_and_used() {
    let mut harness = use_pages(with_copies(), SIZE);
    let id = || "clean-leopard".to_string();
    let wanted = click(&mut harness, "Take snapshot");
    assert_eq!(wanted, [Action::TakeSnapshot(id(), "Snapshot 4".into())]);
    let name = || "After installing".to_string();
    // Its buttons come with it.
    assert!(harness.query_by_label("Go back to this…").is_none());
    let label = |harness: &Harness<'static, State>, text: &str| {
        harness.query_by_label_contains(text).is_some()
    };
    for (first, second, purpose, hint) in [
        (
            "Go back to this…",
            "Go back now",
            SnapshotUse::GoBack,
            "350 MB",
        ),
        (
            "Move to trash…",
            "Move to trash now",
            SnapshotUse::Delete,
            "frees no space",
        ),
    ] {
        choose(&mut harness, "After installing");
        assert!(!label(&harness, hint));
        let wanted = click(&mut harness, first);
        assert_eq!(wanted, [Action::AskSnapshot(id(), name(), purpose)]);
        harness.state_mut().0.sure_snapshot = Some((id(), name(), purpose));
        harness.run_steps(3);
        assert!(label(&harness, hint));
        if purpose == SnapshotUse::GoBack {
            assert!(label(&harness, "512 MB") && !label(&harness, "clock"));
        }
        assert_eq!(click(&mut harness, "Cancel"), [Action::CancelQuestion]);
        let wanted = click(&mut harness, second);
        assert_eq!(wanted, [Action::UseSnapshot(id(), name(), purpose)]);
        harness.state_mut().0.cancel_question();
        harness.run_steps(3);
    }
    // With memory, more goes back.
    let wish = (id(), "Before the update".into(), SnapshotUse::GoBack);
    harness.state_mut().0.sure_snapshot = Some(wish);
    harness.run_steps(3);
    assert!(label(&harness, "The clock of the system") && label(&harness, "The hardware"));
    harness.state_mut().0.cancel_question();
    // From a machine that is suspended, too, but then nothing can be deleted.
    let model = &mut harness.state_mut().0;
    model.set_status("clean-leopard", Status::Suspended);
    harness.run_steps(3);
    assert_eq!(click(&mut harness, "Go back to this…").len(), 1);
    assert_eq!(click(&mut harness, "Move to trash…"), []);
    assert_eq!(click(&mut harness, "Take snapshot").len(), 1);
    // While it runs, only a new one is possible.
    harness
        .state_mut()
        .0
        .set_status("clean-leopard", Status::Running);
    harness.run_steps(3);
    assert_eq!(click(&mut harness, "Go back to this…"), []);
    assert_eq!(click(&mut harness, "Take snapshot").len(), 1);
    assert!(label(&harness, "stands still"));
    assert_eq!(click(&mut harness, "Clone machine"), []);
    assert_eq!(click(&mut harness, "Use as template"), []);
}

/// The machine takes snapshots by itself, and has some.
fn with_automatic() -> Model {
    let mut model = with_copies();
    let mut machines = model.machines.iter_mut().flatten();
    let machine = machines.find(|one| one.id == "clean-leopard").unwrap();
    machine.automatic = Ok(Some(Automatic {
        often: Often::Hour,
        kept: 5,
    }));
    let snapshots = machine.snapshots.as_mut().unwrap();
    for (at, before) in [(3, 1), (4, 3)] {
        snapshots.push(Moment {
            name: format!("Automatic {}", at - 2),
            time: 1_798_200_000 + at as u64 * 3600,
            is_automatic: true,
            before: Some(before),
            size: SnapshotSize {
                disks: 200_000_000,
                memory: Some(400_000_000),
            },
            ..snapshots[1].clone()
        });
    }
    machine.now.before = Some(4);
    model
}

#[test]
fn snapshots_can_come_by_themselves() {
    let mut harness = use_pages(with_copies(), SIZE);
    let hour = |kept| Automatic {
        often: Often::Hour,
        kept,
    };
    let set = |automatic| [Action::SetAutomatic("clean-leopard".into(), automatic)];
    // What goes for good is said before somebody switches it on.
    assert!(harness.query_by_label_contains("goes for good").is_some());
    assert!(harness.query_by_label("Every hour").is_none());
    let flip = |harness: &mut Harness<'static, State>| {
        let label = "Automatic snapshots";
        harness.get_by_role_and_label(Role::Switch, label).click();
        harness.run_steps(3);
        std::mem::take(&mut harness.state_mut().1)
    };
    assert_eq!(flip(&mut harness), set(Some(hour(5))));
    harness.state_mut().0 = with_automatic();
    harness.run_steps(3);
    // By the two that are there
    assert!(harness.query_by_label_contains("About 3.0 GB").is_some());
    assert!(harness.query_by_label_contains("stands still").is_some());
    let start = Automatic {
        often: Often::Start,
        kept: 5,
    };
    assert_eq!(click(&mut harness, "At each start"), set(Some(start)));
    assert_eq!(click(&mut harness, "10"), set(Some(hour(10))));
    assert_eq!(flip(&mut harness), set(None));
    // What is kept before going back does not stay forever then.
    let wish = (
        "clean-leopard".into(),
        "Automatic 1".into(),
        SnapshotUse::GoBack,
    );
    harness.state_mut().0.sure_snapshot = Some(wish);
    harness.run_steps(3);
    assert!(
        harness
            .query_by_label_contains("goes for good after")
            .is_some()
    );
}

/// The first disk of a machine that is off was checked.
fn with_check(condition: DiskCondition) -> Model {
    let mut model = example();
    model.open(open("clean-leopard"));
    model.tab = Tab::Settings;
    let is_clean = condition == DiskCondition::NothingFound;
    let findings = match condition {
        DiskCondition::Damaged(_) => vec![
            "\"Macintosh HD\": two files use the same space (at 0x1f400000)".into(),
            "\"Macintosh HD\": the volume's count of free space is wrong (at 0x8430)".into(),
        ],
        _ => vec![],
    };
    let check = DiskCheck {
        size: 21_474_836_480,
        files: 14_800_000_000,
        used: Some(11_200_000_000),
        condition,
        findings,
        can_give_back: if is_clean { 3_400_000_000 } else { 0 },
        has_layers: false,
        is_fixed: false,
    };
    let disk = ("clean-leopard".to_string(), false);
    model.checks.insert(disk, check);
    model
}

fn job(number: u64, kind: JobKind, result: Option<Result<String, String>>) -> Job {
    Job {
        number,
        kind,
        disk: ("clean-leopard".into(), number > 1),
        machine: "Clean Leopard".into(),
        done: 5_000_000_000,
        all: 12_000_000_000,
        is_cancelled: false,
        result,
    }
}

#[test]
fn disks_are_checked_and_shrunk() {
    let mut model = with_check(DiskCondition::NothingFound);
    // Between two sizes to choose, as from an image
    for machine in model.machines.iter_mut().flatten() {
        machine.disk_sizes[0] = Some(41 << 29);
    }
    let checks = std::mem::take(&mut model.checks);
    let mut harness = use_pages(model, SIZE);
    harness.get_by_label_contains("20.5 GB now. It can become larger");
    let id = || "clean-leopard".to_string();
    assert!(
        harness
            .query_by_label_contains("was not checked yet")
            .is_some()
    );
    let check = [Action::CheckDisk(id(), false)];
    assert_eq!(click(&mut harness, "Check disk"), check);
    harness.state_mut().0.checks = checks;
    harness.run_steps(3);
    assert!(harness.query_by_label("Nothing wrong found").is_some());
    // All sizes of the disk count like those to choose.
    harness.get_by_label("10.4 GB used by the machine. The file on this computer has 13.8 GB.");
    harness.get_by_label_contains("3.2 GB are empty");
    assert_eq!(click(&mut harness, "Check disk again"), check);
    let ask = [Action::AskShrinking(id(), false)];
    assert_eq!(click(&mut harness, "Give back 3.2 GB…"), ask);
    harness.state_mut().0.sure_shrinking = Some((id(), false));
    // It takes a moment to read what goes for good.
    harness.run_steps(6);
    assert!(
        harness
            .query_by_label_contains("goes for good, not to the trash")
            .is_some()
    );
    assert_eq!(
        click(&mut harness, "Give back, old file goes for good"),
        [Action::ShrinkDisk(id(), false)]
    );
    assert_eq!(click(&mut harness, "Cancel"), [Action::CancelQuestion]);

    // With damage, nobody can say what is empty.
    harness.state_mut().0 = with_check(DiskCondition::Damaged(3));
    harness.run_steps(3);
    assert!(harness.query_by_label("Damage found in 3 places").is_some());
    assert!(
        harness
            .query_by_label_contains("Take a snapshot first")
            .is_some()
    );
    assert!(harness.query_by_label_contains("Give back").is_none());

    // Not while it runs
    harness
        .state_mut()
        .0
        .set_status("clean-leopard", Status::Running);
    harness.state_mut().0.tab = Tab::Settings;
    harness.run_steps(3);
    assert!(harness.query_by_label("Damage found in 3 places").is_none());
    assert_eq!(click(&mut harness, "Check disk"), []);
}

/// Blocks of zeros take no space, which nobody has to know.
#[test]
fn files_that_are_smaller_than_the_disk_are_no_riddle() {
    let used = 6_500_000_000;
    let only_used = "6.1 GB used by the machine.";
    // The last one is larger, but has the same number.
    for (files, text) in [
        (6_400_000_000, only_used.to_string()),
        (used, only_used.into()),
        (used + 1_000_000, only_used.into()),
        (
            used + 1_000_000_000,
            format!("{only_used} The file on this computer has 7 GB."),
        ),
    ] {
        let mut model = with_check(DiskCondition::NothingFound);
        let check = model.checks.values_mut().next().unwrap();
        (check.files, check.used) = (files, Some(used));
        use_pages(model, SIZE).get_by_label(&text);
    }
    // Without the first number, the second one is all that there is.
    let mut model = with_check(DiskCondition::Unknown);
    let check = model.checks.values_mut().next().unwrap();
    (check.files, check.used) = (6_400_000_000, None);
    use_pages(model, SIZE).get_by_label(
        "Nobody can say how much the machine uses. The file on this computer has 6 GB.",
    );
}

#[test]
fn jobs_are_at_the_left() {
    let mut model = example();
    model.jobs = vec![
        job(1, JobKind::Check, None),
        job(2, JobKind::Shrink, Some(Err("the disk is full".into()))),
    ];
    let mut harness = use_pages(model, SIZE);
    let what = "Checking the disk of Clean Leopard";
    assert!(harness.query_by_label(&format!("{what}: 41 %")).is_some());
    let cancel = click(&mut harness, &format!("Cancel: {what}"));
    assert_eq!(cancel, [Action::CancelJob(1)]);
    assert!(
        harness
            .query_by_label_contains("the disk is full")
            .is_some()
    );
    let close = click(
        &mut harness,
        "Close: Shrinking the second disk of Clean Leopard",
    );
    assert_eq!(close, [Action::CloseJob(2)]);
}

#[test]
fn machines_are_cloned() {
    let mut harness = use_pages(with_copies(), SIZE);
    let clone = |id: &str, name: &str, kind| {
        [Action::Clone {
            id: id.into(),
            name: name.into(),
            kind,
            keeps_address: false,
        }]
    };
    let wanted = click(&mut harness, "Clone machine");
    let expected = clone("clean-leopard", "Clean Leopard copy", CloneKind::Linked);
    assert_eq!(wanted, expected);
    click(&mut harness, "Full copy");
    harness.state_mut().0.clone_name = Some("Mine".into());
    harness.run_steps(3);
    let wanted = click(&mut harness, "Clone machine");
    assert_eq!(wanted, clone("clean-leopard", "Mine", CloneKind::Full));
    let label = "Keep the network address";
    harness.get_by_role_and_label(Role::CheckBox, label).click();
    harness.run_steps(3);
    let wanted = click(&mut harness, "Clone machine");
    let [Action::Clone { keeps_address, .. }] = &wanted[..] else {
        panic!("{wanted:?}");
    };
    assert!(keeps_address);
    let wanted = click(&mut harness, "Use as template");
    assert_eq!(wanted, [Action::SetTemplate("clean-leopard".into(), true)]);

    // The template is only on the page for new machines.
    harness.state_mut().0.open(Page::New);
    harness.run_steps(3);
    let page = open("leopard-10.5.8");
    let wanted = click(&mut harness, "Leopard 10.5.8");
    assert_eq!(
        wanted,
        [Action::Open(page.clone()), Action::Show(Tab::Copies)]
    );
    harness.state_mut().0.open(page);
    harness.state_mut().0.tab = Tab::Copies;
    harness.run_steps(3);
    assert!(harness.query_by_label("Start").is_none());
    let wanted = click(&mut harness, "Create machine");
    let expected = clone("leopard-10.5.8", "Leopard 10.5.8 2", CloneKind::Linked);
    assert_eq!(wanted, expected);
    let again = [Action::SetTemplate("leopard-10.5.8".into(), false)];
    assert_eq!(click(&mut harness, "Make it a machine"), again);
    assert_eq!(
        click(&mut harness, "Settings"),
        [Action::Show(Tab::Settings)]
    );
    harness.state_mut().0.tab = Tab::Settings;
    harness.run_steps(3);
    assert_eq!(click(&mut harness, "Make it a machine"), again);
}

#[test]
fn discarding_is_explained_first() {
    let mut harness = use_pages(with_copies(), SIZE);
    let id = || "clean-leopard".to_string();
    assert!(harness.query_by_label_contains("lost for good").is_none());
    let wanted = click(&mut harness, "Discard changes…");
    assert_eq!(wanted, [Action::AskDiscarding(id())]);
    harness.state_mut().0.sure_discarding = Some(id());
    harness.run_steps(3);
    assert!(harness.query_by_label_contains("lost for good").is_some());
    let wanted = click(&mut harness, "Discard from now on");
    assert_eq!(wanted, [Action::SetDiscarding(id(), true)]);
    harness.state_mut().0 = discarding();
    harness.run_steps(3);
    assert!(
        harness
            .query_by_label_contains("everything since its start is lost")
            .is_some()
    );
    assert_eq!(click(&mut harness, "Take snapshot"), []);
    let wanted = click(&mut harness, "Keep changes again");
    assert_eq!(wanted, [Action::SetDiscarding(id(), false)]);
}

fn discarding() -> Model {
    let mut model = with_copies();
    for machine in model.machines.iter_mut().flatten() {
        if machine.id == "clean-leopard" {
            machine.settings.as_mut().unwrap().discards_changes = true;
        }
    }
    model
}

#[test]
fn disks_become_larger() {
    let mut model = example();
    model.open(open("clean-leopard"));
    let mut harness = use_pages(model, SIZE);
    let enlarge = |size| [Action::EnlargeDisk("clean-leopard".into(), false, size)];
    assert_eq!(click(&mut harness, "Enlarge disk to 40 GB"), enlarge(40));
    click(&mut harness, "120 GB");
    assert_eq!(click(&mut harness, "Enlarge disk to 120 GB"), enlarge(120));
}

#[test]
fn speed_shows_only_what_was_measured() {
    // Nothing tells it: no guess, and no room for it
    for page in [Page::All, open("leopard")] {
        let mut model = side_by_side();
        model.open(page);
        let harness = use_pages(model, SIZE);
        assert!(harness.query_by_label_contains("peed").is_none());
    }

    let harness = use_pages(with_speeds(), [1280.0, 2400.0]);
    for text in [
        "Leopard: Full speed. Your computer keeps up",
        "Resting: Full speed. Has little to do",
        "Video work: 40 % of full speed. Your computer cannot keep up",
        "Not measured: Speed not known.",
        "Classic games: Paused. Its time stands still",
        "Tiger: Suspended. Continues where it was",
        "Clean Leopard: Off.",
    ] {
        harness.get_by_label(&format!("Speed of {text}"));
    }
    let page = |id| {
        let mut model = with_speeds();
        model.open(open(id));
        use_pages(model, SIZE)
    };
    page("video-work").get_by_label_contains("Speed of Video work: 40 %");
    let harness = page("not-measured");
    assert!(harness.query_by_label_contains("Speed of").is_none());
}

/// It would answer the question, or hide what is asked. But it does not go away, and
/// everything stays in the window.
#[test]
fn full_screen_waits_for_answers() {
    type Ask = fn(&mut Model);
    fn sure(model: &mut Model, power: Power) {
        model.sure = Some(("leopard".into(), power));
    }
    let questions: [(&str, Ask); 5] = [
        ("off", |model| sure(model, Power::Off)),
        ("reset", |model| sure(model, Power::Reset)),
        ("suspend", |model| sure(model, Power::Suspend)),
        ("text", |model| {
            model.sure_text = Some(("leopard".into(), "two\nlines".into()));
        }),
        ("close", |model| model.asks_to_close = true),
    ];
    for page in [open("leopard"), Page::Running] {
        for width in [760.0, 900.0, 1100.0, 1148.0, 1280.0, 1600.0] {
            let mut model = with_usb(Some(UsbState::InMachine));
            model = with_screen(model, "leopard");
            model.open(page.clone());
            model.use_screen("leopard");
            let mut harness = use_pages(model, [width, 2400.0]);
            harness.run_steps(2);
            assert!(is_enabled(&harness, "Full screen"));
            let place = harness.get_by_label("Full screen").rect();
            for (name, ask) in &questions {
                let (model, _) = harness.state_mut();
                ask(model);
                assert_eq!(model.can_fill(), None);
                harness.run_steps(2);
                let name = format!("{page:?}, {width}, {name}");
                assert!(!is_enabled(&harness, "Full screen"), "{name}");
                let now = harness.get_by_label("Full screen").rect();
                let is_longer = harness.state().0.sure.is_some();
                assert!(is_longer || now == place, "{name}: {now}, {place}");
                // The page has an edge, and on the page of all that run, a card has one.
                let edge = 8.0
                    + if page == Page::Running {
                        26.0 + 20.0
                    } else {
                        26.0
                    };
                assert!(now.right() <= width - edge, "{name}: {now}");
                let (model, _) = harness.state_mut();
                model.cancel_question();
                harness.run_steps(2);
                assert!(is_enabled(&harness, "Full screen"), "{name}");
            }
        }
    }
}

fn is_enabled(harness: &Harness<'static, State>, button: &str) -> bool {
    let button = harness.get_by_role_and_label(Role::Button, button);
    !button.accesskit_node().is_disabled()
}

/// A model without its question, what asks it, how its text begins, and its last button
type Question = (Model, fn(&mut Model), &'static str, &'static str);

fn questions_in_pages() -> Vec<Question> {
    const CLEAN: &str = "clean-leopard";
    fn ask_snapshot(model: &mut Model, purpose: SnapshotUse) {
        model.sure_snapshot = Some((CLEAN.into(), "After installing".into(), purpose));
    }
    let mut trash = with_copies();
    trash.open(Page::Trash);
    let mut text = with_screen(example(), "leopard");
    text.open(Page::Running);
    text.use_screen("leopard");
    let mut usb = asked_usb(true);
    usb.sure_usb = None;
    let mut assistants = with_assistants();
    assistants.open(Page::Settings);
    assistants.program_tab = ProgramTab::Assistants;
    let mut snapshot = with_copies();
    snapshot.chosen_snapshot = Some("After installing".into());
    vec![
        (
            with_copies(),
            |model| model.sure_discarding = Some(CLEAN.into()),
            "From now on, everything",
            "Cancel",
        ),
        (
            snapshot,
            |model| ask_snapshot(model, SnapshotUse::GoBack),
            "Go back to “After installing”?",
            "Cancel",
        ),
        (
            with_check(DiskCondition::NothingFound),
            |model| model.sure_shrinking = Some((CLEAN.into(), false)),
            "The disk is written again",
            "Cancel",
        ),
        (
            with_writing(ShareWriting::Off, false),
            |model| {
                let question = ShareQuestion::Write(path("vBlub Shared"));
                model.share_question = Some((CLEAN.into(), question));
            },
            "Mac OS can then change and delete",
            "Allow",
        ),
        (
            with_old_versions(),
            |model| {
                let question = ShareQuestion::Empty(path("vBlub Shared"));
                model.share_question = Some((CLEAN.into(), question));
            },
            "This removes 3 files for good",
            "Remove for good",
        ),
        (
            usb,
            |model| model.sure_usb = asked_usb(true).sure_usb,
            "Give “Example Stick” to",
            "Keep it here",
        ),
        (
            trash,
            |model| model.sure_trash = model.trash.clone().ok(),
            "Destroy all of this for good?",
            "Cancel",
        ),
        (
            assistants,
            |model| model.sure_deeds = true,
            "Empty the list for good?",
            "Cancel",
        ),
        (
            text,
            |model| model.sure_text = Some(("leopard".into(), "one\ntwo".into())),
            "The text has 2 lines",
            "Cancel",
        ),
    ]
}

/// They open where their button is, which can be at the edge of the window.
#[test]
fn questions_open_in_view() {
    // A narrow window, and the smallest one
    let mut moved = 0;
    for height in [860.0, 480.0] {
        for (model, ask, text, button) in questions_in_pages() {
            let mut harness = use_pages(model, [760.0, height]);
            harness.run_steps(3);
            assert!(harness.query_by_label_contains(text).is_none(), "{text}");
            ask(&mut harness.state_mut().0);
            harness.run_steps(8);
            let top = harness.get_by_label_contains(text).rect().top();
            let bottom = harness.get_by_label(button).rect().bottom();
            let name = format!("{height}, {text}: {top} to {bottom}");
            assert!(top >= 0.0, "{name}");
            // One that is higher than the window begins at its top.
            assert!(bottom <= height || top < 40.0, "{name}");
            // Only once: then the page belongs to the person again.
            let above = egui::vec2(0.0, 5000.0);
            harness.event(egui::Event::PointerMoved(egui::pos2(600.0, height / 2.0)));
            harness.event(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: above,
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: egui::Modifiers::NONE,
            });
            harness.run_steps(8);
            let now = harness.get_by_label_contains(text).rect().top();
            harness.run_steps(8);
            let later = harness.get_by_label_contains(text).rect().top();
            assert!(now >= top && now == later, "{name}, then {now}, {later}");
            moved += usize::from(now > height);
        }
    }
    // Otherwise this tests nothing.
    assert!(moved > 10, "{moved}");
}

/// The question is where the button was that asked.
#[test]
fn double_clicks_answer_nothing() {
    let mut model = with_copies();
    model.open(Page::Trash);
    let mut harness = use_pages_at(model, SIZE, 0.05);
    assert_eq!(click(&mut harness, "Empty trash…"), [Action::AskEmptyTrash]);
    harness.state_mut().0.sure_trash = harness.state().0.trash.clone().ok();
    harness.step();
    harness.get_by_label("Destroy for good").click();
    harness.step();
    assert_eq!(harness.state().1, []);
    harness.run_steps(12);
    let wanted = click(&mut harness, "Destroy for good");
    assert_eq!(wanted, [Action::EmptyTrash]);
    // Again after it was away
    harness.state_mut().0.sure_trash = None;
    harness.run_steps(3);
    harness.state_mut().0.sure_trash = harness.state().0.trash.clone().ok();
    harness.step();
    harness.get_by_label("Destroy for good").click();
    harness.step();
    assert_eq!(harness.state().1, []);
}

/// The list comes from a script that needs more than this test may use.
#[test]
fn list_of_crates_fits_cargo_lock() {
    let list = include_str!("../../../packages/crates.txt").lines();
    let list = list.filter(|line| !line.starts_with('#'));
    let mut listed: Vec<_> = list
        .map(|line| {
            let mut parts = line.split('\t');
            (parts.next().unwrap(), parts.next().unwrap())
        })
        .collect();
    let value = |line: Option<&'static str>, name| {
        let line = line?.strip_prefix(name)?.strip_prefix(" = \"")?;
        line.strip_suffix('"')
    };
    let packages = include_str!("../../../Cargo.lock").split("[[package]]\n");
    let mut locked: Vec<_> = packages
        .filter_map(|package| {
            let mut lines = package.lines();
            let crate_ = (
                value(lines.next(), "name")?,
                value(lines.next(), "version")?,
            );
            // Those of vBlub have no source.
            value(lines.next(), "source").map(|_| crate_)
        })
        .collect();
    listed.sort_unstable();
    locked.sort_unstable();
    assert!(locked.len() > 100);
    let missing: Vec<_> = locked.iter().filter(|one| !listed.contains(one)).collect();
    let old: Vec<_> = listed.iter().filter(|one| !locked.contains(one)).collect();
    assert!(
        missing.is_empty() && old.is_empty(),
        "packages/crates.txt lacks {missing:?} and still has {old:?}. To write it again: \
         python3 packages/make.py --crates"
    );
}

#[test]
fn trash_says_what_gets_lost() {
    let mut harness = use_pages(with_copies(), SIZE);
    let wanted = click(&mut harness, "Trash (12.3 GB) ");
    assert_eq!(wanted, [Action::Open(Page::Trash)]);
    harness.state_mut().0.open(Page::Trash);
    harness.run_steps(3);
    let wanted = click(&mut harness, "Empty trash…");
    assert_eq!(wanted, [Action::AskEmptyTrash]);
    let model = &mut harness.state_mut().0;
    model.sure_trash = model.trash.clone().ok();
    // What comes later was not in the question.
    model.trash.as_mut().unwrap().items[0].title = "Something new".into();
    harness.run_steps(3);
    assert!(harness.query_by_label("Old Tiger").is_some());
    assert!(harness.query_by_label("Something new").is_none());
    assert_eq!(click(&mut harness, "Cancel"), [Action::CancelQuestion]);
    let wanted = click(&mut harness, "Destroy for good");
    assert_eq!(wanted, [Action::EmptyTrash]);
}

fn pages() -> Vec<(&'static str, Model)> {
    let page = |page| {
        let mut model = example();
        model.open(page);
        model
    };
    let mut draft = page(open("clean-leopard"));
    let machine = draft.selected().unwrap().clone();
    let mut changed = vblub_app::model::Draft::new(machine.settings.as_ref().unwrap());
    changed.memory = 2048;
    draft.drafts.insert(machine.id, changed);
    let mut notice = example();
    notice.complain("Tiger: cannot start: a longer explanation that needs more than one line");
    let newer = page(open("clean-leopard"));
    let newer = from_a_newer_version(newer);
    let mut damaged = Model::default();
    let mut broken = self::machine("Broken", Status::Damaged, 1);
    broken.settings = Err("machine.json is damaged".into());
    damaged.set_machines(vec![broken]);
    damaged.open(open("broken"));
    let mut closing = example();
    closing.is_closing = true;
    closing.set_status("leopard", Status::Suspending);
    let mut empty = Model::default();
    empty.set_machines(vec![]);
    let mut others = example();
    let mut machines = others.machines.take().unwrap();
    let leopard = machines.iter_mut().find(|m| m.id == "leopard");
    leopard.unwrap().graphics = Graphics::Radeon9700;
    machines.push(self::machine("Test", Status::Off, 256));
    others.set_machines(machines);
    vec![
        ("all", example()),
        ("newer", newer),
        ("all-newer", from_a_newer_version(example())),
        ("empty", empty),
        ("elsewhere-one", with_strangers(&["Tiger"])),
        (
            "elsewhere-several",
            with_strangers(&["Tiger", "Leopard", "Clean Leopard"]),
        ),
        (
            "elsewhere-machine",
            on_page(with_strangers(&["Clean Leopard"]), "clean-leopard"),
        ),
        (
            "elsewhere-suspended",
            on_page(with_strangers(&["Tiger"]), "tiger"),
        ),
        ("others", others),
        ("speed", with_speeds()),
        ("full-bar-slow", busy_bar()),
        ("full-bar-resting", with_bar(with_speeds(), "resting")),
        ("full-bar-folded", {
            let mut model = busy_bar();
            model.preferences.folds_graphs = true;
            model
        }),
        ("full-bar-muted", {
            let mut model = busy_bar();
            model.muted.insert("video-work".into(), true);
            model
        }),
        ("full-bar-paused", {
            let mut model = busy_bar();
            model.set_status("video-work", Status::Paused);
            model.check_full_screen();
            model
        }),
        ("full-bar-disc", {
            let mut model = busy_bar();
            model.full_screen.as_mut().unwrap().menu = Some(Menu::Disc);
            model
        }),
        ("full-bar-reset", {
            let mut model = busy_bar();
            model.full_screen.as_mut().unwrap().menu = Some(Menu::More);
            model.sure = Some(("video-work".into(), Power::Reset));
            model
        }),
        ("full-bar-machines", with_others()),
        ("full-bar-problem", {
            let mut model = busy_bar();
            model.complain("Video work: the disk of this computer is full");
            model.check_full_screen();
            model
        }),
        ("forwards", with_forwards()),
        ("open-port", with_open_port(Status::Off)),
        ("open-port-running", {
            let mut model = with_open_port(Status::Running);
            model.tab = Tab::Screen;
            model
        }),
        ("open-port-chosen", {
            let mut model = with_open_port(Status::Running);
            model.open(Page::Running);
            model.chosen = Some("tiger".into());
            model
        }),
        ("closed-port", {
            let mut model = with_open_port(Status::Off);
            model.preferences.allowed.home_network = false;
            model
        }),
        ("closed-port-edited", {
            let mut model = with_open_port(Status::Off);
            model.preferences.allowed.home_network = false;
            model.query = "home".into();
            model
        }),
        ("closed-port-running", {
            let mut model = with_open_port(Status::Running);
            model.preferences.allowed.home_network = false;
            model.openness.insert("tiger".into(), Openness::Closed);
            model.tab = Tab::Screen;
            model
        }),
        ("closed-port-chosen", {
            let mut model = with_open_port(Status::Running);
            model.preferences.allowed.home_network = false;
            model.openness.insert("tiger".into(), Openness::Closed);
            model.open(Page::Running);
            model.chosen = Some("tiger".into());
            model
        }),
        ("still-open", {
            let mut model = with_open_port(Status::Running);
            model.preferences.allowed.home_network = false;
            model.openness.insert("tiger".into(), still_open());
            model.tab = Tab::Screen;
            model
        }),
        ("viewers", with_viewers()),
        ("assistants", with_assistants()),
        ("assistants-off", {
            let mut model = with_assistants();
            model.assistants = Ok(AssistantSettings::default());
            model.deeds = Ok(vec![]);
            model.last_heard = None;
            model
        }),
        ("assistants-machine", {
            let mut model = with_assistants();
            model.open(open("leopard"));
            model.tab = Tab::Assistants;
            model
        }),
        ("share-writing-off", with_writing(ShareWriting::Off, false)),
        ("share-writing-asked", {
            let mut model = with_writing(ShareWriting::Off, false);
            model.share_question = Some((
                "clean-leopard".into(),
                ShareQuestion::Write(path("vBlub Shared")),
            ));
            model
        }),
        (
            "share-writing-asked-with-others",
            with_other_writers(&[("tiger", "vBlub Shared")]),
        ),
        ("share-writing-asked-with-assistant", {
            let mut model = with_writing(ShareWriting::Off, true);
            model.share_question = Some((
                "clean-leopard".into(),
                ShareQuestion::Write(path("vBlub Shared")),
            ));
            model
        }),
        ("share-writing-on", with_old_versions()),
        ("share-writing-emptied", {
            let mut model = with_old_versions();
            model.share_question = Some((
                "clean-leopard".into(),
                ShareQuestion::Empty(path("vBlub Shared")),
            ));
            model
        }),
        (
            "share-writing-untried",
            with_untried_writing("windows", ShareWriting::Off),
        ),
        ("share-writing-no-room", without_its_version(true)),
        ("share-writing-no-place", without_its_version(false)),
        ("last-version", with_last_version(Power::Suspend, false)),
        ("last-versions", {
            let mut model = with_last_version(Power::Suspend, false);
            model.last_versions[0].files = vec!["Letter.txt".into(), "Pictures of 1998".into()];
            model
        }),
        ("last-version-returning", with_version_on_its_way()),
        (
            "last-version-unknown",
            with_unknown_version(Power::Off, false),
        ),
        (
            "last-version-unknown-suspend",
            with_unknown_version(Power::Suspend, false),
        ),
        ("version-unknown-off", {
            let mut model = with_unknown_version(Power::Off, true);
            model.last_versions.clear();
            model
        }),
        ("version-without-end", {
            let mut model = with_last_version(Power::Off, true);
            model.last_versions.clear();
            model
        }),
        (
            "last-version-delete",
            with_last_version(Power::Delete, true),
        ),
        ("share-writing-and-assistant", with_both()),
        ("slow-clock", with_slow_clock()),
        ("no-card", with_no_card(true)),
        ("viewers-elsewhere", {
            let mut model = with_viewers();
            for machine in model.machines.iter_mut().flatten() {
                machine.elsewhere = Some(only_viewers(false));
            }
            model
        }),
        ("viewers-damaged", {
            let mut model = with_viewers();
            for machine in model.machines.iter_mut().flatten() {
                machine.viewers = Err("vnc.json is damaged or from another version".into());
            }
            model
        }),
        ("network", {
            let mut model = with_forwards();
            model.shows_everything = true;
            model
        }),
        ("network-this-computer", {
            let mut model = with_reach();
            model.shows_everything = true;
            model
        }),
        ("network-ports", {
            let mut model = with_reach();
            model.query = "ports of this computer".into();
            model
        }),
        ("network-address", {
            let mut model = with_reach();
            model.query = "dhcp".into();
            model
        }),
        ("shared-network", with_shared_network()),
        ("new-copy", with_image(image(false))),
        ("new-copying", copying()),
        ("speed-page", {
            let mut model = with_speeds();
            model.open(open("video-work"));
            model
        }),
        ("speed-paused", {
            let mut model = with_speeds();
            model.open(open("video-work"));
            model.set_status("video-work", Status::Paused);
            model
        }),
        ("table", {
            let mut model = grouped();
            model.is_table = true;
            let usage = Usage {
                processor: 62,
                disks: 4_400_000,
                network: 12_000,
                ..Usage::default()
            };
            model.usage.insert("leopard".into(), usage);
            model
        }),
        ("side", side_by_side()),
        ("side-empty", {
            let mut model = side_by_side();
            model.set_machines(vec![]);
            model
        }),
        ("groups", {
            let mut model = grouped();
            model.starting.insert("daily use".into());
            model
        }),
        ("group", {
            let mut model = grouped();
            model.open(open("tiger"));
            model.shows_everything = true;
            model
        }),
        ("warnings", {
            let mut model = page(open("clean-leopard"));
            for machine in model.machines.iter_mut().flatten() {
                let settings = machine.settings.as_mut().unwrap();
                settings.system = System::MacOsX;
                settings.memory = 256;
                settings.mac_address = "02:00:00:00:00:01".to_string().try_into().unwrap();
            }
            model
        }),
        ("disc", {
            let mut model = page(open("leopard"));
            model.tab = Tab::Settings;
            model.query = "disc".into();
            model
        }),
        ("second-disk", {
            let mut model = example();
            model.open(open("clean-leopard"));
            model.query = "hard disk".into();
            model
        }),
        ("lock", {
            let mut model = page(open("clean-leopard"));
            for machine in model.machines.iter_mut().flatten() {
                machine.settings.as_mut().unwrap().locked = true;
            }
            model
        }),
        ("new", page(Page::New)),
        ("off", draft),
        ("address", {
            let mut model = page(open("clean-leopard"));
            model.query = "clone".into();
            model
        }),
        ("running", page(open("leopard"))),
        ("locked", {
            let mut model = page(open("leopard"));
            model.tab = Tab::Settings;
            model
        }),
        ("suspended", page(open("tiger"))),
        ("notice", notice),
        ("empty", {
            let mut model = Model::default();
            model.set_machines(vec![]);
            model
        }),
        ("damaged", damaged),
        ("copies", with_copies()),
        ("copies-question", {
            let mut model = with_copies();
            let name = "After installing".into();
            let wish = ("clean-leopard".into(), name, SnapshotUse::GoBack);
            model.sure_snapshot = Some(wish);
            model
        }),
        ("copies-automatic", with_automatic()),
        ("copies-automatic-only", {
            let mut model = with_automatic();
            let mut machines = model.machines.iter_mut().flatten();
            let machine = machines.find(|one| one.id == "clean-leopard").unwrap();
            machine.snapshots = Ok(vec![]);
            machine.now.before = None;
            model
        }),
        ("copies-chosen", {
            let mut model = with_copies();
            model.chosen_snapshot = Some("Before the update".into());
            model
        }),
        ("copies-question-memory", {
            let mut model = with_copies();
            let name = "Before the update".into();
            let wish = ("clean-leopard".into(), name, SnapshotUse::GoBack);
            model.sure_snapshot = Some(wish);
            model
        }),
        ("discarding", discarding()),
        ("discarding-question", {
            let mut model = with_copies();
            model.sure_discarding = Some("clean-leopard".into());
            model
        }),
        ("copies-running", {
            let mut model = with_copies();
            model.open(open("leopard"));
            model.tab = Tab::Copies;
            model
        }),
        ("template", {
            let mut model = with_copies();
            model.open(open("leopard-10.5.8"));
            model.tab = Tab::Copies;
            model
        }),
        ("template-settings", {
            let mut model = with_copies();
            model.open(open("leopard-10.5.8"));
            model
        }),
        ("new-mac-os-9", {
            let mut model = example();
            model.open(Page::New);
            let machines = model.machines.clone().unwrap();
            model.new.choose(System::MacOs9, &machines);
            model
        }),
        ("new-from-template", {
            let mut model = with_copies();
            model.open(Page::New);
            model
        }),
        ("trash", {
            let mut model = with_copies();
            model.open(Page::Trash);
            model
        }),
        ("trash-question", {
            let mut model = with_copies();
            model.open(Page::Trash);
            model.sure_trash = model.trash.clone().ok();
            model
        }),
        ("closing", closing),
        ("ask-to-close", {
            let mut model = example();
            model.asks_to_close = true;
            model
        }),
        ("no-library", {
            let mut model = Model::default();
            let problem = "the folder of the machines, /drive/machines, is not there; maybe its \
                           drive is not connected";
            model.library_problem = Some(problem.into());
            model
        }),
        (
            "shared-folder-off",
            with_share("clean-leopard", Status::Off, false),
        ),
        (
            "shared-folder",
            with_share("clean-leopard", Status::Off, true),
        ),
        (
            "shared-folder-mac-os-9",
            with_share("classic-games", Status::Running, true),
        ),
        ("shared-folder-lost", {
            let mut model = with_share("clean-leopard", Status::Off, true);
            model.query = "connection".into();
            let saved = model.machine("clean-leopard").unwrap().settings.clone();
            let mut draft = vblub_app::model::Draft::new(&saved.unwrap());
            draft.network = Network::None;
            model.drafts.insert("clean-leopard".into(), draft);
            model
        }),
        ("shared-folder-other-network", {
            let mut model = with_share("clean-leopard", Status::Off, false);
            let mut machines = model.machines.iter_mut().flatten();
            let machine = machines.find(|m| m.id == "clean-leopard").unwrap();
            machine.settings.as_mut().unwrap().network = Network::None;
            model
        }),
        ("settings", with_preferences()),
        ("shortcuts-listening", {
            let mut model = page(Page::Settings);
            let mut listening = Listening::new(Purpose::FullScreen);
            listening.problem = Some("Shift+A is needed for typing.".into());
            model.listening = Some(listening);
            model.preferences.shortcuts.release = Some("control+shift+f12".into());
            model
        }),
        (
            "keyboard-right-control",
            with_keyboard(CommandKey::RightControl),
        ),
        ("keyboard-alt", with_keyboard(CommandKey::Alt)),
        ("keyboard-every-key", {
            let mut model = with_keyboard(CommandKey::Windows);
            model.can_take_keyboard = true;
            model.preferences.takes_whole_keyboard = true;
            model
        }),
        ("shortcuts-damaged", {
            let mut model = page(Page::Settings);
            model.preferences.shortcuts.release = Some("teapot".into());
            model
        }),
        ("real-disks", {
            let mut model = with_real_disks();
            model.query = "real".into();
            model
        }),
        (
            "disk-missing",
            with_disk_trouble(RealDiskState::Missing, None),
        ),
        (
            "disk-mounted",
            with_disk_trouble(RealDiskState::Mounted, Some("/Volumes/Old")),
        ),
        (
            "disk-no-password",
            with_disk_trouble(
                RealDiskState::Missing,
                Some("cannot open QUANTUM FIREBALL (40.0 GB): nobody gave the password"),
            ),
        ),
        (
            "disk-changed",
            with_disk_trouble(RealDiskState::Changed, Some("not shown")),
        ),
        (
            "disk-given-up",
            with_disk_trouble(RealDiskState::GivenUp, None),
        ),
        ("disk-closing", {
            let mut model = with_disk_trouble(RealDiskState::GivenUp, None);
            model.asks_to_close = true;
            model
        }),
        ("disk-in-use", with_disk_in_use()),
        ("usb-ports-off", {
            let mut model = with_usb(None);
            let mut machines = model.machines.iter_mut().flatten();
            let machine = machines.find(|machine| machine.id == "leopard").unwrap();
            machine.status = Status::Off;
            machine.settings.as_mut().unwrap().usb_ports = false;
            model
        }),
        ("usb-offered", with_usb(None)),
        ("usb-question", asked_usb(true)),
        ("usb-ejecting", with_usb(Some(UsbState::Ejecting))),
        ("usb-password", with_usb(Some(UsbState::AsksPassword))),
        ("usb-in-machine", with_usb(Some(UsbState::InMachine))),
        ("usb-back-question", asked_usb(false)),
        ("usb-giving-back", with_usb(Some(UsbState::GivingBack))),
        ("usb-given-back", with_usb(Some(UsbState::GivenBack))),
        (
            "usb-back-empty",
            with_empty_stick(Some(UsbState::GivenBack)),
        ),
        ("usb-pulled-out", with_usb(Some(UsbState::PulledOut))),
        (
            "usb-failed",
            with_usb(Some(UsbState::Failed {
                why: "nobody gave the password".into(),
                is_here: true,
            })),
        ),
        ("running-usb", {
            let mut model = with_usb(Some(UsbState::InMachine));
            model.tab = Tab::Screen;
            model
        }),
        ("suspending-usb", {
            let mut model = with_usb(Some(UsbState::InMachine));
            _ = model.confirm("leopard", Power::Suspend);
            model
        }),
        ("closing-usb", {
            let mut model = with_usb(Some(UsbState::InMachine));
            model.asks_to_close = true;
            model
        }),
        ("real-disks-chosen", {
            let mut model = with_real_disks();
            model.query = "real".into();
            let Some(Ok(disks)) = &model.real_disks else {
                unreachable!()
            };
            let chosen = Some(ChosenDisk::new(&disks.offered[0]));
            let mut machines = model.machines.iter_mut().flatten();
            let machine = machines.find(|machine| machine.id == "clean-leopard");
            machine.unwrap().settings.as_mut().unwrap().real_disk = chosen;
            model
        }),
        ("disks", {
            let mut model = with_check(DiskCondition::NothingFound);
            model.query = "hard disk".into();
            model.jobs = vec![
                job(1, JobKind::Check, Some(Ok("Nothing wrong found".into()))),
                job(2, JobKind::Shrink, None),
            ];
            model
        }),
        ("disks-damaged", {
            let mut model = with_check(DiskCondition::Damaged(3));
            model.query = "hard disk".into();
            model
        }),
        ("disks-question", {
            let mut model = with_check(DiskCondition::NothingFound);
            model.query = "hard disk".into();
            model.sure_shrinking = Some(("clean-leopard".into(), false));
            model
        }),
        ("settings-home-network", {
            let mut model = with_preferences();
            model.preferences.allowed.home_network = true;
            model.openness.insert("leopard".into(), Openness::Open);
            model
        }),
        ("settings-first", {
            let mut model = Model::default();
            model.set_machines(vec![]);
            model.library = path("a folder/with a long name/in which/somebody has/the machines");
            model.open(Page::Settings);
            model
        }),
        ("settings-problem", {
            let mut model = with_preferences();
            let problem = "/home/me/vblub.json belongs to another version of vBlub (format 9)";
            model.preferences_problem = Some(problem.into());
            model
        }),
        ("about", about()),
        ("licences", page(Page::Licences)),
        ("licences-openbios", {
            let mut model = page(Page::Licences);
            model.licence = Licence::OpenBios;
            model
        }),
        ("licences-crates", {
            let mut model = page(Page::Licences);
            model.licence = Licence::Crates;
            model
        }),
        ("report", {
            let mut model = page(Page::Report);
            let line = "System:     macOS 13.6 (x86_64)\n";
            model.report = Some(format!("vBlub 0.1.0\n{line}\nMachine 1: Running\n"));
            model
        }),
        ("new-rom", {
            let mut model = page(Page::New);
            model.new.roms = roms();
            model.new.card = Graphics::Radeon9700;
            model.new.included_firmware = Some(path("openbios-ppc"));
            model.new.firmware = None;
            model
        }),
        ("new-no-rom", {
            let mut model = page(Page::New);
            model.new.card = Graphics::Radeon9000;
            model.new.shows_details = true;
            model
        }),
    ]
}

/// Free space at the right of each page
const MARGIN: f32 = 26.0;

/// Whether two things that people read or press are in the same place
fn find_overlap(harness: &Harness<'static, State>) -> Option<String> {
    let is_leaf = |node: &AccessKitNode<'_>| {
        let role = node.role();
        // Longer texts scroll, and only a part of them is there.
        let scrolls = node.value().is_some_and(|text| text.contains('\n'));
        !scrolls && matches!(role, Role::Button | Role::Label | Role::TextInput)
    };
    let nodes: Vec<_> = harness.query_all_by(is_leaf).collect();
    let mut pairs = nodes.iter().enumerate().flat_map(|(n, one)| {
        let others = nodes[n + 1..].iter();
        others.map(move |other| (one, other))
    });
    let overlap = pairs.find(|(one, other)| {
        let common = one.rect().shrink(1.0).intersect(other.rect().shrink(1.0));
        common.is_positive()
    });
    overlap.map(|(one, other)| format!("{one:?} and {other:?}"))
}

/// Nothing that can be pressed may be without a name, or outside of its page.
#[test]
fn everything_has_a_name_and_fits() {
    for size in [[1280.0, 2000.0], [760.0, 3400.0]] {
        for (page, model) in pages() {
            let mut harness = use_pages(model, size);
            harness.run_steps(3);
            // These are above the page.
            let is_above = |start| page.starts_with(start);
            if ![
                "closing",
                "ask-to-close",
                "disk-closing",
                "full-bar",
                "last-version",
            ]
            .into_iter()
            .any(is_above)
            {
                assert_eq!(find_overlap(&harness), None, "{page}, {size:?}");
            }
            let margin = if is_above("full-bar") { 0.0 } else { MARGIN };
            for role in [Role::Button, Role::TextInput] {
                for node in harness.query_all_by(|node| node.role() == role) {
                    let label = node.accesskit_node().label();
                    let label = label.or_else(|| {
                        let mut labels = node.accesskit_node().labelled_by();
                        labels.next().and_then(|label| label.value())
                    });
                    assert!(
                        label.as_ref().is_some_and(|label| !label.is_empty()),
                        "{page}: something has no name at {:?}",
                        node.rect()
                    );
                    let rect = node.rect();
                    let fits = rect.left() >= 0.0 && rect.right() <= size[0] - margin;
                    assert!(fits, "{page}, {size:?}: {label:?} is at {rect:?}");
                }
            }
        }
    }
}

/// Four colours, one in each corner
const COLOURS: [u32; 4] = [0x20_60a0, 0xe0_4020, 0x30_a040, 0xf0_e0c0];

fn quarters(width: usize, height: usize) -> Vec<u32> {
    let colour = |at: usize| {
        let (x, y) = (at % width, at / width);
        COLOURS[2 * x / width + 2 * (2 * y / height)]
    };
    (0..width * height).map(colour).collect()
}

/// The whole way from the machine to the window
#[test]
fn screens_reach_the_window() {
    let Some(folder) = env::var_os("VBLUB_PICTURES") else {
        return;
    };
    let _turn = turn_to_draw();
    let state = create_render_state(default_wgpu_setup(), RendererOptions::default());
    let shared = env::temp_dir().join(format!("vblub-app-screen-{}", process::id()));
    fs::create_dir(&shared).unwrap();
    let mut writer = PictureWriter::new(&shared).unwrap();
    let mut reader = PictureReader::open(writer.path()).unwrap();
    let mut screen = picture::Screen::new(&state.device, &state.queue);
    assert!(matches!(screen.update(&mut reader), Change::Off));
    assert!(matches!(screen.update(&mut reader), Change::None));
    // Rows of this width are longer in the buffer.
    writer.show(100, &quarters(100, 75));
    let size = [100, 75];
    assert!(matches!(screen.update(&mut reader), Change::Texture(_, new) if new == size));
    writer.show(640, &[0; 640 * 480]);
    let Change::Texture(view, size) = screen.update(&mut reader) else {
        panic!("no new texture");
    };
    // More often than there are buffers
    for n in 0..20 {
        writer.show(640, &[n; 640 * 480]);
        assert!(matches!(screen.update(&mut reader), Change::Contents));
    }
    writer.show(640, &quarters(640, 480));
    assert!(matches!(screen.update(&mut reader), Change::Contents));

    let mut renderer = state.renderer.write();
    let id = renderer.register_native_texture(&state.device, &view, wgpu::FilterMode::Linear);
    drop(renderer);
    let egui::TextureId::User(texture) = id else {
        panic!("not a texture of ours");
    };
    let mut model = with_screen(example(), "leopard");
    model.open(open("leopard"));
    model.keyboard = Some("leopard".into());
    let picture = ScreenPicture { texture, size };
    model.screens.get_mut("leopard").unwrap().picture = Some(picture);
    let builder = Harness::builder()
        .with_size([1280.0, 860.0])
        .with_pixels_per_point(2.0);
    let builder = builder.renderer(WgpuTestRenderer::from_render_state(state));
    let mut harness = builder
        .with_context_setup(apply_style)
        .build_ui_state(|ui, model: &mut Model| _ = views::show(ui, model), model);
    harness.run_steps(4);
    let image = harness.render().unwrap();
    image
        .save(Path::new(&folder).join("screen-1280.png"))
        .unwrap();
    let shown = harness.state().shown[0].clone();
    for (n, colour) in COLOURS.into_iter().enumerate() {
        let part = |n: usize, length: usize| (length * (1 + 2 * n) / 4) as u32;
        let x = shown.origin[0] as u32 + shown.area.left as u32 + part(n % 2, shown.area.width);
        let y = shown.origin[1] as u32 + shown.area.top as u32 + part(n / 2, shown.area.height);
        let [red, green, blue, _] = image.get_pixel(x, y).0;
        assert_eq!(u32::from_be_bytes([0, red, green, blue]), colour, "{n}");
    }
    let model = harness.state_mut();
    let screen = model.screens["leopard"].clone();
    model.screens.insert("classic-games".into(), screen);
    let mut side = side_by_side();
    side.screens = model.screens.clone();
    model.open(Page::All);
    for name in ["cards", "side-screens"] {
        harness.run_steps(4);
        let image = harness.render().unwrap();
        let name = format!("{name}-1280.png");
        image.save(Path::new(&folder).join(name)).unwrap();
        std::mem::swap(harness.state_mut(), &mut side);
    }
    // It is wider than the picture.
    let model = harness.state_mut();
    model.open(open("leopard"));
    model.enter_full_screen("leopard");
    harness.run_steps(4);
    let image = harness.render().unwrap();
    image
        .save(Path::new(&folder).join("full-1280.png"))
        .unwrap();
    harness.state_mut().keyboard = None;
    harness.run_steps(4);
    let bar = harness.render().unwrap();
    bar.save(Path::new(&folder).join("full-bar-1280.png"))
        .unwrap();
    assert_eq!(image.get_pixel(20, 800).0, [0, 0, 0, 255]);
    let place = image.height() * 3 / 4;
    let [red, green, blue, _] = image.get_pixel(image.width() / 3, place).0;
    let colour = u32::from_be_bytes([0, red, green, blue]);
    assert_eq!(colour, COLOURS[2]);
    drop((writer, reader));
    _ = fs::remove_dir_all(&shared);
}

#[test]
fn pictures_of_all_pages() {
    let Some(folder) = env::var_os("VBLUB_PICTURES") else {
        return;
    };
    let _turn = turn_to_draw();
    for width in [1280.0, 760.0] {
        for (page, model) in pages() {
            // The end of a long page matters there.
            let is_long = [
                "discarding",
                "real-disks",
                "new-",
                "settings-home",
                "closed-port-edited",
                "shared-folder",
                "share-writing",
                "network",
                "viewers",
                "shortcuts",
                "keyboard-",
                "assistants",
                "usb-",
            ]
            .iter()
            .any(|start| page.starts_with(start));
            let height = match is_long {
                true if page.starts_with("assistants") => 2500.0,
                true if page.starts_with("usb-") => 1100.0,
                true if page.starts_with("keyboard-") => 2000.0,
                true => 1500.0,
                false => 860.0,
            };
            let builder = Harness::builder().with_size([width, height]).wgpu();
            let builder = builder
                .with_pixels_per_point(2.0)
                .with_context_setup(apply_style);
            let mut harness =
                builder.build_ui_state(|ui, model: &mut Model| _ = views::show(ui, model), model);
            harness.run_steps(4);
            let picture = harness.render().unwrap();
            let name = format!("{page}-{width}.png");
            picture.save(Path::new(&folder).join(name)).unwrap();
        }
    }
}

/// The button for the disc on each page that has it, and its menu
#[test]
fn pictures_of_the_disc_button() {
    let Some(folder) = env::var_os("VBLUB_PICTURES") else {
        return;
    };
    let _turn = turn_to_draw();
    for width in [1280.0, 760.0] {
        let mut pages = pages_with_disc_button();
        let mut screen = example();
        screen.open(open("leopard"));
        pages.push(("in-use", told_to_eject(screen, "Leopard")));
        pages.push(("in-use-full", told_to_eject(busy_bar(), "Video work")));
        for (page, model) in pages {
            let builder = Harness::builder().with_size([width, 860.0]).wgpu();
            let builder = builder
                .with_pixels_per_point(2.0)
                .with_context_setup(apply_style);
            let mut harness =
                builder.build_ui_state(|ui, model: &mut Model| _ = views::show(ui, model), model);
            harness.run_steps(4);
            let save = |harness: &mut Harness<'static, Model>, name: String| {
                let picture = harness.render().unwrap();
                picture.save(Path::new(&folder).join(name)).unwrap();
            };
            save(&mut harness, format!("disc-{page}-{width}.png"));
            let Some(button) = harness.query_by_role_and_label(Role::Button, DISC_BUTTON) else {
                continue;
            };
            button.scroll_to_me();
            harness.run_steps(8);
            harness
                .get_by_role_and_label(Role::Button, DISC_BUTTON)
                .click();
            harness.run_steps(4);
            save(&mut harness, format!("disc-{page}-menu-{width}.png"));
        }
    }
}

fn pages_with_disc_button() -> Vec<(&'static str, Model)> {
    let page = |page| {
        let mut model = example();
        model.open(page);
        model
    };
    let mut settings = page(open("leopard"));
    settings.tab = Tab::Settings;
    vec![
        ("screen", page(open("leopard"))),
        ("settings", settings),
        ("side", side_by_side()),
    ]
}

/// What somebody reads if the guest still uses its disc
fn told_to_eject(mut model: Model, name: &str) -> Model {
    let text = "the disc is in use. Eject it inside the machine first. An installer lets it go \
                by itself when it wants the next one";
    model.complain(format!("{name}: {text}"));
    model.check_full_screen();
    model
}
