//! Tests the manager with this program in the place of `vblub`. What the
//! stand-in does wrong is the content of its "firmware".

mod assistants;
#[cfg(unix)]
mod real_disks;
mod strangers;
mod viewers;

use std::{
    cell::Cell,
    env, fs,
    io::{self, BufReader, Read, Seek, Write},
    mem, panic,
    path::{Path, PathBuf},
    process::{self, Command, ExitCode, Output, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};
use vblub_control::{
    Answer, ErrorKind, Event, Line, MAX_LINE, MachineMessage, MachineState, PROTOCOL, Request,
    Sandbox, ShareNotice, Usage,
    advice::may_be_sandbox,
    files, graphics, local, parse_request,
    picture::{PictureWriter, SharedPicture},
    read_line, to_line,
};
use vblub_disk::{Access, Base, Qcow2, Raw};
use vblub_manager::{
    Allowed, AssistantSettings, Automatic, CloneKind, Command as WorkerCommand, Condition,
    Controller, Disk, Entry, Group, Host, HostNews, Input, Layout, Library, MacAddress, Network,
    Often, Openness, OwnAddresses, PreferencesFile, Priority, Processor, Quality, Reach, Report,
    Running, Settings, SharedNetwork, Sound, StartFrom, System, Times, WentBack, Worker,
    api::{self, HostMessage},
};

/// The file that a machine that "saves when told" waits for, beside its state
const SAVE_NOW: &str = "save-now";
const PATIENCE: Duration = Duration::from_secs(60);

fn main() -> ExitCode {
    let arguments: Vec<_> = env::args().skip(1).collect();
    if arguments.first().is_some_and(|name| name == "--control") {
        return stand_in(&arguments);
    }
    let filter = arguments.iter().find(|name| !name.starts_with('-'));
    let mut failed = 0;
    let mut passed = 0;
    for (name, test) in TESTS {
        if filter.is_some_and(|filter| !name.contains(filter)) {
            continue;
        }
        let result = panic::catch_unwind(test);
        println!(
            "test {name} ... {}",
            if result.is_ok() { "ok" } else { "FAILED" }
        );
        *(if result.is_ok() {
            &mut passed
        } else {
            &mut failed
        }) += 1;
    }
    let result = if failed == 0 { "ok" } else { "FAILED" };
    println!("\ntest result: {result}. {passed} passed; {failed} failed; 0 ignored;");
    if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

const TESTS: &[(&str, fn())] = &[
    (
        "machines_do_not_control_the_terminal",
        machines_do_not_control_the_terminal,
    ),
    #[cfg(unix)]
    (
        "pipes_stop_no_switch",
        assistants::brakes::pipes_stop_no_switch,
    ),
    (
        "leftovers_stop_no_switch",
        assistants::brakes::leftovers_stop_no_switch,
    ),
    (
        "decisions_get_not_old",
        assistants::brakes::decisions_get_not_old,
    ),
    (
        "texts_of_the_window_are_private",
        assistants::brakes::texts_of_the_window_are_private,
    ),
    (
        "bursts_are_taken_back",
        assistants::others::bursts_are_taken_back,
    ),
    (
        "refusals_have_no_paths",
        assistants::others::refusals_have_no_paths,
    ),
    (
        "texts_belong_to_who_types_them",
        assistants::others::texts_belong_to_who_types_them,
    ),
    #[cfg(unix)]
    (
        "real_disks_are_left_to_the_person",
        assistants::others::real_disks_are_left_to_the_person,
    ),
    (
        "machines_have_one_name",
        assistants::others::machines_have_one_name,
    ),
    (
        "silent_ones_keep_nobody_out",
        assistants::others::silent_ones_keep_nobody_out,
    ),
    (
        "snapshots_are_left_for_the_person",
        assistants::others::snapshots_are_left_for_the_person,
    ),
    (
        "starts_push_out_no_snapshots_of_the_person",
        assistants::others::starts_push_out_no_snapshots_of_the_person,
    ),
    #[cfg(unix)]
    (
        "only_the_person_starts_machines_with_real_disks",
        assistants::others::only_the_person_starts_machines_with_real_disks,
    ),
    (
        "discs_come_back_only_with_their_switch",
        assistants::changes::discs_come_back_only_with_their_switch,
    ),
    (
        "refusals_tell_nothing_about_others",
        assistants::refusals_tell_nothing_about_others,
    ),
    (
        "waiting_requests_end_with_their_switch",
        assistants::waiting::waiting_requests_end_with_their_switch,
    ),
    (
        "waiting_requests_are_decided_again",
        assistants::waiting::waiting_requests_are_decided_again,
    ),
    (
        "nothing_is_typed_or_held_without_a_switch",
        assistants::waiting::nothing_is_typed_or_held_without_a_switch,
    ),
    (
        "ends_belong_to_their_requests",
        assistants::waiting::ends_belong_to_their_requests,
    ),
    (
        "assistants_use_tools",
        assistants::tools::assistants_use_tools,
    ),
    (
        "refused_assistants_are_heard",
        assistants::tools::refused_assistants_are_heard,
    ),
    (
        "tools_end_when_somebody_stops_them",
        assistants::tools::tools_end_when_somebody_stops_them,
    ),
    (
        "assistants_go_back_and_keep_everything",
        assistants::changes::assistants_go_back_and_keep_everything,
    ),
    (
        "assistants_change_only_some_settings",
        assistants::changes::assistants_change_only_some_settings,
    ),
    (
        "assistants_insert_only_discs_of_the_folder",
        assistants::changes::assistants_insert_only_discs_of_the_folder,
    ),
    (
        "descriptions_leave_out_what_is_off",
        assistants::changes::descriptions_leave_out_what_is_off,
    ),
    (
        "assistants_make_machines_within_limits",
        assistants::machines::assistants_make_machines_within_limits,
    ),
    (
        "copies_show_no_more_than_the_original",
        assistants::machines::copies_show_no_more_than_the_original,
    ),
    (
        "assistants_empty_the_trash_only_if_they_know_it",
        assistants::machines::assistants_empty_the_trash_only_if_they_know_it,
    ),
    (
        "assistants_need_their_switches",
        assistants::assistants_need_their_switches,
    ),
    (
        "assistants_lose_what_is_switched_off",
        assistants::assistants_lose_what_is_switched_off,
    ),
    (
        "assistants_learn_only_what_they_may",
        assistants::assistants_learn_only_what_they_may,
    ),
    (
        "deeds_of_assistants_are_listed",
        assistants::deeds_of_assistants_are_listed,
    ),
    (
        "assistants_leave_room_for_the_person",
        assistants::assistants_leave_room_for_the_person,
    ),
    (
        "switches_are_off_at_first",
        assistants::switches_are_off_at_first,
    ),
    ("floods_have_to_wait", floods_have_to_wait),
    ("every_process_can_be_ended", every_process_can_be_ended),
    (
        "switches_belong_to_one_machine",
        assistants::switches_belong_to_one_machine,
    ),
    (
        "switches_warn_of_side_doors",
        assistants::switches_warn_of_side_doors,
    ),
    (
        "commands_switch_assistants",
        assistants::commands_switch_assistants,
    ),
    ("folders_are_chosen_carefully", folders_are_chosen_carefully),
    (
        "mac_os_9_begins_with_the_older_processor",
        mac_os_9_begins_with_the_older_processor,
    ),
    ("included_firmware_is_kept", included_firmware_is_kept),
    ("priorities_reach_the_machine", priorities_reach_the_machine),
    ("processors_reach_the_machine", processors_reach_the_machine),
    ("folders_are_shared_carefully", folders_are_shared_carefully),
    #[cfg(unix)]
    (
        "writing_ends_before_an_assistant_acts",
        assistants::writing_ends_before_an_assistant_acts,
    ),
    #[cfg(unix)]
    (
        "only_a_yes_lets_a_machine_write",
        only_a_yes_lets_a_machine_write,
    ),
    ("clients_use_machines", clients_use_machines),
    (
        "clients_leave_nothing_pressed",
        clients_leave_nothing_pressed,
    ),
    #[cfg(windows)]
    (
        "machines_inherit_no_connections",
        machines_inherit_no_connections,
    ),
    ("bad_clients_are_refused", bad_clients_are_refused),
    ("who_has_to_go_hears_why", who_has_to_go_hears_why),
    (
        "clients_that_never_read_stop_nobody",
        clients_that_never_read_stop_nobody,
    ),
    ("clients_hear_of_the_end", clients_hear_of_the_end),
    (
        "commands_reach_other_programs",
        commands_reach_other_programs,
    ),
    ("commands_use_the_window", commands_use_the_window),
    (
        "commands_close_other_machines",
        commands_close_other_machines,
    ),
    (
        "ends_of_other_programs_are_told",
        ends_of_other_programs_are_told,
    ),
    (
        "crashed_programs_are_no_obstacle",
        crashed_programs_are_no_obstacle,
    ),
    ("second_disk_comes_and_goes", second_disk_comes_and_goes),
    ("clones_go_their_own_way", clones_go_their_own_way),
    ("changed_layers_are_noticed", changed_layers_are_noticed),
    ("commands_clone_machines", commands_clone_machines),
    (
        "machines_do_not_end_with_the_last_version",
        machines_do_not_end_with_the_last_version,
    ),
    (
        "many_last_versions_are_asked_about",
        many_last_versions_are_asked_about,
    ),
    (
        "the_last_version_is_asked_about",
        the_last_version_is_asked_about,
    ),
    (
        "hanging_machines_with_a_version_end",
        hanging_machines_with_a_version_end,
    ),
    (
        "outside_deleting_asks_about_what_waits",
        outside_deleting_asks_about_what_waits,
    ),
    (
        "outside_a_silent_process_ends_soon",
        outside_a_silent_process_ends_soon,
    ),
    (
        "outside_a_large_version_has_its_time",
        outside_a_large_version_has_its_time,
    ),
    (
        "machines_off_at_the_last_moment_need_no_save",
        machines_off_at_the_last_moment_need_no_save,
    ),
    ("an_answer_counts_only_once", an_answer_counts_only_once),
    (
        "commands_lose_versions_only_on_purpose",
        commands_lose_versions_only_on_purpose,
    ),
    (
        "assistants_never_lose_the_last_version",
        assistants::assistants_never_lose_the_last_version,
    ),
    (
        "machines_get_numbers_in_their_networks",
        machines_get_numbers_in_their_networks,
    ),
    ("commands_use_snapshots", commands_use_snapshots),
    ("snapshots_have_memory", snapshots_have_memory),
    ("muted_machines_stay_so", muted_machines_stay_so),
    #[cfg(unix)]
    (
        "guests_never_ask_for_the_password",
        real_disks::guests_never_ask_for_the_password,
    ),
    #[cfg(unix)]
    (
        "nobody_has_to_wait_for_a_password",
        real_disks::nobody_has_to_wait_for_a_password,
    ),
    #[cfg(unix)]
    ("real_disks_come_and_go", real_disks::real_disks_come_and_go),
    #[cfg(unix)]
    (
        "real_disks_that_are_mounted_first",
        real_disks::real_disks_that_are_mounted_first,
    ),
    #[cfg(unix)]
    (
        "real_disks_that_are_unmounted_meanwhile",
        real_disks::real_disks_that_are_unmounted_meanwhile,
    ),
    #[cfg(unix)]
    (
        "real_disks_that_do_not_come_back",
        real_disks::real_disks_that_do_not_come_back,
    ),
    #[cfg(unix)]
    (
        "machines_from_elsewhere_get_no_real_disk",
        real_disks::machines_from_elsewhere_get_no_real_disk,
    ),
    ("snapshots_come_by_themselves", snapshots_come_by_themselves),
    (
        "machines_go_on_after_snapshots",
        machines_go_on_after_snapshots,
    ),
    ("links_lead_nowhere", links_lead_nowhere),
    ("templates_only_make_clones", templates_only_make_clones),
    ("disks_become_larger", disks_become_larger),
    ("changes_are_discarded", changes_are_discarded),
    (
        "trash_is_emptied_only_on_request",
        trash_is_emptied_only_on_request,
    ),
    ("groups_start_in_order", groups_start_in_order),
    ("open_files_delay_a_move", open_files_delay_a_move),
    ("disks_give_space_back", disks_give_space_back),
    (
        "machines_are_created_and_found",
        machines_are_created_and_found,
    ),
    #[cfg(unix)]
    (
        "folders_of_machines_are_closed",
        folders_of_machines_are_closed,
    ),
    (
        "damaged_machines_do_not_hide_others",
        damaged_machines_do_not_hide_others,
    ),
    (
        "machines_of_newer_versions_stay_as_they_are",
        machines_of_newer_versions_stay_as_they_are,
    ),
    (
        "killed_managers_leave_no_half_machine",
        killed_managers_leave_no_half_machine,
    ),
    (
        "settings_change_only_when_they_can",
        settings_change_only_when_they_can,
    ),
    ("nothing_is_deleted_for_good", nothing_is_deleted_for_good),
    ("machines_run_and_continue", machines_run_and_continue),
    ("machines_run_only_once", machines_run_only_once),
    ("machines_save_themselves", machines_save_themselves),
    ("workers_run_machines", workers_run_machines),
    ("workers_report_ends", workers_report_ends),
    ("hosts_hold_machines", hosts_hold_machines),
    #[cfg(unix)]
    (
        "busy_command_line_closes_machines",
        busy_command_line_closes_machines,
    ),
    ("failures_are_reported", failures_are_reported),
    ("commands_control_machines", commands_control_machines),
    (
        "commands_say_how_to_try_without_the_sandbox",
        commands_say_how_to_try_without_the_sandbox,
    ),
    (
        "machines_open_only_if_allowed",
        machines_open_only_if_allowed,
    ),
    ("machines_get_their_network", machines_get_their_network),
    ("open_machines_are_closed", open_machines_are_closed),
    (
        "machines_that_cannot_close_are_named",
        machines_that_cannot_close_are_named,
    ),
    (
        "commands_allow_the_home_network",
        commands_allow_the_home_network,
    ),
    (
        "killed_command_line_saves_machines",
        killed_command_line_saves_machines,
    ),
    (
        "viewers_see_and_use_machines",
        viewers::viewers_see_and_use_machines,
    ),
    (
        "viewers_leave_nothing_pressed",
        viewers::viewers_leave_nothing_pressed,
    ),
    (
        "viewers_belong_to_one_machine",
        viewers::viewers_belong_to_one_machine,
    ),
    (
        "viewers_with_a_foreign_password_stay_out",
        viewers::viewers_with_a_foreign_password_stay_out,
    ),
    (
        "viewers_wait_for_their_port",
        viewers::viewers_wait_for_their_port,
    ),
    (
        "commands_let_viewers_come",
        viewers::commands_let_viewers_come,
    ),
    (
        "machines_from_elsewhere_start_without",
        strangers::machines_from_elsewhere_start_without,
    ),
    (
        "firmware_from_elsewhere_is_not_read",
        strangers::firmware_from_elsewhere_is_not_read,
    ),
    (
        "suspended_machines_from_elsewhere_wait_for_an_answer",
        strangers::suspended_machines_from_elsewhere_wait_for_an_answer,
    ),
    (
        "going_back_gives_nothing_to_machines_from_elsewhere",
        strangers::going_back_gives_nothing_to_machines_from_elsewhere,
    ),
    (
        "own_discs_stay_in_machines_from_elsewhere",
        strangers::own_discs_stay_in_machines_from_elsewhere,
    ),
    (
        "viewers_wait_for_an_answer",
        strangers::viewers_wait_for_an_answer,
    ),
    (
        "assistants_do_not_see_machines_from_elsewhere",
        assistants::assistants_do_not_see_machines_from_elsewhere,
    ),
];

// The stand-in

fn send(message: &MachineMessage) {
    let mut output = io::stdout().lock();
    // Fails once the manager is gone, like in the real program.
    _ = output.write_all(&to_line(message).unwrap());
    _ = output.flush();
}

/// Beside the state of the stand-in: now it can write back what it has
const ROOM: &str = "room";

/// Keeps the promises of `vblub --control` that the manager relies on.
/// What a guest that took over the process of its machine could say: a title for the
/// window, clearing the screen in two ways, a line that hides another one, one that
/// looks like it is from somebody else, and one that is written backwards
const TERMINAL: &str = "\x1b]0;title\x07\x1b[2J\u{9b}2Jbad\rgood\nother: \u{202e}fine";

fn stand_in(arguments: &[String]) -> ExitCode {
    let value = |name: &str| {
        let place = arguments.iter().position(|argument| argument == name)?;
        Some(arguments[place + 1].clone())
    };
    let event = |event| send(&MachineMessage::Event(event));
    let faults = fs::read_to_string(value("--firmware").unwrap()).unwrap();
    let has = |fault: &str| faults.contains(fault);
    let state_path = value("--save-to").unwrap();
    let fail = |message: String| {
        event(Event::Failed { message });
        ExitCode::FAILURE
    };
    let nvram = value("--nvram").unwrap();
    let _locks = match [&nvram, &state_path].map(|path| files::reserve(path)) {
        [Ok(one), Ok(other)] => [one, other],
        [Err(message), _] | [_, Err(message)] => return fail(message),
    };
    if has("cannot start") {
        return fail("the stand-in cannot start".into());
    }
    eprintln!("arguments: {arguments:?}");
    if has("forbids it late") {
        // As if somebody did it after the manager has looked
        let folder = Path::new(&state_path).ancestors().nth(5).unwrap();
        forbid(&PreferencesFile::in_folder(&folder.join("own")));
    }
    #[cfg(unix)]
    if has("tells its niceness") {
        eprintln!("niceness: {}", niceness());
    }
    // All that this machine has: how often it was started or continued
    let mut count = 0;
    let mut state = MachineState::Running;
    if let Some(path) = value("--restore") {
        count = fs::read_to_string(path).unwrap().parse().unwrap();
        state = MachineState::Paused;
    }
    event(Event::Ready {
        protocol: if has("other protocol") { 99 } else { PROTOCOL },
        program: "stand-in".into(),
        state,
        sandbox: Sandbox::default(),
    });
    if value("--share-writable").is_some() {
        let problem = has("cannot write").then(|| "the disk is too old".to_string());
        event(Event::ShareWriting { problem });
        let notice = |file: &str| {
            let file = file.into();
            event(Event::ShareNotice(ShareNotice::OnlyKept { file }));
        };
        // The second one comes too soon to be written alone.
        notice("Letter");
        notice("Another\nletter");
        if has("runs out of room") {
            let problem = Some("the disk was full".into());
            event(Event::ShareWriting { problem });
        }
    }
    if has("controls the terminal") {
        let message = TERMINAL.to_string();
        event(Event::Error { message });
        event(Event::Serial {
            port: 0,
            text: TERMINAL.into(),
        });
    }
    if has("finds no card") {
        let message = graphics::SLOW.into();
        event(Event::Error { message });
    }
    if has("is not heard") {
        let message = may_be_sandbox("the guest is not heard: no reason");
        event(Event::Error { message });
    }
    if has("talks without end") {
        let folder = Path::new(&state_path).ancestors().nth(2).unwrap();
        let sent = folder.join("sent");
        thread::spawn(move || {
            let text = "x".repeat(MAX_LINE - 100);
            let mut count = 0_u64;
            loop {
                count += 1;
                let text = text.clone();
                send(&MachineMessage::Event(Event::Serial { port: 0, text }));
                fs::write(&sent, count.to_string()).unwrap();
                // So that answers find their way in between
                thread::sleep(Duration::from_micros(200));
            }
        });
        thread::spawn(|| {
            loop {
                eprintln!("{}", "y".repeat(1000));
            }
        });
    }
    if has("never reads") {
        // Longer than any test
        thread::sleep(2 * PATIENCE);
        return ExitCode::FAILURE;
    }
    if has("refuses everything") {
        let mut input = BufReader::new(io::stdin());
        while let Ok(Line::Complete(line)) = read_line(&mut input) {
            let id = Some(parse_request(&line).unwrap().id);
            let answer = Answer::error(ErrorKind::NotNow, "never");
            send(&MachineMessage::Answer { id, answer });
        }
        // Not even now
        thread::sleep(2 * PATIENCE);
        return ExitCode::FAILURE;
    }
    if has("powers off") {
        event(Event::PoweredOff);
        state = MachineState::Off;
    }
    let save = |path: &str, count: u32| {
        if has("controls the terminal") {
            return Err(TERMINAL.into());
        }
        if has("cannot save") {
            return Err("the stand-in cannot save".into());
        }
        files::replace(path, |file| write!(file, "{}", count + 1))
    };
    if has("shows its size") {
        let (width, height) = (2, 2);
        event(Event::PictureSize { width, height });
    }
    // The person's version of a file, until somebody makes room or gives it up
    let mut gives_up = false;
    let has_version = |gives_up: bool| {
        let room = Path::new(&state_path).with_file_name(ROOM);
        has("keeps a version") && !gives_up && !room.exists()
    };
    if has_version(false) {
        let file = "Letter\u{1b}[2J".into();
        let is_full = true;
        event(Event::ShareNotice(ShareNotice::Homeless { file, is_full }));
    }
    if has("brings a version back") {
        let file = "Letter".to_string();
        let homeless = ShareNotice::Homeless {
            file: file.clone(),
            is_full: true,
        };
        event(Event::ShareNotice(homeless));
        event(Event::ShareNotice(ShareNotice::CameBack { file }));
    }
    // One text at a time, and one event for the end of each
    let mut types = false;
    let stop_typing = |types: &mut bool| {
        if std::mem::take(types) {
            event(Event::Typed { left: 2 });
        }
    };
    let homeless = |file: &str| {
        let (file, is_full) = (file.into(), true);
        event(Event::ShareNotice(ShareNotice::Homeless { file, is_full }));
    };
    if has("says it has a version") {
        homeless("Letter");
    }
    let mut picture = None;
    let mut input = BufReader::new(io::stdin());
    while let Ok(Line::Complete(line)) = read_line(&mut input) {
        let message = parse_request(&line).unwrap();
        let not_now = Answer::error(ErrorKind::NotNow, "not now");
        let mut quits = false;
        let ends = matches!(message.request, Request::PowerOff | Request::Quit { .. });
        let hangs = match message.request {
            Request::Quit { .. } => has("hangs at its end") || has("hangs at the last request"),
            _ => ends && has("hangs at its end"),
        };
        if hangs {
            thread::sleep(2 * PATIENCE);
            return ExitCode::FAILURE;
        }
        let answer = match message.request {
            Request::Pause if has("cannot pause") => not_now,
            Request::Pause if has("goes off at the pause") => {
                event(Event::PoweredOff);
                state = MachineState::Off;
                not_now
            }
            Request::Pause if state == MachineState::Running => {
                state = MachineState::Paused;
                stop_typing(&mut types);
                Answer::Done
            }
            Request::Resume if state == MachineState::Paused => {
                eprintln!("goes on");
                state = MachineState::Running;
                Answer::Done
            }
            Request::Reset => {
                count = 0;
                state = MachineState::Running;
                stop_typing(&mut types);
                event(Event::Usage(Usage {
                    processor: 35,
                    disks: 1_200_000,
                    network: 10,
                    speed: Some(80),
                    ..Usage::default()
                }));
                Answer::Done
            }
            Request::Key { usage: 0xff, .. } => process::exit(3),
            Request::Key { usage: 0xfd, .. } => {
                state = MachineState::Paused;
                event(Event::RealDiskGone);
                Answer::Done
            }
            Request::Key { usage: 0xfc, .. } => {
                state = MachineState::Paused;
                let message = "the volume is full".into();
                event(Event::NoRoom { message });
                Answer::Done
            }
            Request::Key { usage: 0xfe, .. } => {
                state = MachineState::Off;
                event(Event::PoweredOff);
                Answer::Done
            }
            Request::Key {
                usage: 0x66,
                pressed,
            } => {
                let text = format!("power button {pressed}\n");
                event(Event::Serial { port: 0, text });
                Answer::Done
            }
            Request::Key { .. }
            | Request::ReleaseKeys
            | Request::MovePointer { .. }
            | Request::PointerButton { .. }
            | Request::Scroll { .. } => {
                let text = format!("{:?}", message.request);
                let is_press = matches!(message.request, Request::Key { pressed: true, .. });
                if is_press && mem::take(&mut types) {
                    event(Event::Typed { left: 1 });
                }
                // Nobody hears of the last ones.
                eprintln!("input: {text}");
                event(Event::Serial { port: 1, text });
                Answer::Done
            }
            Request::Type { .. } if types => not_now,
            Request::Type { strokes } => {
                let text = format!("{strokes:?}\n");
                event(Event::Serial { port: 0, text });
                types = has("types slowly");
                if !types {
                    event(Event::Typed { left: 0 });
                }
                Answer::Done
            }
            Request::StopTyping => {
                // Even without a text, for tests that have none.
                types = true;
                stop_typing(&mut types);
                Answer::Done
            }
            Request::Serial { mut text } => {
                text.push('\n');
                event(Event::Serial { port: 0, text });
                Answer::Done
            }
            Request::SharePicture { .. } if has("no screen") => not_now,
            Request::SharePicture { folder } => {
                let writer = PictureWriter::new(Path::new(&folder)).unwrap();
                let path = writer.path().to_str().unwrap().into();
                picture.insert(writer).show(2, &[1, 2, 3, 4]);
                Answer::PictureShared { path }
            }
            Request::TakePicture { path } => {
                let side = if has("large picture") { 1500 } else { 2 };
                let mut data = format!("P6\n{side} {side}\n255\n").into_bytes();
                data.extend((0..side * side * 3).map(|n| n as u8));
                fs::write(path, data).unwrap();
                Answer::PictureTaken {
                    width: 2,
                    height: 2,
                }
            }
            Request::HandOver { .. } => {
                // Somebody can write that there meanwhile.
                let now = fs::read_to_string(value("--firmware").unwrap()).unwrap();
                if now.contains("wrong disk") {
                    Answer::error(ErrorKind::Invalid, "other contents")
                } else {
                    Answer::Done
                }
            }
            Request::GoOnWithoutRealDisk => {
                eprintln!("goes on without the disk");
                Answer::Done
            }
            Request::Mute { .. } if has("no speakers") => not_now,
            Request::Mute { muted } => {
                eprintln!("muted {muted}");
                Answer::Done
            }
            Request::ChangeDisc { .. } if has("changes discs") => Answer::Done,
            Request::CloseToHome if has("is older") => {
                Answer::error(ErrorKind::UnknownRequest, "unknown request")
            }
            Request::CloseToHome => {
                eprintln!("closed to home");
                Answer::Done
            }
            Request::EndShareWriting if has("is older") => {
                Answer::error(ErrorKind::UnknownRequest, "unknown request")
            }
            Request::EndShareWriting => {
                eprintln!("only reads now");
                Answer::Done
            }
            Request::PowerOff | Request::GiveUpVersions if has("answers nothing at its end") => {
                // Longer than anybody waits
                thread::sleep(Duration::from_secs(2000));
                return ExitCode::FAILURE;
            }
            Request::PowerOff if has("writes a large version") => {
                // Writing it back failed just now, and the copy for the spare folder takes
                // this long, which the request waits for.
                homeless("Film");
                thread::sleep(Duration::from_secs(8));
                let spare = Path::new(&state_path).with_file_name("spare");
                fs::create_dir_all(&spare).unwrap();
                fs::write(spare.join("1 Film"), "the only version").unwrap();
                state = MachineState::Off;
                Answer::Done
            }
            Request::GiveUpVersions => {
                gives_up = true;
                Answer::Done
            }
            // As from a full disk: more names than one line may have
            Request::PowerOff if has("keeps many versions") => {
                let name = |number| format!("A picture of the holidays {number:04}.jpg");
                let names: Vec<_> = (0..2000).map(name).collect();
                Answer::error(ErrorKind::OnlyHere, names.join("\n"))
            }
            Request::Save { .. } | Request::PowerOff | Request::Quit { .. }
                if has_version(gives_up) =>
            {
                Answer::error(ErrorKind::OnlyHere, "Letter\u{1b}[2J\nOther")
            }
            Request::Save { .. } if has("dies while saving") => process::exit(3),
            Request::Save { path } if state == MachineState::Paused => match save(&path, count) {
                Ok(()) => {
                    state = MachineState::Off;
                    Answer::Done
                }
                Err(message) => Answer::error(ErrorKind::Failed, message),
            },
            Request::PowerOff => {
                state = MachineState::Off;
                Answer::Done
            }
            Request::Quit { discard } if discard || state == MachineState::Off => {
                quits = true;
                Answer::Done
            }
            _ => not_now,
        };
        let id = Some(message.id);
        // An event between a request and its answer
        event(Event::Serial {
            port: 0,
            text: "hello".into(),
        });
        send(&MachineMessage::Answer { id, answer });
        if quits {
            return ExitCode::SUCCESS;
        }
    }
    if state != MachineState::Off {
        if has("saves slowly") {
            thread::sleep(Duration::from_millis(500));
        }
        if has("saves when told") {
            let start = Instant::now();
            let told = Path::new(&state_path).with_file_name(SAVE_NOW);
            while !told.exists() && start.elapsed() < PATIENCE {
                thread::sleep(Duration::from_millis(5));
            }
        }
        save(&state_path, count).unwrap();
    }
    ExitCode::SUCCESS
}

// Tests

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let name = format!("manager-{name}-{}", process::id());
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        // Of an older process with the same number, whose last thread wrote too late
        _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).unwrap();
        // The folder for builds can be a link, and programs that run in here see
        // where it leads. On Windows, this would add a prefix that they do not see.
        #[cfg(unix)]
        let path = path.canonicalize().unwrap();
        Self(path)
    }

    /// For programs that find each other: the path of a socket must be short.
    fn short(name: &str) -> Self {
        let place = if cfg!(unix) {
            "/tmp".into()
        } else {
            env::temp_dir()
        };
        let path = place.join(format!("vb-{name}-{}", process::id()));
        fs::create_dir(&path).unwrap();
        #[cfg(unix)]
        let path = path.canonicalize().unwrap();
        Self(path)
    }

    /// The settings of vBlub that the command line finds here
    fn preferences(&self) -> PreferencesFile {
        let home = self.0.join("home");
        PreferencesFile::in_folder(&if cfg!(windows) {
            home.join("vBlub")
        } else if cfg!(target_os = "macos") {
            home.join("Library/Application Support/vBlub")
        } else {
            home.join("vblub")
        })
    }

    /// The usual library of whoever has these settings of vBlub. So the machines that are
    /// in it at the first look are theirs.
    fn library(&self) -> Library {
        let path = self.0.join("library");
        let library = Library::open(&path).unwrap();
        for file in [
            self.preferences(),
            PreferencesFile::in_folder(&self.0.join("own")),
        ] {
            if file.read().is_ok_and(|all| all.machines.is_none()) {
                let path = path.to_str().unwrap();
                file.change(|all| all.machines = Some(path.into())).unwrap();
            }
        }
        library.knowing(None)
    }

    /// The firmware tells the stand-in what to do wrong.
    fn settings(&self, name: &str, faults: &str) -> Settings {
        let firmware = self.0.join(format!("firmware {faults}"));
        fs::write(&firmware, faults).unwrap();
        Settings {
            name: name.into(),
            system: System::Other,
            locked: false,
            template: false,
            discards_changes: false,
            firmware: firmware.to_str().unwrap().into(),
            memory: 64,
            disk: Disk::None,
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
            mac_address: MacAddress::random(),
            sound: Sound::None,
            controller: Controller::None,
            usb_ports: false,
            processor: Processor::default(),
            priority: Priority::Normal,
            dvd: None,
            boot_arguments: None,
            gpu_rom: None,
            group: None,
        }
    }

    fn machine(&self, faults: &str) -> Entry {
        let settings = self.settings("Test", faults);
        self.library().create(&settings, 0).unwrap()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        // A thread that has not ended yet can write its last file meanwhile.
        for _ in 0..40 {
            match fs::remove_dir_all(&self.0) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    thread::sleep(Duration::from_millis(50));
                }
                _ => return,
            }
        }
    }
}

/// Of this process
#[cfg(unix)]
fn niceness() -> i32 {
    let id = process::id().to_string();
    let output = process::Command::new("ps")
        .args(["-o", "nice=", "-p", &id])
        .output()
        .unwrap();
    String::from_utf8(output.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

fn included_firmware_is_kept() {
    let folder = Folder::new("included");
    let package = folder.0.join("package");
    let included = package.join("openbios-ppc");
    let create = |name: &str| {
        let program = package.join("vblub");
        let program = program.to_str().unwrap();
        let arguments = ["--program", program, "create", name, "--no-disk"];
        execute(&folder, &arguments, "")
    };
    fs::create_dir(&package).unwrap();
    let (success, text) = create("None");
    assert!(!success && text.contains("--firmware is missing"), "{text}");
    for (name, contents) in [("A", "old"), ("B", "old"), ("C", "new"), ("D", "old")] {
        fs::write(&included, contents).unwrap();
        let (success, text) = create(name);
        assert!(success, "{text}");
    }
    // Machines do not need the package any more, and keep their version.
    fs::remove_dir_all(&package).unwrap();
    let library = Library::open(&folder.0.join("library")).unwrap();
    let firmware = |name: &str| library.find(name).unwrap().settings.unwrap().firmware;
    assert_eq!(fs::read(firmware("a")).unwrap(), b"old");
    assert_eq!(fs::read(firmware("c")).unwrap(), b"new");
    assert_ne!(firmware("a"), firmware("c"));
    assert_eq!(
        [firmware("b"), firmware("d")],
        [firmware("a"), firmware("a")]
    );
}

fn processors_reach_the_machine() {
    let folder = Folder::new("processors");
    let library = Library::open(&folder.0.join("library")).unwrap();
    let mut settings = folder.settings("a", "");
    settings.processor = Processor::Ppc7400;
    let entry = library.create(&settings, 0).unwrap();
    let mut running = start(&library, &entry).unwrap();
    let log = log_of(&entry);
    assert!(log.contains(r#""--processor", "7400""#), "{log}");
    running.save().unwrap();
    drop(running);
    // A saved machine keeps it.
    settings.processor = Processor::Ppc7455;
    let error = library.change(&entry, &settings).unwrap_err();
    assert!(error.contains("only continue"), "{error}");
}

fn mac_os_9_begins_with_the_older_processor() {
    let folder = Folder::new("older-processor");
    fs::write(folder.0.join("rom"), "").unwrap();
    let run = |arguments: &[&str]| {
        let (success, text) = execute(&folder, arguments, "");
        assert!(success, "{arguments:?}: {text}");
        text
    };
    let has = |name: &str, processor: &str| {
        let shown = run(&["show", name]);
        let line = format!("processor:  {processor}\n");
        assert!(shown.contains(&line), "{name}: {shown}");
    };
    for (name, options, processor) in [
        ("a", &["--system", "mac-os-9"][..], "7400"),
        (
            "b",
            &["--processor", "7455", "--system", "mac-os-9"],
            "7455",
        ),
        ("c", &["--system", "mac-os-x"], "7455"),
        ("d", &[], "7455"),
    ] {
        let start = ["create", name, "--firmware", "rom", "--no-disk"];
        run(&[&start, options].concat());
        has(name, processor);
    }
    // Two words of earlier versions mean the same, and nobody has to know them.
    for (name, system) in [("e", "leopard"), ("f", "tiger")] {
        run(&[
            "create",
            name,
            "--firmware",
            "rom",
            "--no-disk",
            "--system",
            system,
        ]);
        let shown = run(&["show", name]);
        assert!(shown.contains("system:     Mac OS X\n"), "{shown}");
        assert!(!run(&["help"]).to_lowercase().contains(system));
    }
    let start = ["create", "g", "--firmware", "rom", "--no-disk", "--system"];
    let (success, text) = execute(&folder, &[&start[..], &["panther"]].concat(), "");
    assert!(
        !success && text.contains("mac-os-x, mac-os-9 or other"),
        "{text}"
    );
    // Machines that are there keep theirs.
    run(&["change", "d", "--system", "mac-os-9"]);
    has("d", "7455");
}

fn priorities_reach_the_machine() {
    let folder = Folder::new("priorities");
    let library = Library::open(&folder.0.join("library")).unwrap();
    for (name, priority, steps) in [
        ("a", Priority::Normal, 0),
        ("b", Priority::Low, 10),
        ("c", Priority::Lowest, 19),
    ] {
        let mut settings = folder.settings(name, "tells its niceness");
        settings.priority = priority;
        let entry = library.create(&settings, 0).unwrap();
        // It also starts with the flags for this on Windows.
        let running = start(&library, &entry).unwrap();
        #[cfg(unix)]
        {
            wait_until(|| log_of(&entry).contains("niceness: "));
            let log = log_of(&entry);
            let most = if cfg!(target_os = "macos") { 20 } else { 19 };
            let expected = (niceness() + steps).min(most);
            let line = format!("niceness: {expected}\n");
            assert!(log.contains(&line), "{log}");
        }
        #[cfg(windows)]
        let _ = steps;
        drop(running);
    }
}

/// A place for folders to share. A copy of this repository can be in a hidden folder,
/// and Windows has its temporary files among those of programs: neither can be shared.
fn place_to_share() -> PathBuf {
    if cfg!(windows) {
        env!("CARGO_TARGET_TMPDIR").into()
    } else {
        env::temp_dir()
    }
}

fn folders_are_shared_carefully() {
    let folder = Folder::new("shared");
    let place = Folder(place_to_share().join(format!("vblub-manager-shares-{}", process::id())));
    fs::create_dir(&place.0).unwrap();
    let library = folder.library();
    let shared = place.0.join("for the machine");
    fs::create_dir(&shared).unwrap();
    let mut settings = folder.settings("a", "");
    let share = |settings: &mut Settings, folder: &Path| {
        settings.shared_folder = Some(folder.to_str().unwrap().into());
    };
    // Neither a new machine nor an old one gets a folder of vBlub.
    let refused = "more than a guest should see";
    let too_much = [folder.0.clone(), folder.0.join("library")];
    share(&mut settings, &too_much[0]);
    assert_refused(library.create(&settings, 0), refused);
    settings.shared_folder = None;
    let entry = library.create(&settings, 0).unwrap();
    for other in too_much.iter().chain([&entry.folder]) {
        share(&mut settings, other);
        assert_refused(library.change(&entry, &settings), refused);
    }
    share(&mut settings, &folder.0.join("missing"));
    assert_refused(library.change(&entry, &settings), "cannot be shared");
    share(&mut settings, &shared);
    library.change(&entry, &settings).unwrap();

    let log = || log_of(&entry);
    let mut running = start(&library, &entry).unwrap();
    let option = format!("\"--share\", {:?}", shared.canonicalize().unwrap());
    assert!(log().contains(&option), "{}", log());
    running.power_off().unwrap();
    drop(running);
    let clone = library.clone_machine(&entry, "b", CloneKind::Linked, false);
    assert_eq!(clone.unwrap().settings.unwrap().shared_folder, None);

    // Its disk may not be connected now: the machine works without it, says so, and
    // its other settings can change.
    let has_problem = |running: &mut Running| {
        let events = running.events().unwrap();
        let is_it = |event: &Event| matches!(event, Event::Error { message } if message.contains("cannot be shared"));
        events.iter().any(is_it)
    };
    fs::remove_dir(&shared).unwrap();
    let entry = library.find("a").unwrap();
    settings.memory = 128;
    library.change(&entry, &settings).unwrap();
    let mut running = start(&library, &entry).unwrap();
    assert!(has_problem(&mut running));
    let last = |log: String| {
        log.lines()
            .rfind(|line| line.contains("arguments"))
            .map(String::from)
    };
    let arguments = last(log()).unwrap();
    assert!(!arguments.contains("--share"), "{arguments}");
    running.power_off().unwrap();
    drop(running);

    // A link that came afterwards leads to nothing of vBlub.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(folder.0.join("library"), &shared).unwrap();
        let mut running = start(&library, &entry).unwrap();
        assert!(has_problem(&mut running));
        assert!(!last(log()).unwrap().contains("--share"));
        running.power_off().unwrap();
    }
}

/// The yes is asked for at each start, and while the machine runs.
#[cfg(unix)]
fn only_a_yes_lets_a_machine_write() {
    use vblub_manager::{Ability, AssistantChoice, AssistantsFile, KnownMachines, ShareState};
    let folder = Folder::new("writes");
    let place = Folder(place_to_share().join(format!("vblub-manager-writes-{}", process::id())));
    fs::create_dir(&place.0).unwrap();
    let file = PreferencesFile::in_folder(&folder.0.join("own"));
    let library = folder.library();
    let library = library.knowing(Some(KnownMachines::beside(&file)));
    let create = |name: &str, does: &str| {
        let mut settings = folder.settings(name, does);
        settings.shared_folder = Some(place.0.to_str().unwrap().into());
        library.create(&settings, 0).unwrap()
    };
    let start = |entry: &Entry| {
        let claim = library.claim(entry).unwrap();
        let program = env::current_exe().unwrap();
        let mut running = Running::start(claim, &program, Some(file.clone())).unwrap();
        // What it says at its start has come before the answer.
        running.pause().unwrap();
        running
    };
    let end = |mut running: Running| running.power_off().unwrap();
    let refused = |running: &Running, part: &str| {
        let state = running.share_state();
        let is_it = matches!(state, ShareState::Refused(why) if why.contains(part));
        assert!(is_it, "{state:?}");
    };
    let entry = create("a", "");
    let running = start(&entry);
    assert_eq!(running.share_state(), &ShareState::ReadOnly);
    assert_eq!(running.next_look(), None);
    end(running);
    assert!(!log_of(&entry).contains("--share-writable"));

    file.allow_share_writing(&entry.folder, &place.0, false)
        .unwrap();
    let mut running = start(&entry);
    assert_eq!(running.share_state(), &ShareState::Writes);
    assert!(log_of(&entry).contains("\"--share-writable\", \"a\""));
    assert!(!running.look_at_preferences());
    // The person lets an assistant use it, and has not said yes to both together.
    let all = |all: &mut AssistantSettings| {
        all.is_on = true;
        all.abilities = Ability::ALL.into();
    };
    AssistantsFile::beside(&file).change(all).unwrap();
    let choice = AssistantChoice {
        is_on: true,
        abilities: [Ability::Use].into(),
    };
    library.set_assistants(&entry, &choice).unwrap();
    assert!(running.look_at_preferences());
    refused(&running, "an assistant");
    // What the process says gets to the log by another way than its answer.
    wait_until(|| log_of(&entry).contains("only reads now"));
    // A yes counts from the next start on.
    file.allow_share_writing(&entry.folder, &place.0, true)
        .unwrap();
    assert!(!running.look_at_preferences());
    refused(&running, "an assistant");
    end(running);
    let mut running = start(&entry);
    assert_eq!(running.share_state(), &ShareState::Writes);
    // Nobody removes the old versions while the guest could write.
    let kept = place.0.join(".vblub-kept");
    fs::create_dir(&kept).unwrap();
    fs::write(kept.join("old"), "old").unwrap();
    let private = std::os::unix::fs::PermissionsExt::from_mode(0o700);
    fs::set_permissions(&kept, private).unwrap();
    assert_refused(library.empty_kept_files(&entry), "a is on");
    assert_eq!(vblub_manager::kept_files(&place.0).unwrap().files, 1);
    // Without anybody who asks for a look
    file.forbid_share_writing(&entry.folder).unwrap();
    wait_until(|| running.follow_preferences());
    assert_eq!(running.share_state(), &ShareState::ReadOnly);
    end(running);
    library.empty_kept_files(&entry).unwrap();
    assert!(!kept.exists());
    let texts = |entry: &Entry| {
        let all = entry.share_notices().into_iter();
        all.map(|notice| notice.text).collect::<Vec<_>>()
    };
    // Of two starts
    let all = texts(&entry);
    assert_eq!(all.len(), 4, "{all:?}");
    assert!(all[0].starts_with("“Letter” was changed here"), "{all:?}");
    assert!(all[1].starts_with("“Another\u{fffd}letter”"), "{all:?}");

    // The guest switches itself off, and its process does not answer then. Only for one that
    // could write is that a question.
    for writes in [true, false] {
        let entry = create(if writes { "silent" } else { "reads" }, "hangs at its end");
        if writes {
            file.allow_share_writing(&entry.folder, &place.0, true)
                .unwrap();
        }
        let mut running = start(&entry);
        running.resume().unwrap();
        let (usage, pressed) = (0xfe, true);
        running.send_input(Input::Key { usage, pressed }).unwrap();
        wait_until(|| {
            running.events().unwrap();
            running.state() == MachineState::Off
        });
        running.limit_patience(Duration::from_millis(200));
        let result = running.power_off();
        assert_eq!(running.only_here().is_unknown, writes, "{result:?}");
        if writes {
            let refused = result.unwrap_err();
            assert!(refused.contains("could have the only copy"), "{refused}");
            running.give_up_versions();
            running.power_off().unwrap();
        } else {
            result.unwrap();
        }
        assert!(running.only_here().is_nothing());
    }

    // It answers that it is off, and then nothing more.
    let entry = create("last", "hangs at the last request");
    file.allow_share_writing(&entry.folder, &place.0, true)
        .unwrap();
    let mut running = start(&entry);
    // Enough for the first answer, also on a busy computer
    running.limit_patience(Duration::from_secs(5));
    running.power_off().unwrap_err();
    assert!(running.only_here().is_unknown);
    assert_eq!(running.state(), MachineState::Off);
    running.give_up_versions();
    running.power_off().unwrap();
    drop(running);
    // What it was doing is saved with it.
    let mut running = start(&entry);
    // This is for writing it to the disk, too.
    running.limit_patience(Duration::from_secs(20));
    running.save().unwrap();
    assert!(running.only_here().is_nothing());
    drop(running);

    // Another folder in the same place
    file.allow_share_writing(&entry.folder, &place.0, true)
        .unwrap();
    let before = place.0.with_extension("before");
    fs::rename(&place.0, &before).unwrap();
    fs::create_dir(&place.0).unwrap();
    let running = start(&entry);
    refused(&running, "another folder");
    end(running);
    fs::remove_dir(&place.0).unwrap();
    fs::rename(&before, &place.0).unwrap();

    // The yes does not come along with a copy.
    let clone = library.clone_machine(&entry, "b", CloneKind::Linked, false);
    let clone = clone.unwrap();
    assert_eq!(texts(&clone), Vec::<String>::new());
    let mut settings = clone.settings.clone().unwrap();
    settings.shared_folder = Some(place.0.to_str().unwrap().into());
    library.change(&clone, &settings).unwrap();
    let running = start(&library.find("b").unwrap());
    assert_eq!(running.share_state(), &ShareState::ReadOnly);
    end(running);

    let entry = create("c", "cannot write");
    file.allow_share_writing(&entry.folder, &place.0, false)
        .unwrap();
    let running = start(&entry);
    refused(&running, "too old");
    end(running);
    // It wrote at first, and ended that by itself.
    let entry = create("full", "runs out of room");
    file.allow_share_writing(&entry.folder, &place.0, false)
        .unwrap();
    let mut running = start(&entry);
    refused(&running, "was full");
    assert!(!running.look_at_preferences());
    refused(&running, "was full");
    end(running);
    let entry = create("d", "is older");
    file.allow_share_writing(&entry.folder, &place.0, false)
        .unwrap();
    let mut running = start(&entry);
    file.forbid_share_writing(&entry.folder).unwrap();
    assert!(running.look_at_preferences());
    let state = running.share_state().clone();
    assert!(matches!(state, ShareState::StillWrites(_)), "{state:?}");
    end(running);
}

fn machines_do_not_end_with_the_last_version() {
    let folder = Folder::new("last-version");
    let library = folder.library();
    let entry = folder.machine("keeps a version");
    let lose = |mut running: Running| {
        running.give_up_versions();
        running.power_off().unwrap();
    };
    let mut running = start(&library, &entry).unwrap();
    for _ in 0..2 {
        assert_refused(running.power_off(), "“Letter\u{fffd}[2J” and “Other”");
        assert_eq!(running.only_here().files.len(), 2);
        assert_refused(running.save(), "Make room on the disk");
        // It goes on as before.
        assert_eq!(running.state(), MachineState::Running);
        running.pause().unwrap();
        running.resume().unwrap();
    }
    assert!(!entry.folder.join("run/state").exists());
    // Nobody has to say anything if it finds a place.
    fs::write(entry.folder.join("run").join(ROOM), "").unwrap();
    running.save().unwrap();
    assert!(running.only_here().files.is_empty());
    drop(running);
    assert_eq!(library.condition(&entry), Ok(Condition::Saved));
    fs::remove_file(entry.folder.join("run").join(ROOM)).unwrap();

    let mut running = start(&library, &entry).unwrap();
    assert_refused(running.power_off(), "Letter");
    lose(running);
    drop(library.claim(&entry).unwrap());
    // What the process could still write goes out of its reach, and is said once.
    let running = start(&library, &entry).unwrap();
    let spare = entry.folder.join("run/spare");
    fs::create_dir(&spare).unwrap();
    fs::write(spare.join("1 Letter"), "mine").unwrap();
    lose(running);
    let (place, names) = entry.rescued().unwrap();
    assert_eq!(names, ["1 Letter"]);
    assert_eq!(fs::read_to_string(place.join("1 Letter")).unwrap(), "mine");
    let notices = entry.share_notices();
    assert!(notices.last().unwrap().text.contains("“1 Letter” in "));
    // As after the end of the computer: the next start finds it.
    fs::create_dir(&spare).unwrap();
    fs::write(spare.join("1 Letter"), "mine, too").unwrap();
    let running = start(&library, &entry).unwrap();
    assert_eq!(entry.rescued().unwrap().1.len(), 2);
    let told = |entry: &Entry| {
        let notices = entry.share_notices().into_iter();
        notices
            .filter(|one| one.text.contains("“1 Letter-2” in "))
            .count()
    };
    assert_eq!(told(&entry), 1);
    lose(running);

    assert_refused(library.delete(&entry), "“1 Letter-2”");
    library.delete_with_rescued(&entry).unwrap();
}

fn the_last_version_is_asked_about() {
    let folder = Folder::new("asked-version");
    let library = folder.library();
    let entry = folder.machine("keeps a version");
    library.add_disk(&entry, Disk::Growing, 1 << 20).unwrap();
    let entry = library.with_id(&entry.id).unwrap();
    let files = |reports: &Receiver<Report>| {
        let files = wait_for(reports, |report| match report {
            Report::OnlyHere(only_here) => Some(only_here.files),
            Report::Problem(problem) => panic!("{problem}"),
            _ => None,
        });
        assert_eq!(files.len(), 2);
    };
    let (worker, reports) = work(&library, &entry);
    wait_for_state(&reports, MachineState::Running);
    for command in [WorkerCommand::Save, WorkerCommand::PowerOff] {
        worker.send(command);
        files(&reports);
    }
    // Nobody can answer a question there, but it says why.
    worker.send(WorkerCommand::Snapshot("a".into()));
    let problem = wait_for(&reports, |report| match report {
        Report::Problem(problem) => Some(problem),
        _ => None,
    });
    assert!(
        problem.contains("only the running machine has your versions of"),
        "{problem}"
    );
    // The guest shuts itself down. The process stays until there is room.
    worker.send(WorkerCommand::Input(Input::Key {
        usage: 0xfe,
        pressed: true,
    }));
    wait_for_state(&reports, MachineState::Off);
    files(&reports);
    worker.send(WorkerCommand::Save);
    files(&reports);
    assert_eq!(library.condition(&entry), Ok(Condition::InUse));
    // Somebody starts it again instead, and later it is off once more.
    worker.send(WorkerCommand::Reset);
    wait_for_state(&reports, MachineState::Running);
    worker.send(WorkerCommand::Input(Input::Key {
        usage: 0xfe,
        pressed: true,
    }));
    wait_for_state(&reports, MachineState::Off);
    files(&reports);
    let room = entry.folder.join("run").join(ROOM);
    fs::write(&room, "").unwrap();
    assert_eq!(wait_for_end(&reports), None);

    // Or until the person does not want it any more.
    fs::remove_file(&room).unwrap();
    let (worker, reports) = work(&library, &entry);
    wait_for_state(&reports, MachineState::Running);
    worker.send(WorkerCommand::GiveUpVersions);
    worker.send(WorkerCommand::Save);
    assert_eq!(wait_for_end(&reports), None);
    assert_eq!(library.condition(&entry), Ok(Condition::Saved));
}

/// The refusal names so many files that it is longer than a line may be.
fn many_last_versions_are_asked_about() {
    let folder = Folder::new("many-versions");
    let library = folder.library();
    let settings = folder.settings("Many", "says it has a version, keeps many versions");
    let entry = library.create(&settings, 0).unwrap();
    let mut running = start(&library, &entry).unwrap();
    let result = running.power_off();
    let is_asked = !running.only_here().is_nothing();
    assert!(is_asked, "all versions are lost: {result:?}");
    // The connection is still there.
    running.pause().unwrap();
    running.limit_patience(Duration::from_millis(200));
    running.give_up_versions();
    running.power_off().unwrap();
}

/// A process that hangs, or that somebody took over, does not keep the person waiting.
fn hanging_machines_with_a_version_end() {
    let folder = Folder::new("hangs");
    let library = folder.library();
    let entry = folder.machine("keeps a version, hangs at its end");
    let (worker, reports) = work(&library, &entry);
    wait_for_state(&reports, MachineState::Running);
    let begin = Instant::now();
    worker.send(WorkerCommand::PowerOff);
    let files = wait_for(&reports, |report| match report {
        Report::OnlyHere(only_here) => Some(only_here.files),
        _ => None,
    });
    assert_eq!(files, ["Letter\u{fffd}[2J"]);
    let waited = begin.elapsed();
    assert!(waited < Duration::from_secs(40), "{waited:?}");
    // It is not ended by itself.
    assert_eq!(library.condition(&entry), Ok(Condition::InUse));
    let begin = Instant::now();
    worker.send(WorkerCommand::GiveUpVersions);
    worker.send(WorkerCommand::PowerOff);
    let problem = wait_for(&reports, |report| match report {
        Report::Ended(problem) => Some(problem),
        Report::Problem(problem) => panic!("{problem}"),
        _ => None,
    });
    assert_eq!(problem, None);
    let waited = begin.elapsed();
    assert!(waited < Duration::from_secs(20), "{waited:?}");

    // What is back is no reason to ask.
    let settings = folder.settings("Back", "brings a version back, hangs at its end");
    let entry = library.create(&settings, 0).unwrap();
    let mut running = start(&library, &entry).unwrap();
    running.pause().unwrap();
    running.limit_patience(Duration::from_secs(1));
    running.power_off().unwrap();
    assert!(running.only_here().files.is_empty());
}

/// The manager was killed or the computer went off, so nobody has moved the copy out of
/// `run/spare` yet, where the process has said that it is safe.
fn outside_deleting_asks_about_what_waits() {
    let folder = Folder::new("outside-delete");
    let library = folder.library();
    let entry = folder.machine("");
    let spare = entry.folder.join("run/spare");
    fs::create_dir_all(&spare).unwrap();
    fs::write(spare.join("1 Letter"), "the only version").unwrap();
    println!("shown to the person: {:?}", entry.rescued());
    assert_refused(library.delete(&entry), "Letter");
}

/// A guest that has taken over its process says that it has a version, and then nothing.
fn outside_a_silent_process_ends_soon() {
    let folder = Folder::new("outside-silent");
    let library = folder.library();
    let entry = folder.machine("says it has a version, answers nothing at its end");
    let mut running = start(&library, &entry).unwrap();
    thread::sleep(Duration::from_millis(500));
    running.events().unwrap();
    let begin = Instant::now();
    println!("power off: {:?}", running.power_off());
    let first = begin.elapsed();
    println!(
        "after {first:?}, a question about {:?}",
        running.only_here().files
    );
    let begin = Instant::now();
    running.give_up_versions();
    println!(
        "power off: {:?}, {:?}",
        running.power_off(),
        begin.elapsed()
    );
    assert_eq!(running.state(), MachineState::Off);
    assert!(
        first < Duration::from_secs(90),
        "nobody could do anything for {first:?}"
    );
}

/// The request to switch off comes while the process still writes the version back, so it
/// has not said yet that it has one.
fn outside_a_large_version_has_its_time() {
    let folder = Folder::new("outside-large");
    let library = folder.library();
    let entry = folder.machine("writes a large version");
    let mut running = start(&library, &entry).unwrap();
    running.limit_patience(Duration::from_secs(4));
    let begin = Instant::now();
    let result = running.power_off();
    println!("power off: {result:?} after {:?}", begin.elapsed());
    let asks = !running.only_here().files.is_empty();
    drop(running);
    assert!(
        asks || entry.rescued().is_some(),
        "killed with the only version"
    );
}

/// The guest switches the machine off after the last look and before the order to save.
fn machines_off_at_the_last_moment_need_no_save() {
    let folder = Folder::new("last-moment");
    let library = folder.library();
    let entry = folder.machine("goes off at the pause");
    let mut running = start(&library, &entry).unwrap();
    assert_eq!(running.state(), MachineState::Running);
    running.save().unwrap();
    assert_eq!(running.state(), MachineState::Off);
    drop(running);
    assert_eq!(library.condition(&entry), Ok(Condition::Off));

    // What it holds is still asked about.
    let folder = Folder::new("last-moment-version");
    let library = folder.library();
    let entry = folder.machine("keeps a version, goes off at the pause");
    let mut running = start(&library, &entry).unwrap();
    assert_refused(running.save(), "“Letter");
    assert!(!running.only_here().files.is_empty());
    running.give_up_versions();
    running.power_off().unwrap();
}

/// The answer was for this save, which the machine refused before it heard of the answer.
fn an_answer_counts_only_once() {
    let folder = Folder::new("once");
    let library = folder.library();
    let entry = folder.machine("keeps a version, cannot pause");
    let mut running = start(&library, &entry).unwrap();
    running.give_up_versions();
    assert_refused(running.save(), "not now");
    assert_refused(running.power_off(), "“Letter");
    assert!(!running.only_here().files.is_empty());
    running.give_up_versions();
    running.power_off().unwrap();
}

fn commands_lose_versions_only_on_purpose() {
    let folder = Folder::new("lose");
    let entry = folder.machine("keeps a version");
    let name = entry.settings.as_ref().unwrap().name.clone();
    let input =
        format!("power-off \"{name}\"\nsave \"{name}\" --lose\nsave \"{name}\" --lose-versions\n");
    let (_, text) = execute(&folder, &["start", &name], &input);
    assert!(text.contains("“Letter\u{fffd}[2J” and “Other”"), "{text}");
    assert!(text.contains("--lose-versions"), "{text}");
    assert!(text.contains("\"--lose\""), "{text}");
    assert_eq!(folder.library().condition(&entry), Ok(Condition::Saved));

    let rescued = entry.folder.join("rescued");
    fs::create_dir(&rescued).unwrap();
    fs::write(rescued.join("1 Letter"), "mine").unwrap();
    let (is_good, text) = execute(&folder, &["delete", &name], "");
    assert!(!is_good && text.contains("“1 Letter”"), "{text}");
    let (is_good, text) = execute(&folder, &["delete", &name, "--lose-versions"], "");
    assert!(is_good, "{text}");
}

fn start(library: &Library, entry: &Entry) -> Result<Running, String> {
    Running::start(library.claim(entry)?, &env::current_exe().unwrap(), None)
}

#[track_caller]
fn assert_refused<T>(result: Result<T, String>, part: &str) {
    match result {
        Ok(_) => panic!("it worked"),
        Err(message) => assert!(message.contains(part), "{message}"),
    }
}

/// Waits for something that another process does.
#[track_caller]
fn allow(file: &PreferencesFile) {
    file.change(|all| all.allowed.home_network = true).unwrap();
}

fn forbid(file: &PreferencesFile) {
    file.change(|all| all.allowed.home_network = false).unwrap();
}

/// A machine that asks to be open, and settings of vBlub that nobody has changed
fn open_machine(folder: &Folder, faults: &str) -> (Library, Entry, PreferencesFile) {
    let settings = Settings {
        network: Network::Nat,
        forwards: vec!["50080:80".parse().unwrap()],
        // Nothing opens a port here: the stand-in has no network.
        open_to: Some("10.1.2.0/24".parse().unwrap()),
        ..folder.settings("Test", faults)
    };
    let library = folder.library();
    let entry = library.create(&settings, 0).unwrap();
    let file = PreferencesFile::in_folder(&folder.0.join("own"));
    (library, entry, file)
}

/// What a machine has said, which comes a moment later than its messages
fn log_of(entry: &Entry) -> String {
    let start = Instant::now();
    loop {
        let log = fs::read_to_string(entry.folder.join("log.txt")).unwrap();
        if log.contains("arguments: ") && log.ends_with('\n') {
            return log;
        }
        assert!(start.elapsed() < PATIENCE, "{log}");
        thread::sleep(Duration::from_millis(5));
    }
}

fn machines_get_their_network() {
    let folder = Folder::new("network");
    let library = folder.library();
    let settings = Settings {
        network: Network::Host,
        quality: Quality::Dsl,
        addresses: Some(OwnAddresses {
            machine: [192, 168, 50, 20].into(),
            router: Some([192, 168, 50, 254].into()),
            name_servers: vec![[192, 168, 50, 7].into(), [192, 168, 50, 8].into()],
        }),
        reach: vec!["8000".parse().unwrap(), "8080:80".parse().unwrap()],
        ..folder.settings("Test", "")
    };
    let entry = library.create(&settings, 0).unwrap();
    let start = |entry: &Entry| {
        let claim = library.claim(entry).unwrap();
        let program = env::current_exe().unwrap();
        let mut running = Running::start(claim, &program, None).unwrap();
        running.power_off().unwrap();
        log_of(entry)
    };
    let log = start(&entry);
    for part in [
        r#""--network", "host", "--quality", "dsl", "--address", "192.168.50.20""#,
        r#""--router", "192.168.50.254", "--name-server", "192.168.50.7""#,
        r#""--name-server", "192.168.50.8", "--reach", "8000", "--reach", "8080:80""#,
    ] {
        assert!(log.contains(part), "{log}");
    }
    // A copy reaches nothing of this computer.
    let clone = library.clone_machine(&entry, "Clone", CloneKind::Full, false);
    let clone = clone.unwrap();
    let copied = clone.settings.as_ref().unwrap();
    assert!(copied.reach.is_empty() && copied.addresses == settings.addresses);
    assert!(!start(&clone).contains("--reach"));
}

fn machines_open_only_if_allowed() {
    let folder = Folder::new("allowed");
    let (library, entry, file) = open_machine(&folder, "");
    let check = |file: Option<&PreferencesFile>, expected: Openness| {
        let claim = library.claim(&entry).unwrap();
        let program = env::current_exe().unwrap();
        let mut running = Running::start(claim, &program, file.cloned()).unwrap();
        assert_eq!(*running.openness(), expected);
        let log = log_of(&entry);
        let is_open = expected == Openness::Open;
        assert_eq!(log.contains(r#""--open-to", "10.1.2.0/24""#), is_open);
        // This computer reaches the port anyway.
        assert!(log.contains(r#""--forward", "50080:80""#), "{log}");
        running.power_off().unwrap();
    };
    check(None, Openness::Closed);
    check(Some(&file), Openness::Closed);
    allow(&file);
    check(Some(&file), Openness::Open);
    forbid(&file);
    check(Some(&file), Openness::Closed);
    let path = folder.0.join("own/vblub.json");
    for unusable in [
        r#"{"version": 99, "allowed": {"home-network": true}}"#,
        r#"{"version": 1, "allowed": {"home-network": tru"#,
        "",
    ] {
        fs::write(&path, unusable).unwrap();
        check(Some(&file), Openness::Closed);
        assert_eq!(fs::read_to_string(&path).unwrap(), unusable);
    }
    // The machine keeps its own switch, for the time when it is allowed.
    let settings = library.find("Test").unwrap().settings.unwrap();
    assert!(settings.open_to.is_some());
}

fn wait_for_openness(reports: &Receiver<Report>, wanted: impl Fn(&Openness) -> bool) {
    wait_for(reports, |report| {
        matches!(report, Report::Openness(openness) if wanted(&openness)).then_some(())
    });
}

fn open_machines_are_closed() {
    let folder = Folder::new("closed");
    let (library, entry, file) = open_machine(&folder, "");
    allow(&file);
    let (worker, reports) = work_with(&library, &entry, Some(file.clone()));
    wait_for_openness(&reports, |openness| *openness == Openness::Open);
    // Also while it is paused and says nothing by itself
    worker.send(WorkerCommand::Pause);
    wait_for_state(&reports, MachineState::Paused);
    assert!(!log_of(&entry).contains("closed to home"));
    forbid(&file);
    wait_for_openness(&reports, |openness| *openness == Openness::Closed);
    wait_until(|| log_of(&entry).contains("closed to home"));
    // Allowing it again opens nothing before the next start.
    allow(&file);
    thread::sleep(Duration::from_secs(3));
    let is_openness = |report| matches!(report, Report::Openness(_));
    assert!(!reports.try_iter().any(is_openness));
    worker.send(WorkerCommand::PowerOff);
    assert_eq!(wait_for_end(&reports), None);

    // Forbidden after the look before the start
    let folder = Folder::new("closed-late");
    let (library, entry, file) = open_machine(&folder, "forbids it late");
    allow(&file);
    let program = env::current_exe().unwrap();
    let claim = library.claim(&entry).unwrap();
    let mut running = Running::start(claim, &program, Some(file.clone())).unwrap();
    assert_eq!(file.allowed(), Allowed::default());
    wait_until(|| log_of(&entry).contains("closed to home"));
    assert!(log_of(&entry).contains("--open-to"));
    assert_eq!(*running.openness(), Openness::Closed);
    running.power_off().unwrap();
}

/// Its commands can take long, for example copies of disks.
#[cfg(unix)]
fn busy_command_line_closes_machines() {
    let folder = Folder::new("busy");
    let (_, entry, _) = open_machine(&folder, "");
    let own = match cfg!(target_os = "macos") {
        true => "home/Library/Application Support/vBlub",
        false => "home/vblub",
    };
    let file = PreferencesFile::in_folder(&folder.0.join(own));
    allow(&file);
    // Reading it waits until somebody writes.
    let text = folder.0.join("text");
    let made = process::Command::new("mkfifo").arg(&text).status();
    assert!(made.unwrap().success());
    let mut manager = command(&folder, &["start", "test"]).spawn().unwrap();
    let mut input = manager.stdin.take().unwrap();
    input
        .write_all(b"list\ntype test --file text\nlist\n")
        .unwrap();
    let mut output = BufReader::new(manager.stdout.take().unwrap());
    let mut next = || match read_line(&mut output).unwrap() {
        Line::Complete(line) => String::from_utf8(line).unwrap(),
        other => panic!("{other:?}"),
    };
    assert!(next().starts_with("Test: running"));
    assert_eq!(next(), "ok");
    forbid(&file);
    wait_until(|| log_of(&entry).contains("closed to home"));
    // It is still busy, and says it afterwards.
    fs::write(&text, "a").unwrap();
    assert_eq!(next(), "Test: closed to your home network");
    drop(input);
    manager.wait().unwrap();
}

fn machines_that_cannot_close_are_named() {
    let folder = Folder::new("still-open");
    let (library, entry, file) = open_machine(&folder, "is older");
    allow(&file);
    let (worker, reports) = work_with(&library, &entry, Some(file.clone()));
    wait_for_openness(&reports, |openness| *openness == Openness::Open);
    forbid(&file);
    let is_still_open = |openness: &Openness| matches!(openness, Openness::StillOpen(problem) if problem == "unknown request");
    wait_for_openness(&reports, is_still_open);
    // It goes on, and can be suspended, which closes everything.
    worker.send(WorkerCommand::Save);
    assert_eq!(wait_for_end(&reports), None);
    let (_worker, reports) = work_with(&library, &entry, Some(file));
    wait_for_openness(&reports, |openness| *openness == Openness::Closed);
}

fn commands_allow_the_home_network() {
    let folder = Folder::new("home-network");
    fs::write(folder.0.join("rom"), "").unwrap();
    fs::write(folder.0.join("old"), "is older").unwrap();
    let run = |arguments: &[&str], input: &str| {
        let (success, text) = execute(&folder, arguments, input);
        assert!(success, "{arguments:?}: {text}");
        text
    };
    let has = |text: &str, part: &str| assert!(text.contains(part), "{part:?}: {text}");
    // Where the window looks, too
    let home = folder.0.join("home");
    let own = if cfg!(windows) {
        home.join("vBlub")
    } else if cfg!(target_os = "macos") {
        home.join("Library/Application Support/vBlub")
    } else {
        home.join("vblub")
    };
    let file = PreferencesFile::in_folder(&own);
    let nat = ["--network", "nat", "--forward", "50080:80"];
    let common = ["--no-disk", "--open-to", "10.1.2.0/24"];
    for (name, firmware) in [("a", "rom"), ("b", "old")] {
        let create = ["create", name, "--firmware", firmware];
        let text = run(&[&create[..], &nat, &common].concat(), "");
        has(&text, "stay closed to 10.1.2.0/24");
        assert!(!text.contains("warning"), "{text}");
    }
    has(&run(&["show", "a"], ""), "10.1.2.0/24, but closed: vBlub");
    has(&run(&["start", "a"], ""), "a: closed to your home network");
    assert!(!own.join("vblub.json").exists());

    has(
        &run(&["home-network", "on"], ""),
        "warning:    Every device",
    );
    assert!(file.allowed().home_network);
    has(&run(&["show", "a"], ""), "open to:    10.1.2.0/24\n");
    let text = run(&["start", "a"], "show a\nhome-network off\nshow a\n");
    has(&text, "open to:    10.1.2.0/24\n");
    has(&text, "a: closed to your home network");
    has(&text, "10.1.2.0/24, but closed: vBlub");
    assert!(!file.allowed().home_network);

    run(&["home-network", "on"], "");
    let text = run(&["start", "b"], "home-network off\nshow b\n");
    has(&text, "b: STILL OPEN to your home network");
    has(&text, "10.1.2.0/24, STILL OPEN");
    assert!(!text.contains("but closed"), "{text}");

    let (success, text) = execute(&folder, &["home-network", "perhaps"], "");
    assert!(!success && text.contains("on or off"), "{text}");
    fs::write(own.join("vblub.json"), "teapot").unwrap();
    let (success, text) = execute(&folder, &["home-network", "on"], "");
    assert!(!success && text.contains("is damaged"), "{text}");
}

fn wait_until(mut is_done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !is_done() {
        assert!(start.elapsed() < PATIENCE, "it did not happen");
        thread::sleep(Duration::from_millis(10));
    }
}

/// Other users of this computer cannot read the disks.
#[cfg(unix)]
fn folders_of_machines_are_closed() {
    use std::os::unix::fs::PermissionsExt;
    let folder = Folder::new("closed");
    let above = folder.0.join("library");
    let rights = |path: &Path| path.metadata().unwrap().permissions().mode() & 0o777;
    let set = |path: &Path, mode| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    let library = folder.library();
    assert!(library.free_space().unwrap() > 0);
    let closed = ["machines", "trash"].map(|name| above.join(name));
    assert_eq!(closed.each_ref().map(|path| rights(path)), [0o700; 2]);
    // As any new folder, because other things can be there, too
    let usual = folder.0.join("usual");
    fs::create_dir(&usual).unwrap();
    assert_eq!(rights(&above), rights(&usual));

    // Somebody opened it for others.
    set(&closed[0], 0o755);
    let settings = folder.settings("Test", "");
    folder.library().create(&settings, 0).unwrap();
    assert_eq!(rights(&closed[0]), 0o755);
    assert_eq!(folder.library().list().unwrap().len(), 1);

    fs::remove_dir(&closed[1]).unwrap();
    fs::write(&closed[1], "").unwrap();
    assert_refused(Library::open(&above), "cannot create");
}

fn machines_are_created_and_found() {
    let folder = Folder::new("create");
    let library = folder.library();
    let mut settings = folder.settings("Mac OS 9 / Büro", "");
    settings.disk = Disk::Growing;
    let entry = library.create(&settings, 20 << 30).unwrap();
    assert_eq!(entry.id, "mac-os-9-b-ro");
    assert_eq!(entry.settings, Ok(settings.clone()));
    let disk = fs::File::open(entry.folder.join("disk.qcow2")).unwrap();
    assert!(disk.metadata().unwrap().len() < 1 << 20);
    let disk = vblub_disk::Qcow2::open(disk, vblub_disk::Access::Read).unwrap();
    assert_eq!(disk.without_base().unwrap().size(), 20 << 30);

    settings.disk = Disk::Fixed;
    assert_refused(library.create(&settings, 1 << 20), "already");
    settings.name = "mac os 9 / büro".into();
    assert_refused(library.create(&settings, 1 << 20), "already");
    // The same folder name, and one that Windows does not allow
    for (name, id) in [
        ("Mac OS 9 b.ro", "mac-os-9-b-ro-2"),
        ("NUL", "machine-nul"),
        ("日本", "machine"),
    ] {
        settings.name = name.into();
        let entry = library.create(&settings, 1 << 20).unwrap();
        assert_eq!(entry.id, id);
        assert_eq!(
            entry.folder.join("disk.img").metadata().unwrap().len(),
            1 << 20
        );
        assert_eq!(library.find(id).unwrap().id, id);
    }
    assert_eq!(library.find("MAC OS 9 / BÜRO").unwrap().id, "mac-os-9-b-ro");
    assert_refused(library.find("other"), "no machine");
    settings.name = "Bad".into();
    settings.memory = 0;
    assert_refused(library.create(&settings, 1 << 20), "memory");
    assert_eq!(library.list().unwrap().len(), 4);
}

fn folders_are_chosen_carefully() {
    let folder = Folder::new("folders");
    let own = |name: &str| {
        let own = folder.0.join(name);
        fs::create_dir(&own).unwrap();
        own
    };
    // An empty one is used itself; what systems put there does not count.
    let empty = own("empty");
    fs::write(empty.join(".hidden"), "").unwrap();
    assert_eq!(Library::place_in(&empty), empty);
    // Machines never mix with other things.
    let documents = own("documents");
    fs::write(documents.join("letter.txt"), "").unwrap();
    let inside = documents.join("vBlub");
    assert_eq!(Library::place_in(&documents), inside);
    assert!(!inside.exists());
    // Machines that are there are found, also from one folder further inside.
    Library::open(&empty).unwrap();
    fs::write(empty.join("letter.txt"), "").unwrap();
    assert_eq!(Library::place_in(&empty), empty);
    assert_eq!(Library::place_in(&empty.join("machines")), empty);

    Library::open_existing(&empty).unwrap();
    let missing = folder.0.join("missing");
    assert_refused(Library::open_existing(&missing), "is not there");
    assert!(!missing.exists());
}

fn damaged_machines_do_not_hide_others() {
    let folder = Folder::new("damaged");
    let library = folder.library();
    let bad = library.create(&folder.settings("Bad", ""), 0).unwrap();
    folder.machine("");
    fs::write(bad.folder.join("machine.json"), "{\"version\": 1000}").unwrap();
    fs::write(folder.0.join("library/machines/.DS_Store"), "").unwrap();
    let list = library.list().unwrap();
    let ids: Vec<_> = list.iter().map(|entry| entry.id.as_str()).collect();
    assert_eq!(ids, ["bad", "test"]);
    assert_refused(list[0].settings.clone(), "format 1000");
    assert_refused(library.claim(&list[0]), "format 1000");
    assert!(library.find("Test").is_ok());
    library.delete(&library.find("bad").unwrap()).unwrap();
}

/// With a number and a field that this version does not know
fn make_newer(path: &Path) -> Vec<u8> {
    let json = fs::read_to_string(path).unwrap();
    let start = json.find("\"version\": ").unwrap();
    let end = start + json[start..].find(',').unwrap();
    let new = "\"version\": 1000, \"teapot\": {\"is-full\": true}";
    let json = [&json[..start], new, &json[end..]].concat();
    fs::write(path, &json).unwrap();
    json.into_bytes()
}

fn machines_of_newer_versions_stay_as_they_are() {
    const REASON: &str = "A newer version of vBlub made or changed";
    let folder = Folder::new("newer");
    let library = folder.library();
    let settings = Settings {
        disk: Disk::Growing,
        ..folder.settings("Büro", "")
    };
    let entry = library.create(&settings, 1 << 20).unwrap();
    library.take_snapshot(&entry, "First").unwrap();
    let [own, list, disk] =
        ["machine.json", "snapshots.json", "disk.qcow2"].map(|name| entry.folder.join(name));
    let files = || [&own, &list, &disk].map(|path| fs::read(path).unwrap());
    let changes = |entry: &Entry| {
        let full = CloneKind::Full;
        assert_refused(library.take_snapshot(entry, "Second"), REASON);
        assert_refused(library.go_back(entry, "First", Path::new("vblub")), REASON);
        assert_refused(library.delete_snapshot(entry, "First"), REASON);
        assert_refused(library.clone_machine(entry, "Two", full, false), REASON);
        assert_refused(library.compact(entry), REASON);
        assert_refused(library.enlarge_disk(entry, false, 2 << 20), REASON);
        assert_refused(library.detach(entry), REASON);
    };

    let usual = fs::read(&own).unwrap();
    make_newer(&own);
    let before = files();
    let newer = library.find("büro").unwrap();
    assert_eq!(
        (newer.name(), newer.id.as_str()),
        ("Büro", entry.id.as_str())
    );
    assert_refused(newer.settings.clone(), "this machine (format 1000)");
    assert_refused(library.claim(&newer), REASON);
    assert_refused(library.change(&newer, &settings), REASON);
    assert_refused(library.set_template(&newer, true), REASON);
    changes(&newer);
    assert!(files() == before);

    // Only the snapshots
    fs::write(&own, usual).unwrap();
    make_newer(&list);
    let before = files();
    let entry = library.find("Büro").unwrap();
    assert_eq!((&entry.settings, &entry.newer), (&Ok(settings), &None));
    assert_refused(library.snapshots(&entry), "list of snapshots");
    changes(&entry);
    assert!(files() == before);

    // A name that no machine can have is not shown.
    let json = fs::read_to_string(&own).unwrap();
    fs::write(&own, json.replace("Büro", "a\\nb")).unwrap();
    make_newer(&own);
    assert_eq!(library.with_id(&entry.id).unwrap().name(), entry.id);
}

fn killed_managers_leave_no_half_machine() {
    let folder = Folder::new("half");
    let library = folder.library();
    let machines = folder.0.join("library/machines");
    let [dead, alive] = [".new", ".new-2"].map(|name| machines.join(name));
    for path in [&dead, &alive] {
        fs::create_dir(path).unwrap();
        fs::write(path.join("disk.img"), "half").unwrap();
    }
    // Another manager still works on this one.
    let lock = files::reserve(alive.join("machine.json").to_str().unwrap()).unwrap();
    assert!(library.list().unwrap().is_empty());
    folder.machine("");
    assert!(!dead.exists());
    assert!(alive.join("disk.img").exists());
    drop(lock);
    library.create(&folder.settings("Other", ""), 0).unwrap();
    assert!(!alive.exists());
    assert_eq!(library.list().unwrap().len(), 2);
}

fn disks_give_space_back() {
    let folder = Folder::new("compact");
    let library = folder.library();
    let mut settings = folder.settings("Test", "");
    settings.disk = Disk::Growing;
    let entry = library.create(&settings, 10 << 20).unwrap();
    let path = entry.folder.join("disk.qcow2");
    let open = || {
        let mut options = fs::File::options();
        let file = options.read(true).write(true).open(&path).unwrap();
        let image = vblub_disk::Qcow2::open(file, vblub_disk::Access::Write);
        image.unwrap().without_base().unwrap()
    };
    let mut disk = open();
    disk.write_all(&[7; 5 << 20]).unwrap();
    disk.seek(io::SeekFrom::Start(1 << 20)).unwrap();
    disk.write_all(&[0; 4 << 20]).unwrap();
    drop(disk);
    let half = entry.folder.join("disk.qcow2.new");
    fs::write(&half, "half").unwrap();

    let mut running = start(&library, &entry).unwrap();
    assert!(!half.exists());
    assert_refused(library.compact(&entry), "in use");
    running.save().unwrap();
    drop(running);
    let before = fs::read(&path).unwrap();
    assert_refused(library.compact(&entry), "saved");
    library.discard_state(&entry).unwrap();
    // `vblub` leaves this for the disk of a saved machine.
    let number = entry.folder.join("run/disk.qcow2.saved");
    fs::write(&number, "1").unwrap();
    assert_refused(library.compact(&entry), "saved machine");
    assert!(fs::read(&path).unwrap() == before);
    fs::remove_file(&number).unwrap();

    let (old, new) = library.compact(&entry).unwrap();
    assert_eq!(old, before.len() as u64);
    assert_eq!(new, path.metadata().unwrap().len());
    assert!(old > 5 << 20 && new < 2 << 20, "{old}, {new}");
    let mut contents = vec![];
    open().read_to_end(&mut contents).unwrap();
    assert_eq!(contents.len(), 10 << 20);
    assert!(contents[..1 << 20].iter().all(|byte| *byte == 7));
    assert!(contents[1 << 20..].iter().all(|byte| *byte == 0));
    assert_eq!(library.compact(&entry).unwrap(), (new, new));

    let settings = folder.settings("None", "");
    let entry = library.create(&settings, 0).unwrap();
    assert_refused(library.compact(&entry), "no disk");
}

fn settings_change_only_when_they_can() {
    let folder = Folder::new("change");
    let library = folder.library();
    let entry = folder.machine("");
    let mut settings = library
        .create(&folder.settings("Other", ""), 0)
        .unwrap()
        .settings
        .unwrap();
    assert_refused(library.change(&entry, &settings), "already");
    settings.name = "New name".into();
    settings.memory = 128;
    library.change(&entry, &settings).unwrap();
    // The folder keeps its name.
    assert_eq!(library.find("new NAME").unwrap().id, "test");
    settings.disk = Disk::Growing;
    assert_refused(library.change(&entry, &settings), "disk");
    settings.disk = Disk::None;

    let mut running = start(&library, &entry).unwrap();
    assert_refused(library.change(&entry, &settings), "in use");
    running.save().unwrap();
    drop(running);
    settings.memory = 256;
    assert_refused(library.change(&entry, &settings), "saved");
    settings.memory = 128;
    settings.name = "Newer name".into();
    settings.group = Some(Group::new("Daily"));
    settings.locked = true;
    library.change(&entry, &settings).unwrap();

    assert_eq!(library.change(&entry, &settings), Ok(()), "nothing changes");
    settings.name = "Newest name".into();
    assert_refused(library.change(&entry, &settings), "locked");
    assert_refused(library.delete(&entry), "locked");
    settings.locked = false;
    library.change(&entry, &settings).unwrap();
    library.delete(&entry).unwrap();
}

fn nothing_is_deleted_for_good() {
    let folder = Folder::new("delete");
    let library = folder.library();
    let mut places = vec![];
    for _ in 0..2 {
        let entry = folder.machine("");
        fs::write(entry.folder.join("precious"), "data").unwrap();
        let running = start(&library, &entry).unwrap();
        assert_refused(library.delete(&entry), "in use");
        drop(running);
        wait_until(|| library.condition(&entry) == Ok(Condition::Saved));
        assert!(
            !library
                .discard_state(&entry)
                .unwrap()
                .starts_with(&entry.folder)
        );
        assert_eq!(library.condition(&entry), Ok(Condition::Off));
        assert_refused(library.discard_state(&entry), "not saved");
        places.push(library.delete(&entry).unwrap());
        assert!(library.list().unwrap().is_empty());
        assert_refused(library.claim(&entry), "cannot read");
        assert!(!entry.folder.exists());
    }
    assert_ne!(places[0], places[1]);
    for place in places {
        assert_eq!(fs::read(place.join("precious")).unwrap(), b"data");
    }
    let trash = fs::read_dir(folder.0.join("library/trash")).unwrap();
    assert_eq!(trash.count(), 4);
}

/// Only Windows cares about them.
fn open_files_delay_a_move() {
    let folder = Folder::new("open");
    let library = folder.library();
    let entry = folder.machine("");
    let file = fs::File::open(entry.folder.join("machine.json")).unwrap();
    if cfg!(windows) {
        assert_refused(library.delete(&entry), "cannot move");
        assert_eq!(library.condition(&entry), Ok(Condition::Off));
    }
    let other = thread::spawn(move || {
        thread::sleep(Duration::from_millis(300));
        drop(file);
    });
    library.delete(&entry).unwrap();
    assert!(!entry.folder.exists());
    other.join().unwrap();
}

fn machines_run_and_continue() {
    let folder = Folder::new("run");
    let library = folder.library();
    let mut settings = folder.settings("Test", "");
    settings.disk = Disk::Growing;
    settings.dvd = Some(settings.firmware.clone());
    settings.boot_arguments = Some("-s -v".into());
    let entry = library.create(&settings, 1 << 30).unwrap();
    let state = entry.folder.join("run/state");
    let log = || log_of(&entry);
    for count in 1..=2 {
        let mut running = start(&library, &entry).unwrap();
        assert_eq!(running.state(), MachineState::Running);
        // It belongs to a disk that has changed since then.
        assert!(!state.exists() && !entry.folder.join("state-start").exists());
        assert_eq!(log().contains("--restore"), count > 1);
        let address = settings.mac_address.to_string();
        for part in [
            "\"64\"",
            "disk.qcow2",
            "\"--disk-format\", \"qcow2\"",
            "\"--network\", \"isolated\"",
            "\"--sound\", \"none\"",
            &address,
            "--dvd",
            "\"-s -v\"",
        ] {
            assert!(log().contains(part), "{}", log());
        }
        assert!(!log().contains("--gpu-rom"));
        running.pause().unwrap();
        assert_eq!(running.state(), MachineState::Paused);
        assert_refused(running.pause(), "not now");
        running.resume().unwrap();
        let events = running.events().unwrap();
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Event::Serial { .. }))
        );
        running.save().unwrap();
        drop(running);
        assert_eq!(library.condition(&entry), Ok(Condition::Saved));
        assert_eq!(fs::read_to_string(&state).unwrap(), count.to_string());
    }
    let mut running = start(&library, &entry).unwrap();
    running.power_off().unwrap();
    drop(running);
    assert_eq!(library.condition(&entry), Ok(Condition::Off));
}

fn machines_run_only_once() {
    let folder = Folder::new("once");
    let (library, other) = (folder.library(), folder.library());
    let entry = folder.machine("saves when told");
    let running = start(&library, &entry).unwrap();
    for library in [&library, &other] {
        assert_refused(start(library, &entry), "in use");
        assert_eq!(library.condition(&entry), Ok(Condition::InUse));
    }
    // This manager is gone, but its machine is still there.
    drop(running);
    assert_refused(start(&other, &entry), "in use");
    fs::write(entry.folder.join("run").join(SAVE_NOW), "").unwrap();
    wait_until(|| other.condition(&entry) == Ok(Condition::Saved));
    start(&other, &entry).unwrap();
}

fn machines_save_themselves() {
    let folder = Folder::new("themselves");
    let library = folder.library();
    let entry = folder.machine("");
    drop(start(&library, &entry).unwrap());
    wait_until(|| library.condition(&entry) == Ok(Condition::Saved));
    let mut running = start(&library, &entry).unwrap();
    running.save().unwrap();
    assert_eq!(
        fs::read_to_string(entry.folder.join("run/state")).unwrap(),
        "2"
    );
}

fn work_with(
    library: &Library,
    entry: &Entry,
    preferences: Option<PreferencesFile>,
) -> (Worker, Receiver<Report>) {
    let (sender, reports) = mpsc::channel();
    let claim = library.claim(entry).unwrap();
    let report = move |report| _ = sender.send(report);
    let program = env::current_exe().unwrap();
    let worker = Worker::start(claim, program, preferences, true, report);
    (worker, reports)
}

fn work(library: &Library, entry: &Entry) -> (Worker, Receiver<Report>) {
    work_with(library, entry, None)
}

/// Reads reports until `choose` finds what it wants.
#[track_caller]
fn wait_for<T>(reports: &Receiver<Report>, choose: impl Fn(Report) -> Option<T>) -> T {
    loop {
        let report = reports.recv_timeout(PATIENCE).unwrap();
        if let Report::Ended(problem) = &report {
            let problem = problem.clone();
            return choose(report).unwrap_or_else(|| panic!("it ended: {problem:?}"));
        }
        if let Some(found) = choose(report) {
            return found;
        }
    }
}

#[track_caller]
fn wait_for_state(reports: &Receiver<Report>, wanted: MachineState) {
    wait_for(reports, |report| {
        matches!(report, Report::State(state) if state == wanted).then_some(())
    });
}

/// Why the machine ended
#[track_caller]
fn wait_for_end(reports: &Receiver<Report>) -> Option<String> {
    wait_for(reports, |report| match report {
        Report::Ended(problem) => Some(problem),
        _ => None,
    })
}

fn workers_run_machines() {
    let folder = Folder::new("worker");
    let library = folder.library();
    let entry = folder.machine("");
    let screen_folder = entry.folder.join("run/screen");
    // As if a manager had been killed
    fs::create_dir(&screen_folder).unwrap();
    fs::write(screen_folder.join("old"), "").unwrap();

    let (worker, reports) = work(&library, &entry);
    let screen = wait_for(&reports, |report| match report {
        Report::Started(screen) => Some(screen),
        _ => None,
    });
    let mut screen = screen.unwrap();
    assert_eq!(fs::read_dir(&screen_folder).unwrap().count(), 1);
    let mut picture = SharedPicture::default();
    assert!(screen.read(&mut picture));
    assert_eq!((picture.width, picture.height), (2, 2));
    assert_eq!(picture.pixels, [1, 2, 3, 4]);
    drop(screen);
    wait_for_state(&reports, MachineState::Running);

    let inputs = [
        Input::Key {
            usage: 4,
            pressed: true,
        },
        Input::ReleaseKeys,
        Input::MovePointer { x: 1, y: 32767 },
        Input::PointerButton {
            button: 2,
            pressed: false,
        },
        Input::Scroll { steps: -3 },
    ];
    for input in inputs {
        worker.send(WorkerCommand::Input(input));
    }
    for input in inputs {
        let text = wait_for(&reports, |report| match report {
            Report::Event(Event::Serial { port: 1, text }) => Some(text),
            _ => None,
        });
        assert_eq!(text, format!("{input:?}"));
    }

    worker.send(WorkerCommand::Pause);
    wait_for_state(&reports, MachineState::Paused);
    // Without an effect now
    worker.send(WorkerCommand::Input(Input::ReleaseKeys));
    worker.send(WorkerCommand::Pause);
    let problem = wait_for(&reports, |report| match report {
        Report::Event(Event::Serial { port: 1, .. }) => panic!("a paused machine got input"),
        Report::Problem(problem) => Some(problem),
        _ => None,
    });
    assert_eq!(problem, "not now");
    worker.send(WorkerCommand::Resume);
    wait_for_state(&reports, MachineState::Running);
    worker.send(WorkerCommand::Pause);
    wait_for_state(&reports, MachineState::Paused);
    worker.send(WorkerCommand::Reset);
    wait_for_state(&reports, MachineState::Running);
    worker.send(WorkerCommand::Save);
    assert_eq!(wait_for_end(&reports), None);
    assert_eq!(library.condition(&entry), Ok(Condition::Saved));
    assert!(!screen_folder.exists());
    worker.send(WorkerCommand::Pause);

    // It continues, and saves itself when nobody wants it any more.
    let state = || fs::read_to_string(entry.folder.join("run/state")).unwrap();
    assert_eq!(state(), "1");
    let (worker, reports) = work(&library, &entry);
    wait_for_state(&reports, MachineState::Running);
    drop(worker);
    assert_eq!(wait_for_end(&reports), None);
    wait_until(|| library.condition(&entry) == Ok(Condition::Saved));
    assert_eq!(state(), "2");
}

fn workers_report_ends() {
    let folder = Folder::new("ends");
    let library = folder.library();
    let machine = |fault: &str| library.create(&folder.settings(fault, fault), 0).unwrap();
    let key = |usage| {
        WorkerCommand::Input(Input::Key {
            usage,
            pressed: true,
        })
    };

    let (_worker, reports) = work(&library, &machine("cannot start"));
    let problem = wait_for_end(&reports).unwrap();
    assert!(problem.contains("cannot start"), "{problem}");

    // Nobody asks these for anything: the reports come by themselves.
    let entry = machine("no faults");
    let (worker, reports) = work(&library, &entry);
    worker.send(key(0xff));
    let problem = wait_for_end(&reports).unwrap();
    assert!(problem.contains("process ended"), "{problem}");
    let (worker, reports) = work(&library, &entry);
    worker.send(key(0xfe));
    wait_for_state(&reports, MachineState::Off);
    assert_eq!(wait_for_end(&reports), None);
    // This one stands still until somebody has made room.
    let (worker, reports) = work(&library, &entry);
    worker.send(key(0xfc));
    let told = Cell::new(false);
    let hear = |report: &Report| {
        if matches!(report, Report::Event(Event::NoRoom { .. })) {
            told.set(true);
        }
    };
    wait_for(&reports, |report| {
        hear(&report);
        matches!(report, Report::State(MachineState::Paused)).then_some(())
    });
    worker.send(WorkerCommand::Resume);
    wait_for(&reports, |report| {
        hear(&report);
        matches!(report, Report::State(MachineState::Running)).then_some(())
    });
    assert!(told.get());
    worker.send(WorkerCommand::PowerOff);
    assert_eq!(wait_for_end(&reports), None);
    assert_eq!(library.condition(&entry), Ok(Condition::Off));

    // Neither of these ends the machine.
    let (worker, reports) = work(&library, &machine("no screen, cannot save"));
    wait_for(&reports, |report| {
        matches!(report, Report::Started(None)).then_some(())
    });
    let problem = |report| match report {
        Report::Problem(problem) => Some(problem),
        _ => None,
    };
    assert_eq!(wait_for(&reports, problem), "not now");
    worker.send(WorkerCommand::Save);
    assert_eq!(wait_for(&reports, problem), "the stand-in cannot save");
    worker.send(WorkerCommand::PowerOff);
    assert_eq!(wait_for_end(&reports), None);
}

fn hosts_hold_machines() {
    let folder = Folder::new("host");
    let library = folder.library();
    for name in ["One", "Two"] {
        library.create(&folder.settings(name, name), 0).unwrap();
    }
    let condition = |id| library.condition(&library.with_id(id).unwrap());
    let (sender, all) = mpsc::channel();
    let news = sender.clone();
    let tell = move |id: &str, one| _ = news.send(Some((id.to_string(), one)));
    let host = Host::start(env::current_exe().unwrap(), None, false, tell);
    let start =
        |id: &str| host.start_machine(folder.0.join("library"), id.into(), StartFrom::Usual);
    // Everything until this is true
    let wait = |is_it: &dyn Fn(&str, &HostNews) -> bool| loop {
        let one = all.recv_timeout(PATIENCE).unwrap();
        if one.is_some_and(|(id, news)| is_it(&id, &news)) {
            return;
        }
    };
    let runs =
        |news: &HostNews| matches!(news, HostNews::Report(Report::State(MachineState::Running)));
    start("three");
    wait(&|id, news| id == "three" && matches!(news, HostNews::Refused(Some(_))));
    for id in ["one", "two"] {
        start(id);
        wait(&|own, news| own == id && matches!(news, HostNews::Begun { .. }));
        wait(&|own, news| own == id && runs(news));
    }
    // It has them already.
    start("one");
    wait(&|id, news| id == "one" && matches!(news, HostNews::Refused(Some(_))));
    let has_ended = |news: &HostNews| matches!(news, HostNews::Report(Report::Ended(None)));
    // What was reported comes before the answer.
    let has_told = |wanted: &dyn Fn(&HostNews) -> bool| {
        let mut news = all.try_iter().flatten();
        news.any(|(id, news)| id == "two" && wanted(&news))
    };
    let is_paused =
        |news: &HostNews| matches!(news, HostNews::Report(Report::State(MachineState::Paused)));
    assert_eq!(host.ask("two", WorkerCommand::Pause), Some(Ok(())));
    assert!(has_told(&is_paused));
    let refusal = host.ask("two", WorkerCommand::Pause);
    assert_eq!(refusal, Some(Err("not now".into())));
    let is_problem = |news: &HostNews| matches!(news, HostNews::Report(Report::Problem(_)));
    assert!(!has_told(&is_problem));
    assert_eq!(host.ask("two", WorkerCommand::Save), Some(Ok(())));
    assert!(has_told(&has_ended));
    // It is free now.
    drop(library.claim(&library.with_id("two").unwrap()).unwrap());
    assert_eq!(host.ask("two", WorkerCommand::Pause), None);
    // One that ends by itself before it comes to that; see `stand_in`
    start("two");
    wait(&|id, news| id == "two" && runs(news));
    let end = Input::Key {
        usage: 0xfe,
        pressed: true,
    };
    host.send("two", WorkerCommand::Input(end));
    wait(&|id, news| {
        id == "two" && matches!(news, HostNews::Report(Report::Event(Event::PoweredOff)))
    });
    assert_eq!(host.ask("two", WorkerCommand::Save), None);
    assert!(has_told(&has_ended));
    start("two");
    wait(&|id, news| id == "two" && runs(news));
    host.send("two", WorkerCommand::PowerOff);
    wait(&|id, news| id == "two" && has_ended(news));
    assert_eq!(condition("two"), Ok(Condition::Off));

    // None begins any more, but this one is still told.
    host.save_all(move || _ = sender.send(None));
    start("two");
    let mut left = vec!["saves", "one", "two"];
    while !left.is_empty() {
        let done = match all.recv_timeout(PATIENCE).unwrap() {
            None => "saves",
            Some((id, news)) if id == "one" && has_ended(&news) => "one",
            Some((id, HostNews::Refused(None))) if id == "two" => "two",
            Some((_, HostNews::Begun { .. })) => panic!("it began"),
            _ => continue,
        };
        left.retain(|one| *one != done);
    }
    assert_eq!(condition("one"), Ok(Condition::Saved));
    assert_eq!(condition("two"), Ok(Condition::Off));
    host.go_on();
    start("one");
    wait(&|id, news| id == "one" && runs(news));
    drop(host);
    wait_until(|| condition("one") == Ok(Condition::Saved));
}

/// A host that lets clients in, and its machines "One" and "Two"
struct Served {
    host: Host,
    news: Receiver<(String, HostNews)>,
    /// With a short path, because that of a socket must be short
    api: Folder,
    _folder: Folder,
}

impl Served {
    fn new(name: &str, faults: &str) -> Self {
        Self::with(name, faults, |_| None)
    }

    fn with(
        name: &str,
        faults: &str,
        preferences: impl Fn(&Folder) -> Option<PreferencesFile>,
    ) -> Self {
        let folder = Folder::new(name);
        let library = folder.library();
        for name in ["One", "Two"] {
            library.create(&folder.settings(name, faults), 0).unwrap();
        }
        let api = env::temp_dir().join(format!("vb-{}-{name}", process::id()));
        let (sender, news) = mpsc::channel();
        let tell = move |id: &str, one| _ = sender.send((id.to_string(), one));
        let program = env::current_exe().unwrap();
        let host = Host::start(program, preferences(&folder), false, tell);
        host.listen(api.clone())().unwrap();
        host.use_library(folder.0.join("library"), true);
        Self {
            host,
            news,
            api: Folder(api),
            _folder: folder,
        }
    }

    fn connect(&self) -> Client {
        let mut found = local::connect(&self.api.0).unwrap();
        assert_eq!(found.len(), 1);
        let connection = found.pop().unwrap().connection.unwrap();
        // macOS refuses this if the other side has ended it already.
        _ = connection.set_read_timeout(Some(PATIENCE));
        Client {
            writer: connection.clone(),
            reader: BufReader::new(connection),
            events: vec![],
            next: 1,
        }
    }

    /// Somebody who has said hello
    fn person(&self) -> Client {
        let mut person = None;
        // The place of somebody who left is not free at once.
        wait_until(|| {
            let mut client = self.connect();
            _ = writeln!(
                client.writer,
                r#"{{"id":1,"request":"hello","protocol":1,"program":"test","for":"person"}}"#
            );
            client.next = 2;
            match client.answer() {
                (Some(1), api::Answer::Hello { library, .. }) => {
                    assert!(library.unwrap().ends_with("library"));
                    person = Some(client);
                }
                (None, api::Answer::Error { kind, .. }) => assert_eq!(kind, ErrorKind::NotNow),
                other => panic!("{other:?}"),
            }
            person.is_some()
        });
        person.unwrap()
    }
}

struct Client {
    reader: BufReader<local::Connection>,
    writer: local::Connection,
    /// Those that came before an answer
    events: Vec<(Option<String>, api::Event)>,
    next: u64,
}

impl Client {
    /// None at the end
    fn read(&mut self) -> Option<HostMessage> {
        match read_line(&mut self.reader) {
            Ok(Line::Complete(line)) => Some(serde_json::from_slice(&line).unwrap()),
            Ok(Line::End) => None,
            Err(error) if error.kind() == io::ErrorKind::ConnectionReset => None,
            other => panic!("{other:?}"),
        }
    }

    /// Whether there was one more line. The last one can be cut off.
    fn read_any(&mut self) -> bool {
        matches!(read_line(&mut self.reader), Ok(Line::Complete(_)))
    }

    /// Returns the number of the request, whose other fields are these.
    fn send(&mut self, fields: &str) -> u64 {
        let id = self.next;
        self.next += 1;
        writeln!(self.writer, "{{\"id\":{id},{fields}}}").unwrap();
        id
    }

    fn answer(&mut self) -> (Option<u64>, api::Answer) {
        loop {
            match self.read().expect("an answer") {
                HostMessage::Answer { id, answer } => return (id, answer),
                HostMessage::Event { machine, event } => self.events.push((machine, event)),
            }
        }
    }

    fn ask(&mut self, fields: &str) -> api::Answer {
        let id = self.send(fields);
        let (answered, answer) = self.answer();
        assert_eq!(answered, Some(id));
        answer
    }

    /// Asks something of the machine "one".
    fn one(&mut self, request: &str) -> api::Answer {
        self.ask(&format!(r#""machine":"one","request":"{request}""#))
    }

    #[track_caller]
    fn refused(&mut self, fields: &str, wanted: ErrorKind) -> String {
        match self.ask(fields) {
            api::Answer::Error { kind, message } if kind == wanted => message,
            other => panic!("{fields}: {other:?}"),
        }
    }

    /// Reads until this event comes.
    fn wait_for(&mut self, mut is_it: impl FnMut(&api::Event) -> bool) {
        loop {
            while !self.events.is_empty() {
                if is_it(&self.events.remove(0).1) {
                    return;
                }
            }
            match self.read().expect("an event") {
                HostMessage::Event { machine, event } => self.events.push((machine, event)),
                other => panic!("{other:?}"),
            }
        }
    }
}

fn clients_use_machines() {
    let served = Served::new("clients", "none");
    let (mut own, mut other) = (served.person(), served.person());
    assert_eq!(other.ask(r#""request":"follow""#), api::Answer::Done);
    let machines = |client: &mut Client| match client.ask(r#""request":"machines""#) {
        api::Answer::Machines { machines } => machines,
        answer => panic!("{answer:?}"),
    };
    assert!(machines(&mut own).is_empty());
    own.refused(r#""machine":"one","request":"pause""#, ErrorKind::NotHere);
    for wrong in ["three", "../one", ""] {
        let start = format!(r#""machine":"{wrong}","request":"start""#);
        let message = own.refused(&start, ErrorKind::Failed);
        assert!(message.contains("is gone"), "{message}");
    }
    assert_eq!(own.one("start"), api::Answer::Done);
    own.refused(r#""machine":"one","request":"start""#, ErrorKind::NotNow);
    let running = machines(&mut own);
    assert_eq!(running.len(), 1);
    assert_eq!((&*running[0].machine, &*running[0].name), ("one", "One"));
    assert_eq!(running[0].state, Some(MachineState::Running));
    // The program with the machine hears of it, too, and not of what was refused.
    match served.news.recv_timeout(PATIENCE).unwrap() {
        (id, HostNews::Begun { .. }) => assert_eq!(id, "one"),
        _ => panic!("something else began"),
    }

    // Both use the same machine, one after the other.
    assert_eq!(other.one("pause"), api::Answer::Done);
    let expected = api::Event::State {
        state: MachineState::Paused,
    };
    // What happened comes before the answer.
    assert_eq!(other.events.pop(), Some((Some("one".into()), expected)));
    own.refused(r#""machine":"one","request":"pause""#, ErrorKind::Failed);
    let key = r#""machine":"one","request":"key","usage":4,"pressed":true"#;
    own.refused(key, ErrorKind::NotNow);
    assert_eq!(own.one("resume"), api::Answer::Done);
    assert_eq!(own.one("reset"), api::Answer::Done);
    other.wait_for(|event| matches!(event, api::Event::Usage(usage) if usage.processor == 35));
    // It has a line and then its bytes.
    let expected = api::Answer::Picture {
        width: 2,
        height: 2,
        bytes: 12,
    };
    // Whoever has read all of them gets the next one, however fast they ask.
    for _ in 0..500 {
        assert_eq!(own.one("picture"), expected);
        let mut pixels = [0; 12];
        own.reader.read_exact(&mut pixels).unwrap();
        assert_eq!(pixels, std::array::from_fn(|n| n as u8));
    }
    let text = r#""machine":"one","request":"serial","text":"abc""#;
    assert_eq!(own.ask(text), api::Answer::Done);
    other.wait_for(|event| matches!(event, api::Event::Serial { text, .. } if text == "abc\n"));
    // Whoever does not follow hears nothing.
    assert!(own.events.is_empty());
    assert_eq!(own.ask(r#""request":"look-again""#), api::Answer::Done);
    let mut news = served.news.try_iter();
    assert!(news.any(|(_, news)| matches!(news, HostNews::LibraryChanged)));

    assert_eq!(own.one("suspend"), api::Answer::Done);
    other.wait_for(|event| *event == api::Event::Ended { problem: None });
    assert!(machines(&mut own).is_empty());
    assert_eq!(own.one("start"), api::Answer::Done);
    assert_eq!(own.one("power-off"), api::Answer::Done);
}

fn clients_leave_nothing_pressed() {
    let served = Served::new("pressed", "types slowly");
    let (mut own, mut other) = (served.person(), served.person());
    other.ask(r#""machine":"one","request":"follow""#);
    own.one("start");
    let input = |fields: &str| format!(r#""machine":"one",{fields}"#);
    let press = [
        r#""request":"key","usage":4,"pressed":true"#,
        r#""request":"key","usage":5,"pressed":true"#,
        r#""request":"key","usage":5,"pressed":false"#,
        r#""request":"pointer-button","button":1,"pressed":true"#,
    ];
    for fields in press {
        assert_eq!(own.ask(&input(fields)), api::Answer::Done);
    }
    // Somebody at the window holds one of them, too. It stays, and so does another one.
    let window = |pressed| WorkerCommand::Input(Input::Key { usage: 7, pressed });
    served.host.send("one", window(true));
    own.ask(&input(r#""request":"key","usage":7,"pressed":true"#));
    other.ask(&input(r#""request":"key","usage":6,"pressed":true"#));
    // Last, because every pressed key ends it.
    let text = own.ask(&input(r#""request":"type","text":"a""#));
    assert_eq!(text, api::Answer::Done);
    drop(own);
    let mut left = vec![
        "Key { usage: 4, pressed: false }",
        "PointerButton { button: 1, pressed: false }",
        "typed",
    ];
    while !left.is_empty() {
        other.wait_for(|event| {
            let what = match event {
                api::Event::Serial { text, .. } => text,
                api::Event::Typed { left: 2 } => "typed",
                _ => return false,
            };
            assert!(!what.contains("usage: 6, pressed: false"));
            assert!(!what.contains("usage: 7, pressed: false"));
            let count = left.len();
            left.retain(|one| *one != what);
            left.len() < count
        });
    }
    assert_eq!(other.one("release-keys"), api::Answer::Done);
    let released = "Key { usage: 6, pressed: false }";
    other.wait_for(|event| matches!(event, api::Event::Serial { text, .. } if text == released));
    // Nothing is left to release.
    assert_eq!(other.one("release-keys"), api::Answer::Done);
    other.one("pause");
    let is_key =
        |event: &api::Event| matches!(event, api::Event::Serial { text, .. } if text == released);
    assert!(!other.events.iter().any(|(_, event)| is_key(event)));
}

/// Whoever breaks out of a machine must not hold the connections of clients or the files of
/// another machine. A handle that can be inherited goes to every program that starts.
#[cfg(windows)]
fn machines_inherit_no_connections() {
    use windows_sys::Win32::Foundation::{GetHandleInformation, HANDLE_FLAG_INHERIT};
    // Their numbers are small multiples of four.
    let inherited = || -> std::collections::BTreeSet<usize> {
        let all = (4..1 << 16).step_by(4);
        all.filter(|handle| {
            let mut flags = 0;
            #[allow(unsafe_code, reason = "only the system's interface of C can do it")]
            // SAFETY: fails for a number that is no handle, and else writes one number.
            let is_known = unsafe { GetHandleInformation(*handle as _, &mut flags) } != 0;
            is_known && flags & HANDLE_FLAG_INHERIT != 0
        })
        .collect()
    };
    // What the test itself got, and what its helpers left
    let before = inherited();
    let served = Served::new("inherit", "none");
    let (mut one, two) = (served.person(), served.person());
    let start = |name: &str| format!(r#""machine":"{name}","request":"start""#);
    for name in ["one", "two"] {
        assert_eq!(one.ask(&start(name)), api::Answer::Done);
    }
    let new: Vec<_> = inherited().difference(&before).copied().collect();
    assert!(new.is_empty(), "{new:?}");
    drop(two);
}

fn bad_clients_are_refused() {
    let served = Served::new("bad", "none");
    let mut good = served.person();
    good.one("start");
    // The first line is wrong: there is one answer, and then the end.
    let hello = |protocol, caller| {
        format!(
            r#"{{"id":1,"request":"hello","protocol":{protocol},"program":"x","for":"{caller}"}}"#
        )
    };
    let long = "x".repeat((1 << 16) + 1);
    let slow = served.connect();
    for (line, wanted) in [
        (hello(99, "person"), ErrorKind::Invalid),
        (hello(1, "nobody"), ErrorKind::Invalid),
        (r#"{"id":1,"request":"machines"}"#.into(), ErrorKind::NotNow),
        ("nonsense \u{1}{{".into(), ErrorKind::Malformed),
        (long, ErrorKind::TooLong),
    ] {
        let mut client = served.connect();
        // The end can come while the line is still on its way.
        _ = writeln!(client.writer, "{line}");
        match client.answer().1 {
            api::Answer::Error { kind, .. } => assert_eq!(kind, wanted, "{line:.80}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(client.read(), None);
    }
    // Bytes that are no text, and a request that is not complete
    let mut client = served.connect();
    client.writer.write_all(&[0xff, 0, 0xc3, b'\n']).unwrap();
    assert!(matches!(client.answer().1, api::Answer::Error { .. }));
    let mut client = served.person();
    write!(
        client.writer,
        r#"{{"id":9,"machine":"one","request":"power-off"}}"#
    )
    .unwrap();
    drop(client);

    // After hello, a mistake is only an answer.
    let mut client = served.person();
    let hello = r#""request":"hello","protocol":1,"program":"x","for":"person""#;
    client.refused(hello, ErrorKind::NotNow);
    client.refused(r#""request":"save","path":"/x""#, ErrorKind::UnknownRequest);
    client.refused(r#""request":"pause""#, ErrorKind::Invalid);
    writeln!(client.writer, "{}", "x".repeat(1 << 17)).unwrap();
    let (id, answer) = client.answer();
    assert!(id.is_none() && matches!(answer, api::Answer::Error { .. }));

    // Here, nobody can have allowed anything to assistants.
    let mut assistant = served.connect();
    let hello = r#""request":"hello","protocol":1,"program":"x","for":"assistant""#;
    assistant.refused(hello, ErrorKind::NotAllowed);
    assert_eq!(assistant.read(), None);

    // Whoever says nothing is not kept. This also waits for the time to end.
    let mut slow = slow;
    _ = write!(slow.writer, "{{");
    assert!(matches!(
        slow.answer().1,
        api::Answer::Error {
            kind: ErrorKind::NotNow,
            ..
        }
    ));
    assert_eq!(slow.read(), None);

    // There is room for 16, and for others once somebody leaves.
    let mut all = vec![good, client];
    while all.len() < 16 {
        all.push(served.person());
    }
    let mut last = served.connect();
    let (id, answer) = last.answer();
    assert_eq!(id, None);
    assert!(matches!(
        answer,
        api::Answer::Error {
            kind: ErrorKind::NotNow,
            ..
        }
    ));
    assert_eq!(last.read(), None);
    all.pop();
    served.person();
    // Nothing of all this has touched the machine.
    assert_eq!(all[0].one("pause"), api::Answer::Done);
}

/// Windows throws away what a client has not read yet if we close the connection while
/// something of theirs is unread. Elsewhere, they only get an error instead of the end.
fn who_has_to_go_hears_why() {
    fn hears(mut client: Client, wanted: ErrorKind) -> Client {
        // Until the other side is done with it
        thread::sleep(Duration::from_millis(50));
        match client.answer().1 {
            api::Answer::Error { kind, .. } => assert_eq!(kind, wanted),
            other => panic!("{other:?}"),
        }
        let end = read_line(&mut client.reader);
        assert!(matches!(end, Ok(Line::End)), "{end:?}");
        client
    }
    let served = Served::new("why", "none");
    let hello = |protocol, caller| {
        format!(
            "{{\"id\":1,\"request\":\"hello\",\"protocol\":{protocol},\"program\":\"x\",\"for\":\"{caller}\"}}\n"
        )
    };
    // More than the other side reads with the first line
    let more = "x".repeat(50_000);
    let mut left = vec![];
    for (line, wanted) in [
        (hello(99, "person"), ErrorKind::Invalid),
        // Nobody can have allowed anything to assistants here.
        (hello(1, "assistant"), ErrorKind::NotAllowed),
        ("nonsense\n".into(), ErrorKind::Malformed),
    ] {
        let mut client = served.connect();
        client.writer.write_all((line + &more).as_bytes()).unwrap();
        left.push(hears(client, wanted));
    }
    // There is no place, so nobody looks at their first line.
    let all: Vec<_> = (0..16).map(|_| served.person()).collect();
    let mut client = served.connect();
    _ = client.writer.write_all(hello(1, "person").as_bytes());
    left.push(hears(client, ErrorKind::NotNow));
    drop(all);

    // Whoever stays, or goes on sending, holds nobody.
    let start = Instant::now();
    for client in &mut left {
        while client.writer.write_all(more.as_bytes()).is_ok() {
            thread::sleep(Duration::from_millis(5));
        }
    }
    assert!(start.elapsed() < PATIENCE, "{:?}", start.elapsed());
    served.person();
}

fn clients_that_never_read_stop_nobody() {
    let served = Served::new("silent", "large picture");
    let mut own = served.person();
    own.one("start");
    // The first picture does not fit into the connection, so the second one cannot
    // begin.
    let picture = r#""machine":"one","request":"picture""#;
    let mut silent = served.person();
    let first = silent.send(picture);
    let second = silent.send(picture);
    // Its requests are done, in this order.
    assert!(matches!(own.ask(picture), api::Answer::Picture { .. }));
    let bytes = 1500 * 1500 * 3;
    let mut pixels = vec![0; bytes];
    own.reader.read_exact(&mut pixels).unwrap();
    let mut answers = [silent.answer(), (None, api::Answer::Done)];
    if matches!(answers[0].1, api::Answer::Picture { .. }) {
        silent.reader.read_exact(&mut pixels).unwrap();
        answers[1] = silent.answer();
    } else {
        answers[1] = silent.answer();
        silent.reader.read_exact(&mut pixels).unwrap();
        answers.reverse();
    }
    assert_eq!(answers[0].0, Some(first));
    assert!(matches!(answers[0].1, api::Answer::Picture { bytes: all, .. } if all == bytes));
    assert!(
        pixels
            .iter()
            .enumerate()
            .all(|(n, pixel)| *pixel == n as u8)
    );
    assert_eq!(answers[1].0, Some(second));
    assert!(matches!(
        answers[1].1,
        api::Answer::Error {
            kind: ErrorKind::NotNow,
            ..
        }
    ));
    // Now the next one can come.
    assert!(matches!(silent.ask(picture), api::Answer::Picture { .. }));
    silent.reader.read_exact(&mut pixels).unwrap();

    // This one gets more and more events and reads none.
    silent.ask(r#""request":"follow""#);
    let text = "x".repeat(8000);
    let serial = format!(r#""machine":"one","request":"serial","text":"{text}""#);
    for _ in 0..600 {
        assert_eq!(own.ask(&serial), api::Answer::Done);
    }
    // It lost its connection, after what was on its way already.
    let mut count = 0;
    while silent.read_any() {
        count += 1;
    }
    assert!(count < 600, "{count}");
    assert_eq!(own.one("pause"), api::Answer::Done);
}

fn clients_hear_of_the_end() {
    let served = Served::new("end", "saves slowly");
    let (mut own, mut other) = (served.person(), served.person());
    other.ask(r#""request":"follow""#);
    own.one("start");
    let (sender, saves) = mpsc::channel();
    served.host.save_all(move || _ = sender.send(()));
    saves.recv_timeout(PATIENCE).unwrap();
    own.refused(r#""machine":"two","request":"start""#, ErrorKind::NotNow);
    other.wait_for(|event| *event == api::Event::Closing);
    other.wait_for(|event| *event == api::Event::Ended { problem: None });
    served.host.go_on();
    other.wait_for(|event| *event == api::Event::GoingOn);
    own.ask(r#""machine":"two","request":"start""#);
    let Served { host, api, .. } = served;
    drop(host);
    assert_eq!(own.read(), None);
    while other.read().is_some() {}
    // Nobody can come any more, and nothing is left.
    wait_until(|| local::connect(&api.0).unwrap().is_empty());
}

/// A command line that has the machine "one" and waits for commands
struct Holder {
    process: process::Child,
    output: BufReader<process::ChildStdout>,
}

impl Holder {
    fn start(folder: &Folder, name: &str) -> Self {
        let mut process = command(folder, &["start", name]).spawn().unwrap();
        let output = BufReader::new(process.stdout.take().unwrap());
        let mut holder = Self { process, output };
        // Afterwards, it has started.
        holder.say("pause nobody");
        holder.say("home-network on");
        while holder.line().unwrap() != "ok" {}
        holder
    }

    fn say(&mut self, line: &str) {
        writeln!(self.process.stdin.as_mut().unwrap(), "{line}").unwrap();
    }

    fn line(&mut self) -> Option<String> {
        match read_line(&mut self.output).unwrap() {
            Line::Complete(line) => Some(String::from_utf8(line).unwrap()),
            _ => None,
        }
    }
}

fn commands_reach_other_programs() {
    let folder = Folder::short("two");
    for name in ["One", "Two"] {
        let settings = folder.settings(name, "none");
        folder.library().create(&settings, 0).unwrap();
    }
    let mut holder = Holder::start(&folder, "one");
    let run = |arguments: &[&str]| {
        let (success, text) = execute(&folder, arguments, "");
        assert!(success, "{arguments:?}: {text}");
        text
    };
    let refused = |arguments: &[&str], part: &str| {
        let (success, text) = execute(&folder, arguments, "");
        assert!(!success && text.contains(part), "{arguments:?}: {text}");
    };
    assert_eq!(
        run(&["list"]),
        "One: running in another program\nTwo: off\n"
    );
    run(&["pause", "one"]);
    assert!(run(&["show", "one"]).contains("state:      paused in another program\n"));
    refused(&["pause", "one"], "not now");
    run(&["continue-all"]);
    run(&["reset", "one"]);
    let usage = "One: running in another program, processor 35 %";
    wait_until(|| run(&["list"]).contains(usage));
    run(&["pause-all"]);
    assert!(run(&["list"]).contains("One: paused in another program\n"));
    run(&["continue", "one"]);
    run(&["shut-down", "one"]);
    run(&["serial", "one", "abc"]);
    refused(&["serial", "one"], "only the program that runs one");
    assert_eq!(run(&["type", "one", "a"]), "One: the text was typed\n");
    refused(&["type", "one", "\u{2192}"], "no keys for");
    run(&["picture", "one", "picture.ppm"]);
    let picture = fs::read(folder.0.join("picture.ppm")).unwrap();
    assert_eq!(
        picture,
        b"P6\n2 2\n255\n\0\x01\x02\x03\x04\x05\x06\x07\x08\t\n\x0b"
    );
    refused(&["picture", "one", "picture.ppm"], "is there already");
    refused(&["change", "one", "--memory", "128"], "only its disc");
    refused(&["start", "one"], "runs already, in another program");
    // A command line starts nothing for others.
    refused(&["start", "two", "--in-window"], "no open window");
    refused(&["pause", "two"], "two does not run");

    // The person there reads who did it.
    let mut reset = false;
    run(&["reset", "one"]);
    while !reset {
        reset = holder.line().unwrap() == "One: another program reset it";
    }
    // The first program ends with its last machine. Whoever saved it hears that it
    // worked.
    run(&["save", "one"]);
    assert_eq!(run(&["list"]), "One: saved\nTwo: off\n");
    let mut lines = vec![];
    while let Some(line) = holder.line() {
        lines.push(line);
    }
    // It also said what it heard of its machine.
    assert!(
        lines.contains(&"One: the text was typed".into()),
        "{lines:?}"
    );
    // One of its own commands failed.
    assert!(!holder.process.wait().unwrap().success());

    // Another library has other machines, also with the same names.
    let mut holder = Holder::start(&folder, "one");
    let mut other = command(&folder, &[]);
    other.args(["--folder", "elsewhere", "list"]);
    let output = other.output().unwrap();
    assert!(output.status.success() && output.stdout.is_empty());
    run(&["power-off", "one"]);
    while holder.line().is_some() {}
    holder.process.wait().unwrap();
    assert_eq!(run(&["list"]), "One: off\nTwo: off\n");
}

/// A host in the place of the window
fn commands_use_the_window() {
    let folder = Folder::short("win");
    let library = folder.library();
    for (name, faults) in [("One", "none"), ("Two", "types slowly")] {
        library.create(&folder.settings(name, faults), 0).unwrap();
    }
    let (sender, news) = mpsc::channel();
    let tell = move |id: &str, one| _ = sender.send((id.to_string(), one));
    let host = Host::start(env::current_exe().unwrap(), None, false, tell);
    host.listen(folder.preferences().api_folder())().unwrap();
    host.use_library(folder.0.join("library"), true);
    let run = |arguments: &[&str]| {
        let (success, text) = execute(&folder, arguments, "");
        assert!(success, "{arguments:?}: {text}");
        text
    };
    let heard_of_change = || {
        let mut news = news.try_iter();
        news.any(|(_, news)| matches!(news, HostNews::LibraryChanged))
    };
    // Once from the disc, which the window does, too
    let from_disc = ["start", "one", "--in-window", "--from-disc"];
    let refused = |part: &str| {
        let (success, text) = execute(&folder, &from_disc, "");
        assert!(!success && text.contains(part), "{text}");
    };
    refused("no disc in the drive");
    fs::write(folder.0.join("disc"), "disc").unwrap();
    run(&["change", "one", "--dvd", "disc"]);
    run(&from_disc);
    let log = || log_of(&library.find("one").unwrap());
    assert!(log().contains(r#""--start-from", "disc""#), "{}", log());
    run(&["save", "one"]);
    refused("a saved machine continues");
    run(&["discard", "one"]);
    run(&["change", "one", "--sound", "speakers"]);
    run(&["start", "one", "--in-window"]);
    news.try_iter().for_each(drop);
    for (word, shown, muted) in [
        ("on", "speakers, muted\n", true),
        ("off", "speakers\n", false),
    ] {
        run(&["mute", "one", word]);
        // The window hears it, too.
        let is_told = |(id, news): (String, HostNews)| {
            id == "one" && matches!(news, HostNews::Report(Report::Muted(new)) if new == muted)
        };
        assert!(news.try_iter().any(is_told));
        let text = run(&["show", "one"]);
        assert!(text.contains(&format!("sound:      {shown}")), "{text}");
    }
    let refused_mute = |arguments: &[&str], part: &str| {
        let (success, text) = execute(&folder, arguments, "");
        assert!(!success && text.contains(part), "{text}");
    };
    refused_mute(&["mute", "one", "loud"], "on or off");
    run(&["power-off", "one"]);
    run(&["change", "one", "--sound", "none"]);
    run(&["start", "one", "--in-window"]);
    refused_mute(&["mute", "one", "on"], "nothing to mute");
    run(&["power-off", "one"]);
    run(&["start", "one"]);
    let last = log().lines().last().map(String::from).unwrap();
    assert!(!last.contains("--start-from"), "{last}");
    run(&["discard", "one"]);

    news.try_iter().for_each(drop);
    run(&["change", "one", "--group", "Daily"]);
    assert!(heard_of_change());
    run(&["list"]);
    assert!(!heard_of_change());
    // The window has nothing to keep without a disk.
    run(&["start", "one", "--in-window"]);
    let (success, text) = execute(&folder, &["snapshot", "one", "Now"], "");
    assert!(!success && text.contains("has no disk"), "{text}");
    run(&["power-off", "one"]);
    run(&["add-disk", "one", "1"]);
    run(&["start", "one", "--in-window"]);
    run(&["snapshot", "one", "Now"]);
    let text = run(&["snapshots", "one"]);
    assert!(text.contains("Now: ") && text.contains("memory "), "{text}");
    run(&["power-off", "one"]);
    news.try_iter().for_each(drop);
    // The command line does not wait for the machine.
    assert_eq!(run(&["start", "one", "--in-window"]), "");
    assert_eq!(host.ask("one", WorkerCommand::Pause), Some(Ok(())));
    // Both have a part of the group.
    run(&["change", "two", "--group", "Daily", "--place", "2"]);
    let (success, text) = execute(
        &folder,
        &["start-group", "Daily"],
        "list\nsave-group Daily\n",
    );
    assert!(success, "{text}");
    for part in [
        "One: running\n",
        "One: running in another program\n",
        "Two: running\n",
    ] {
        assert!(text.contains(part), "{text}");
    }
    assert!(host.ask("one", WorkerCommand::Pause).is_none());

    // The command waits until the text is typed, and somebody else can stop that.
    run(&["start", "two", "--in-window"]);
    let typing = command(&folder, &["type", "two", "a"]).spawn().unwrap();
    wait_until(|| {
        let mut news = news.try_iter();
        news.any(|(_, news)| matches!(news, HostNews::Report(Report::Event(Event::Serial { text, .. })) if text == "[[0, 4]]\n"))
    });
    host.send("two", WorkerCommand::StopTyping);
    let output = typing.wait_with_output().unwrap();
    assert_eq!(output.stdout, b"Two: typing stopped with 2 keys left\n");
    // While it closes, nothing begins.
    host.save_all(|| ());
    let (success, text) = execute(&folder, &["start", "one", "--in-window"], "");
    assert!(!success && text.contains("is closing"), "{text}");
    host.end();
    wait_until(|| run(&["list"]) == "One: saved\nTwo: saved\n");
}

fn commands_close_other_machines() {
    let folder = Folder::short("close");
    let library = folder.library();
    for (name, faults) in [("One", ""), ("Two", "is older")] {
        let settings = Settings {
            network: Network::Nat,
            forwards: vec!["50080:80".parse().unwrap()],
            open_to: Some("10.1.2.0/24".parse().unwrap()),
            ..folder.settings(name, faults)
        };
        library.create(&settings, 0).unwrap();
    }
    allow(&folder.preferences());
    let mut holders = [Holder::start(&folder, "one"), Holder::start(&folder, "two")];
    let (_, text) = execute(&folder, &["show", "one"], "");
    assert!(text.contains("open to:    10.1.2.0/24\n"), "{text}");
    let start = Instant::now();
    let (success, text) = execute(&folder, &["home-network", "off"], "");
    assert!(
        success && start.elapsed() < Duration::from_secs(10),
        "{text}"
    );
    for part in ["One: closed to", "Two: STILL OPEN"] {
        assert!(text.contains(part), "{text}");
    }
    let (_, text) = execute(&folder, &["show", "two"], "");
    assert!(text.contains("10.1.2.0/24, STILL OPEN"), "{text}");
    for holder in &mut holders {
        drop(holder.process.stdin.take());
        holder.process.wait().unwrap();
    }
}

/// Somebody who listens and answers with these lines, one for each request, and then
/// goes away, or does not answer any more.
fn pretend(folder: &Folder, lines: Vec<String>, stays: bool) -> thread::JoinHandle<()> {
    let listener = local::Listener::open(&folder.preferences().api_folder()).unwrap();
    thread::spawn(move || {
        let mut connection = listener.accept().unwrap().unwrap();
        let mut input = BufReader::new(connection.clone());
        for line in lines {
            read_line(&mut input).unwrap();
            writeln!(connection, "{line}").unwrap();
        }
        // The next request
        _ = read_line(&mut input);
        if stays {
            _ = read_line(&mut input);
        }
    })
}

fn ends_of_other_programs_are_told() {
    let folder = Folder::short("middle");
    let library = folder.library();
    let entry = folder.machine("");
    let _claim = library.claim(&entry).unwrap();
    let path = folder.0.join("library");
    let hello = format!(
        r#"{{"id":1,"answer":"hello","protocol":1,"program":"x","library":{path:?},"new":1}}"#
    );
    let machine = r#"{"machine":"test","name":"Test","state":"running","openness":"private","picture":[0,0],"relative":false}"#;
    let machines = format!(r#"{{"id":2,"answer":"machines","machines":[{machine}]}}"#);
    let event = r#"{"machine":"test","event":"something-new"}"#;
    let save = |lines, stays, part: &str| {
        let other = pretend(&folder, lines, stays);
        let (success, text) = execute(&folder, &["save", "test"], "");
        assert!(!success && text.contains(part), "{part:?}: {text}");
        other.join().unwrap();
    };
    // It goes away in the middle.
    let both = format!("{event}\n{machines}");
    save(
        vec![hello.clone(), both],
        false,
        "nobody knows whether it was done",
    );
    save(vec![hello.clone()], false, "cannot be asked");
    save(vec![], false, "cannot be asked");
    save(
        vec!["teapot".into()],
        false,
        "something else than an answer",
    );
    let old = r#"{"id":1,"answer":"error","kind":"invalid","message":"protocol 2, not 1"}"#;
    save(vec![old.into()], false, "protocol 2, not 1");
    // It hangs. Only the time ends that.
    save(vec![], true, "does not answer");
}

fn crashed_programs_are_no_obstacle() {
    let folder = Folder::short("crash");
    let library = folder.library();
    let entry = folder.machine("");
    let sockets = || {
        let files = fs::read_dir(folder.preferences().api_folder()).unwrap();
        let paths = files.map(|file| file.unwrap().path());
        let sockets = paths.filter(|path| path.extension().is_some_and(|name| name == "sock"));
        sockets.collect::<Vec<_>>()
    };
    let mut holder = Holder::start(&folder, "test");
    let left = sockets();
    assert_eq!(left.len(), 1);
    holder.process.kill().unwrap();
    holder.process.wait().unwrap();
    assert_eq!(sockets(), left);
    wait_until(|| library.condition(&entry) == Ok(Condition::Saved));
    let (success, text) = execute(&folder, &["list"], "");
    assert_eq!((success, &*text), (true, "Test: saved\n"));
    let (success, text) = execute(&folder, &["pause", "test"], "");
    assert!(!success && text.contains("test does not run"), "{text}");
    // The next one takes what is left away, and can be found.
    let mut holder = Holder::start(&folder, "test");
    assert!(sockets().len() == 1 && sockets() != left);
    let (success, text) = execute(&folder, &["save", "test"], "");
    assert!(success, "{text}");
    holder.process.wait().unwrap();
}

fn second_disk_comes_and_goes() {
    let folder = Folder::new("second-disk");
    let library = folder.library();
    let settings = Settings {
        disk: Disk::Growing,
        ..folder.settings("One", "none")
    };
    let entry = library.create(&settings, 1 << 20).unwrap();
    let second = |entry: &Entry| {
        library
            .find(&entry.id)
            .unwrap()
            .settings
            .unwrap()
            .second_disk
    };
    let lock = |locked| {
        let settings = library.find(&entry.id).unwrap().settings.unwrap();
        let new = Settings { locked, ..settings };
        library.change(&entry, &new).unwrap();
    };
    lock(true);
    let refusal = library.add_disk(&entry, Disk::Fixed, 1 << 20);
    assert!(refusal.unwrap_err().contains("locked"));
    lock(false);
    assert!(library.remove_second_disk(&entry).is_err());
    // As if a manager had been killed on the way
    let file = entry.folder.join("disk2.img");
    fs::write(&file, "left over").unwrap();
    library.add_disk(&entry, Disk::Fixed, 1 << 20).unwrap();
    assert_eq!(second(&entry), Disk::Fixed);
    assert_eq!(file.metadata().unwrap().len(), 1 << 20);
    assert!(library.add_disk(&entry, Disk::Growing, 1 << 20).is_err());
    fs::write(&file, "contents").unwrap();
    let place = library.remove_second_disk(&entry).unwrap();
    assert_eq!(second(&entry), Disk::None);
    assert_eq!(fs::read(&place).unwrap(), b"contents");
    let trash = fs::read_dir(place.parent().unwrap()).unwrap();
    assert_eq!(trash.count(), 2);

    // Without a first one, the new one becomes that.
    let settings = Settings {
        name: "Two".into(),
        disk: Disk::None,
        ..settings
    };
    let entry = library.create(&settings, 0).unwrap();
    library.add_disk(&entry, Disk::Growing, 1 << 20).unwrap();
    assert!(entry.folder.join("disk.qcow2").exists());
    library.add_disk(&entry, Disk::Growing, 1 << 20).unwrap();
    assert!(entry.folder.join("disk2.qcow2").exists());
    library.compact(&entry).unwrap();
    // `vblub` gets both, and a saved machine keeps them.
    let mut running = start(&library, &entry).unwrap();
    let arguments = log_of(&entry);
    for part in ["disk2.qcow2", "--second-disk-format"] {
        assert!(arguments.contains(part), "{arguments}");
    }
    running.save().unwrap();
    drop(running);
    assert!(library.remove_second_disk(&entry).is_err());
    assert!(library.compact(&entry).is_err());
}

/// Opens a disk in layers for reading.
fn open_disk(path: &Path) -> Box<dyn Base> {
    let file = fs::File::open(path).unwrap();
    if path.extension() == Some("img".as_ref()) {
        return Box::new(Raw::open(file, Access::Read).unwrap());
    }
    let image = Qcow2::open(file, Access::Read).unwrap();
    let base = image.base().map(|base| base.name.clone());
    Box::new(
        match base {
            Some(name) => image.with_base(open_disk(&path.with_file_name(name))),
            None => image.without_base(),
        }
        .unwrap(),
    )
}

fn read_disk(folder: &Path, name: &str) -> Vec<u8> {
    let mut data = Vec::new();
    open_disk(&folder.join(name))
        .read_to_end(&mut data)
        .unwrap();
    data
}

/// Writes like a guest.
fn write_disk(folder: &Path, name: &str, position: u64, byte: u8) {
    let path = folder.join(name);
    let mut options = fs::File::options();
    let file = options.read(true).write(true).open(&path).unwrap();
    let data = [byte; 10_000];
    if name.ends_with(".img") {
        let mut disk = Raw::open(file, Access::Write).unwrap();
        disk.seek(io::SeekFrom::Start(position)).unwrap();
        disk.write_all(&data).unwrap();
        return;
    }
    let image = Qcow2::open(file, Access::Write).unwrap();
    let base = image.base().map(|base| base.name.clone());
    let mut disk = match base {
        Some(name) => image.with_base(open_disk(&folder.join(name))),
        None => image.without_base(),
    }
    .unwrap();
    disk.seek(io::SeekFrom::Start(position)).unwrap();
    disk.write_all(&data).unwrap();
    disk.flush().unwrap();
}

fn layers(folder: &Path) -> Vec<PathBuf> {
    let files = fs::read_dir(folder).unwrap();
    let mut paths: Vec<_> = files.map(|file| file.unwrap().path()).collect();
    paths.retain(|path| {
        let name = path.file_name().unwrap().to_str().unwrap();
        name.starts_with("layer-")
    });
    paths.sort();
    paths
}

/// A machine with a growing and a fixed disk, both with something on them
fn with_two_disks(folder: &Folder) -> Entry {
    let library = folder.library();
    let settings = Settings {
        disk: Disk::Growing,
        group: Some(Group::new("Daily")),
        ..folder.settings("Old", "")
    };
    let entry = library.create(&settings, 1 << 20).unwrap();
    library.add_disk(&entry, Disk::Fixed, 1 << 20).unwrap();
    write_disk(&entry.folder, "disk.qcow2", 5000, 1);
    write_disk(&entry.folder, "disk2.img", 7000, 2);
    fs::write(entry.folder.join("run/nvram"), "settings memory").unwrap();
    library.find("Old").unwrap()
}

fn clones_go_their_own_way() {
    let folder = Folder::new("clones");
    let library = folder.library();
    let old = with_two_disks(&folder);
    let old_settings = old.settings.clone().unwrap();
    let contents = ["disk.qcow2", "disk2.img"].map(|name| read_disk(&old.folder, name));
    let clone = |entry: &Entry, name: &str, kind| library.clone_machine(entry, name, kind, false);

    // Only complete machines that are off, and nothing changes otherwise
    let mut running = start(&library, &old).unwrap();
    assert_refused(clone(&old, "New", CloneKind::Linked), "in use");
    running.save().unwrap();
    drop(running);
    for kind in [CloneKind::Linked, CloneKind::Full] {
        assert_refused(clone(&old, "New", kind), "saved");
    }
    library.discard_state(&old).unwrap();
    assert_refused(clone(&old, "old", CloneKind::Full), "already a machine");
    let lock = |locked| {
        let settings = library.find("Old").unwrap().settings.unwrap();
        library
            .change(&old, &Settings { locked, ..settings })
            .unwrap();
    };
    lock(true);
    assert_refused(clone(&old, "New", CloneKind::Linked), "locked");
    assert!(layers(&old.folder).is_empty());

    let full = clone(&old, "Full", CloneKind::Full).unwrap();
    assert!(layers(&old.folder).is_empty() && layers(&full.folder).is_empty());
    let full_settings = full.settings.clone().unwrap();
    assert_ne!(full_settings.mac_address, old_settings.mac_address);
    let expected = Settings {
        name: "Full".into(),
        mac_address: full_settings.mac_address,
        group: None,
        ..old_settings
    };
    assert_eq!(full_settings, expected);
    lock(false);

    let linked = clone(&old, "Linked", CloneKind::Linked).unwrap();
    // Neither the same machine nor its clone changed, so there are no new layers.
    let known = layers(&old.folder);
    let second = clone(&old, "Second", CloneKind::Linked).unwrap();
    assert_eq!(layers(&old.folder), known);
    let of_clone = clone(&linked, "Of the clone", CloneKind::Linked).unwrap();
    assert_eq!(layers(&linked.folder).len(), known.len());
    assert_eq!(layers(&of_clone.folder).len(), known.len());
    // The disk of fixed size became a layer.
    let both = [old.clone(), linked.clone(), second.clone()];
    for entry in &both {
        let settings = library.find(&entry.id).unwrap().settings.unwrap();
        assert_eq!(settings.second_disk, Disk::Growing);
        assert_eq!(layers(&entry.folder).len(), 2);
        let nvram = fs::read(entry.folder.join("run/nvram")).unwrap();
        assert_eq!(nvram, b"settings memory");
        for (name, contents) in ["disk.qcow2", "disk2.qcow2"].into_iter().zip(&contents) {
            assert!(read_disk(&entry.folder, name) == *contents);
            let size = entry.folder.join(name).metadata().unwrap().len();
            assert!(size < 1 << 19, "{size}");
        }
        #[cfg(unix)]
        for layer in layers(&entry.folder) {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(layer.metadata().unwrap().nlink(), 4);
        }
    }
    assert!(read_disk(&full.folder, "disk.qcow2") == contents[0]);
    assert!(read_disk(&full.folder, "disk2.img") == contents[1]);

    // Both run at the same time, and `vblub` gets the layers.
    let mut running = [&old, &linked].map(|entry| start(&library, entry).unwrap());
    for entry in [&old, &linked] {
        let arguments = log_of(entry);
        for part in ["\"--disk-base\"", "\"--second-disk-base\""] {
            assert_eq!(arguments.matches(part).count(), 1, "{arguments}");
        }
    }
    for running in &mut running {
        running.power_off().unwrap();
    }
    drop(running);

    // What happens to one does not matter to the others.
    write_disk(&old.folder, "disk.qcow2", 100_000, 3);
    let changed = read_disk(&old.folder, "disk.qcow2");
    assert!(changed != contents[0]);
    library.compact(&old).unwrap();
    assert!(read_disk(&old.folder, "disk.qcow2") == changed);
    library
        .clone_machine(&old, "Third", CloneKind::Linked, false)
        .unwrap();
    assert_eq!(layers(&old.folder).len(), 3);
    let trash = folder.0.join("library/trash");
    for entry in [&old, &second] {
        library.delete(entry).unwrap();
    }
    fs::remove_dir_all(&trash).unwrap();
    fs::create_dir(&trash).unwrap();
    drop(library.claim(&linked).unwrap());
    assert!(read_disk(&linked.folder, "disk.qcow2") == contents[0]);
    let third = library.find("Third").unwrap();
    assert!(read_disk(&third.folder, "disk.qcow2") == changed);

    // A disk in the trash is complete.
    let place = library.remove_second_disk(&linked).unwrap();
    assert!(read_disk(&place, "disk2.qcow2") == contents[1]);
    assert_eq!(layers(&place).len(), 1);
    assert_eq!(layers(&linked.folder).len(), 1);

    library.detach(&third).unwrap();
    assert!(layers(&third.folder).is_empty());
    assert!(read_disk(&third.folder, "disk.qcow2") == changed);
    assert!(read_disk(&third.folder, "disk2.qcow2") == contents[1]);
    assert_refused(library.detach(&third), "not linked");
    drop(library.claim(&third).unwrap());
    assert!(read_disk(&linked.folder, "disk.qcow2") == contents[0]);
}

fn changed_layers_are_noticed() {
    let folder = Folder::new("layers");
    let library = folder.library();
    let old = with_two_disks(&folder);
    let new = library
        .clone_machine(&old, "New", CloneKind::Linked, false)
        .unwrap();
    for layer in layers(&old.folder) {
        let mut permissions = layer.metadata().unwrap().permissions();
        assert!(permissions.readonly());
        #[expect(clippy::permissions_set_readonly_false, reason = "it is a test")]
        permissions.set_readonly(false);
        fs::set_permissions(&layer, permissions).unwrap();
        // The next one who uses it repairs that.
        drop(library.claim(&new).unwrap());
        assert!(layer.metadata().unwrap().permissions().readonly());

        let good = fs::read(&layer).unwrap();
        let mut other_start = good.clone();
        other_start[40] ^= 1;
        for bad in [&good[..good.len() - 1], &other_start] {
            // Its other name is in the other folder.
            replace_contents(&layer, bad);
            for entry in [&old, &new] {
                assert_refused(start(&library, entry), "not as it was");
            }
            replace_contents(&layer, &good);
        }
        // One that is gone
        let away = folder.0.join("away");
        fs::rename(&layer, &away).unwrap();
        // For a moment, macOS can still find a file with two names where it was.
        let end = Instant::now() + Duration::from_secs(5);
        while layer.exists() {
            assert!(Instant::now() < end, "the file did not go away");
            thread::sleep(Duration::from_millis(1));
        }
        assert_refused(library.claim(&old), "cannot");
        drop(library.claim(&new).unwrap());
        fs::rename(&away, &layer).unwrap();
    }
    drop(library.claim(&old).unwrap());
    // Length and start are right, but nobody knows this layer.
    fs::remove_file(old.folder.join("layers.json")).unwrap();
    assert_refused(library.claim(&old), "is not in layers.json");
}

/// Writes into the same file, although it can only be read.
fn replace_contents(path: &Path, contents: &[u8]) {
    let set = |readonly| {
        let mut permissions = path.metadata().unwrap().permissions();
        permissions.set_readonly(readonly);
        fs::set_permissions(path, permissions).unwrap();
    };
    set(false);
    fs::write(path, contents).unwrap();
    set(true);
}

fn machines_get_numbers_in_their_networks() {
    let folder = Folder::new("numbers");
    let library = folder.library();
    let number = |entry: &Entry| {
        let settings = entry.settings.as_ref().unwrap();
        settings.shared_network.as_ref().map(|own| own.number)
    };
    let create = |name: &str, network: &str| {
        let mut settings = folder.settings(name, "");
        settings.network = Network::Between;
        settings.shared_network = Some(SharedNetwork::new(network));
        library.create(&settings, 1).unwrap()
    };
    let one = create("One", "Office");
    // Numbers are free in all networks, as long as there are enough.
    let two = create("Two", "Home");
    assert_eq!([&one, &two].map(number), [Some(1), Some(2)]);
    let clone = library
        .clone_machine(&one, "Three", CloneKind::Full, true)
        .unwrap();
    assert_eq!(number(&clone), Some(3));

    // A change keeps the number, and a new choice takes a free one.
    let mut settings = two.settings.clone().unwrap();
    settings.shared_network.as_mut().unwrap().name = "Office".into();
    library.change(&two, &settings).unwrap();
    assert_eq!(number(&library.find("Two").unwrap()), Some(2));
    settings.shared_network.as_mut().unwrap().number = 0;
    library.change(&two, &settings).unwrap();
    assert_eq!(number(&library.find("Two").unwrap()), Some(2));
    settings.network = Network::Isolated;
    settings.shared_network = None;
    library.change(&two, &settings).unwrap();
    assert_eq!(number(&create("Four", "office")), Some(2));
}

fn commands_clone_machines() {
    let folder = Folder::new("clone-commands");
    let old = with_two_disks(&folder);
    let contents = read_disk(&old.folder, "disk.qcow2");
    let input = "clone Old Linked\nclone Linked \"The copy\" --keep-address --full\ndetach Linked\n\
                 clone Old\nclone Old X --fast\ndetach \"The copy\"\n";
    let (success, text) = execute(&folder, &[], input);
    assert!(!success);
    assert_eq!(text.matches("ok\n").count(), 3, "{text}");
    for part in ["needs a value", "no option --fast", "not linked"] {
        assert!(text.contains(part), "{text}");
    }
    for name in ["linked", "the-copy"] {
        let machine = old.folder.with_file_name(name);
        assert!(layers(&machine).is_empty());
        assert!(read_disk(&machine, "disk.qcow2") == contents);
    }
    assert_eq!(layers(&old.folder).len(), 2);
    let library = folder.library();
    let address = |name| library.find(name).unwrap().settings.unwrap().mac_address;
    assert_eq!(address("The copy"), address("Linked"));
    assert_ne!(address("Linked"), address("Old"));
}

fn trash_is_emptied_only_on_request() {
    let folder = Folder::new("trash");
    let library = folder.library();
    let old = with_two_disks(&folder);
    let contents = read_disk(&old.folder, "disk.qcow2");
    assert_eq!(library.trash(), Ok(vec![]));
    library.take_snapshot(&old, "One").unwrap();
    let new = library
        .clone_machine(&old, "New", CloneKind::Linked, false)
        .unwrap();
    write_disk(&old.folder, "disk.qcow2", 100_000, 3);
    library.go_back(&old, "One", Path::new("unused")).unwrap();
    library.delete_snapshot(&old, "One").unwrap();
    let own = library.space_of_machine(&old).unwrap();
    library.delete(&old).unwrap();
    let items = library.trash().unwrap();
    let mut titles: Vec<_> = items.iter().map(|item| item.title.as_str()).collect();
    titles.sort_unstable();
    let expected = ["Old", "Old, a deleted snapshot"];
    assert_eq!(titles, expected);
    assert!(items.iter().all(|item| item.time.is_some()));
    let space = library.space_in_trash(&items).unwrap();
    assert!(space >= own && own > 0, "{space} {own}");

    let (success, text) = execute(&folder, &["empty-trash"], "");
    assert!(!success && text.contains("needs a value"), "{text}");
    assert!(!execute(&folder, &["empty-trash", "please"], "").0);
    let (success, text) = execute(&folder, &["trash"], "");
    let line = "a deleted snapshot, last changed: ";
    assert!(success && text.contains(line), "{text}");
    assert_eq!(library.trash().unwrap(), items);

    // Only what somebody saw
    let (success, text) = execute(&folder, &["delete", "New"], "");
    assert!(success && text.contains("frees no space before"), "{text}");
    let new_items = library.trash().unwrap();
    let left: Vec<_> = new_items
        .into_iter()
        .filter(|item| !items.contains(item))
        .collect();
    let shared = library.space_in_trash(&left).unwrap();
    library.empty_trash(&items).unwrap();
    assert_eq!(library.trash().unwrap(), left);
    assert!(read_disk(&left[0].path, "disk.qcow2") == contents);
    if cfg!(unix) {
        // Its disk had other names before, so it would not have become free.
        assert!(library.space_in_trash(&left).unwrap() > shared);
    }

    // And only there
    let trash = folder.0.join("library/trash");
    let mut wrong = left[0].clone();
    for path in [
        new.folder.with_file_name("other"),
        trash.clone(),
        trash.join(".."),
        left[0].path.join("disk.qcow2"),
    ] {
        wrong.path = path;
        assert_refused(library.empty_trash(&[wrong.clone()]), "not in the trash");
    }
    let (success, text) = execute(&folder, &["empty-trash", "--forever"], "");
    assert!(success && text.contains("destroyed"), "{text}");
    assert_eq!(library.trash(), Ok(vec![]));
}

fn disks_become_larger() {
    let folder = Folder::new("enlarge");
    let library = folder.library();
    let entry = with_two_disks(&folder);
    let input = "enlarge Old 1\nenlarge Old 1\nenlarge Old 1 --second\nenlarge Old 2 -x\n";
    let (_, text) = execute(&folder, &[], input);
    for part in ["only become larger", "no option"] {
        assert!(text.contains(part), "{text}");
    }
    let sizes = library.disk_sizes(&library.find("Old").unwrap());
    assert_eq!(sizes, [Some(1 << 30); 2]);
    let _running = start(&library, &entry).unwrap();
    assert_refused(library.enlarge_disk(&entry, false, 2 << 30), "in use");
}

fn changes_are_discarded() {
    let folder = Folder::new("discard");
    let library = folder.library();
    let entry = with_two_disks(&folder);
    let input = "discard-changes Old maybe\ndiscard-changes Old on\n";
    let (_, text) = execute(&folder, &[], input);
    for part in ["on or off", "lost for good at each shutdown"] {
        assert!(text.contains(part), "{text}");
    }
    let names = ["disk.qcow2", "disk2.qcow2"];
    let old = names.map(|name| read_disk(&entry.folder, name));
    let nvram = entry.folder.join("run/nvram");
    let use_machine = || {
        write_disk(&entry.folder, "disk.qcow2", 90_000, 8);
        write_disk(&entry.folder, "disk2.qcow2", 90_000, 9);
        fs::write(&nvram, "changed").unwrap();
    };
    let is_old = || {
        let disks = names.map(|name| read_disk(&entry.folder, name));
        assert_eq!(
            disks == old,
            fs::read(&nvram).unwrap() == b"settings memory"
        );
        disks == old
    };
    // Shutting down
    let mut running = start(&library, &entry).unwrap();
    use_machine();
    running.power_off().unwrap();
    assert!(is_old());
    drop(running);
    // Saving and going on
    let mut running = start(&library, &entry).unwrap();
    use_machine();
    running.save().unwrap();
    drop(running);
    assert!(!is_old());
    let mut running = start(&library, &entry).unwrap();
    assert!(!is_old());
    running.power_off().unwrap();
    assert!(is_old());
    drop(running);
    let mut running = start(&library, &entry).unwrap();
    use_machine();
    running.save().unwrap();
    drop(running);
    let (_, text) = execute(&folder, &["discard", "Old"], "");
    assert!(text.contains("cannot be used any more"), "{text}");
    drop(library.claim(&entry).unwrap());
    assert!(is_old());
    // A manager that was killed during a run
    use_machine();
    let input = "start Old\npower-off Old\nenlarge Old 1\nsnapshot Old One\n";
    let (_, text) = execute(&folder, &[], input);
    for part in ["its changes were discarded", "switch that off first"] {
        assert!(text.contains(part), "{text}");
    }
    assert!(is_old());
    // It is no setting like the others, and clones start without it.
    let settings = library.find("Old").unwrap().settings.unwrap();
    let kept = Settings {
        discards_changes: false,
        ..settings
    };
    assert_refused(library.change(&entry, &kept), "in this way");
    let clone = library
        .clone_machine(&entry, "New", CloneKind::Linked, false)
        .unwrap();
    assert!(!clone.settings.unwrap().discards_changes);

    let (_, text) = execute(&folder, &["discard-changes", "Old", "off"], "");
    assert!(text.contains("keeps its changes"), "{text}");
    write_disk(&entry.folder, "disk.qcow2", 90_000, 8);
    start(&library, &entry).unwrap().power_off().unwrap();
    assert!(read_disk(&entry.folder, "disk.qcow2") != old[0]);
}

fn templates_only_make_clones() {
    let folder = Folder::new("templates");
    let library = folder.library();
    let entry = with_two_disks(&folder);
    let contents = ["disk.qcow2", "disk2.img"].map(|name| read_disk(&entry.folder, name));
    let mut running = start(&library, &entry).unwrap();
    assert_refused(library.set_template(&entry, true), "in use");
    running.save().unwrap();
    drop(running);
    assert_refused(library.set_template(&entry, true), "saved");
    library.discard_state(&entry).unwrap();
    library.take_snapshot(&entry, "One").unwrap();
    library.set_template(&entry, true).unwrap();

    let settings = || library.find("Old").unwrap().settings.unwrap();
    assert!(settings().template && settings().group.is_none());
    let larger = Settings {
        memory: 128,
        ..settings()
    };
    assert_refused(start(&library, &entry), "template");
    assert_refused(library.change(&entry, &larger), "template");
    assert_refused(library.compact(&entry), "template");
    assert_refused(library.detach(&entry), "template");
    assert_refused(library.remove_second_disk(&entry), "template");
    assert_refused(library.take_snapshot(&entry, "Two"), "template");
    assert_refused(
        library.go_back(&entry, "One", Path::new("unused")),
        "template",
    );
    assert_refused(library.delete_snapshot(&entry, "One"), "template");

    let known = layers(&entry.folder);
    for (name, kind) in [("Linked", CloneKind::Linked), ("Full", CloneKind::Full)] {
        let clone = library.clone_machine(&entry, name, kind, false).unwrap();
        assert!(!clone.settings.clone().unwrap().template);
        for (name, contents) in ["disk.qcow2", "disk2.qcow2"].into_iter().zip(&contents) {
            assert!(read_disk(&clone.folder, name) == *contents);
        }
        start(&library, &clone).unwrap().power_off().unwrap();
    }
    assert_eq!(layers(&entry.folder), known);

    let input = "list\ntemplate Old maybe\nstart Old\ntemplate Old off\nchange Old --memory 128\n";
    let (_, text) = execute(&folder, &[], input);
    for part in [
        "Old: template",
        "Linked: off",
        "on or off",
        "it is a template",
    ] {
        assert!(text.contains(part), "{text}");
    }
    assert_eq!(settings().memory, 128);
    drop(library.claim(&entry).unwrap());
}

/// A folder from somebody else can have links to files of the user.
#[cfg(not(unix))]
fn links_lead_nowhere() {}

#[cfg(unix)]
fn links_lead_nowhere() {
    use std::os::unix::fs::symlink;
    let folder = Folder::new("links");
    let library = folder.library();
    let entry = with_two_disks(&folder);
    let precious = folder.0.join("precious");
    // Large enough for a disk
    let contents = vec![7; 8192];
    fs::write(&precious, &contents).unwrap();
    for name in [
        "log.txt",
        "machine.json.new",
        "run/state.new",
        "disk.qcow2.new",
        "layers.json.new",
        "snapshots.json.new",
        "nvram-1.new",
    ] {
        symlink(&precious, entry.folder.join(name)).unwrap();
    }
    let mut running = start(&library, &entry).unwrap();
    running.save().unwrap();
    drop(running);
    library.discard_state(&entry).unwrap();
    library.take_snapshot(&entry, "One").unwrap();
    library.go_back(&entry, "One", Path::new("unused")).unwrap();
    let settings = library.find("Old").unwrap().settings.unwrap();
    let settings = Settings {
        memory: 128,
        ..settings
    };
    library.change(&entry, &settings).unwrap();
    assert!(fs::read(&precious).unwrap() == contents);
    let log = entry.folder.join("log.txt").symlink_metadata().unwrap();
    assert!(log.is_file());

    let refused_as = |name: &str, part: &str| {
        let path = entry.folder.join(name);
        let away = folder.0.join("away");
        fs::rename(&path, &away).unwrap();
        for target in [&precious, &folder.0.join("missing")] {
            symlink(target, &path).unwrap();
            assert_refused(library.claim(&entry), part);
            fs::remove_file(&path).unwrap();
        }
        assert!(!folder.0.join("missing").exists());
        fs::rename(&away, &path).unwrap();
    };
    refused_as("disk.qcow2", "is a link");
    refused_as("disk2.qcow2", "is a link");
    refused_as("machine.json.lock", "is a link");
    refused_as("run/state.lock", "is a link");
    assert!(fs::read(&precious).unwrap() == contents);
    drop(library.claim(&entry).unwrap());
}

fn commands_use_snapshots() {
    let folder = Folder::new("snapshot-commands");
    let old = with_two_disks(&folder);
    let before = read_disk(&old.folder, "disk.qcow2");
    let input = "snapshot Old \"Before the update\"\nchange Old --memory 128\nsnapshots Old\n";
    let (success, text) = execute(&folder, &[], input);
    assert!(success, "{text}");
    for part in [
        "Before the update: ",
        "the memory was 64 MB then, now 128 MB",
    ] {
        assert!(text.contains(part), "{text}");
    }
    write_disk(&old.folder, "disk.qcow2", 100_000, 9);
    // A clone has the disks, but not the snapshots.
    let input = "clone Old New\ngo-back New \"Before the update\"\n\
                 go-back Old \"before the update\"\ngo-back Old \"Before the update\"\n";
    let (success, text) = execute(&folder, &[], input);
    assert!(!success);
    for part in [
        "there is no snapshot",
        "what it had before is the snapshot \"Before going back to Before the update\"",
        "nothing was different",
    ] {
        assert!(text.contains(part), "{text}");
    }
    assert!(read_disk(&old.folder, "disk.qcow2") == before);
    let new = old.folder.with_file_name("new");
    let changed = read_disk(&new, "disk.qcow2");
    assert!(changed != before);
    // The settings stay, and the machine starts with its layers.
    let input = "delete-snapshot Old \"Before the update\"\n\
                 delete-snapshot Old \"Before going back to Before the update\"\n\
                 snapshots Old\nshow Old\nstart Old\n\
                 power-off Old\n";
    let (success, text) = execute(&folder, &[], input);
    assert!(success, "{text}");
    assert!(text.contains("128 MB"), "{text}");
    assert!(!text.contains("Before"), "{text}");
    assert!(read_disk(&old.folder, "disk.qcow2") == before);
    assert!(read_disk(&new, "disk.qcow2") == changed);
}

fn snapshots_have_memory() {
    let folder = Folder::new("snapshot-memory");
    let entry = with_two_disks(&folder);
    let library = folder.library();
    let state = entry.folder.join("run/state");
    let run = |input: &str| {
        let (success, text) = execute(&folder, &[], input);
        assert!(success, "{input}: {text}");
        text
    };
    // It runs before and after that, and the stand-in counts how often it was saved.
    let text = run("start Old\nsnapshot Old Open\nlist\nsave Old\nsnapshots Old\n");
    for part in ["Old: running", "Open: ", ", memory "] {
        assert!(text.contains(part), "{part}: {text}");
    }
    assert_eq!(fs::read(&state).unwrap(), b"2");
    // So the log is that of the second process.
    assert!(log_of(&entry).contains("--restore"));
    // One that is saved, without starting it
    run("snapshot Old Saved\nstart Old\npower-off Old\n");
    assert!(!state.exists());

    let (success, text) = execute(&folder, &[], "start Old\ngo-back Old Open\nsave Old\n");
    assert!(
        !success && text.contains("save it or switch it off"),
        "{text}"
    );
    let text = run("discard Old\nchange Old --memory 128 --network none\ngo-back Old Open\n");
    assert!(text.contains("is the snapshot"), "{text}");
    assert_eq!(fs::read(&state).unwrap(), b"1");
    let settings = || library.find("Old").unwrap().settings.unwrap();
    assert_eq!(settings().memory, 64);
    assert_eq!(library.condition(&entry), Ok(Condition::Saved));
    run("start Old\npower-off Old\n");

    // Whatever is wrong with the memory, the disks go back.
    run("change Old --memory 256\n");
    write_disk(&entry.folder, "disk.qcow2", 100_000, 9);
    let changed = read_disk(&entry.folder, "disk.qcow2");
    let went = library.go_back(&entry, "Saved", Path::new("/nowhere"));
    let Ok(WentBack::Done {
        kept: Some(kept),
        only_disks: Some(problem),
    }) = went
    else {
        panic!("{went:?}");
    };
    assert!(problem.contains("cannot start"), "{problem}");
    assert_eq!(library.condition(&entry), Ok(Condition::Off));
    assert_eq!(settings().memory, 256);
    assert!(read_disk(&entry.folder, "disk.qcow2") != changed);
    let program = env::current_exe().unwrap();
    library.go_back(&entry, &kept, &program).unwrap();
    assert!(read_disk(&entry.folder, "disk.qcow2") == changed);
    // The snapshot still has it for a program that can use it.
    let went = library.go_back(&entry, "Saved", &program).unwrap();
    let expected = WentBack::Done {
        kept: None,
        only_disks: None,
    };
    assert_eq!(went, expected);
    assert_eq!(fs::read(&state).unwrap(), b"2");
}

/// Whatever becomes of the snapshot
fn machines_go_on_after_snapshots() {
    let folder = Folder::new("snapshot-worker");
    let entry = with_two_disks(&folder);
    let library = folder.library();
    let (worker, reports) = work(&library, &entry);
    let next_start = || {
        let mut reports = std::iter::from_fn(|| reports.recv_timeout(PATIENCE).ok());
        assert!(reports.any(|report| matches!(report, Report::Started(Some(_)))));
    };
    let wait_for = |wanted: MachineState| {
        let mut reports = std::iter::from_fn(|| reports.recv_timeout(PATIENCE).ok());
        assert!(reports.any(|report| matches!(report, Report::State(state) if state == wanted)));
    };
    let problem = || loop {
        match reports.recv_timeout(PATIENCE).unwrap() {
            Report::Problem(problem) => return problem,
            Report::Started(_) | Report::Ended(_) => panic!("it went away"),
            _ => {}
        }
    };
    let take = |name: &str| worker.send(WorkerCommand::Snapshot(name.into()));
    next_start();
    take("One");
    next_start();
    wait_for(MachineState::Running);
    // Refused without ending anything
    take("One");
    assert!(problem().contains("already a snapshot"));
    take(" ");
    assert!(problem().contains("spaces"));
    // One that stands still does so afterwards.
    worker.send(WorkerCommand::Pause);
    wait_for(MachineState::Paused);
    take("Two");
    next_start();
    wait_for(MachineState::Paused);
    worker.send(WorkerCommand::Resume);
    wait_for(MachineState::Running);
    worker.send(WorkerCommand::PowerOff);
    let mut rest = std::iter::from_fn(|| reports.recv_timeout(PATIENCE).ok());
    assert!(rest.any(|report| matches!(report, Report::Ended(None))));
    let snapshots = library.snapshots(&entry).unwrap();
    assert!(snapshots.len() == 2 && snapshots.iter().all(|one| one.has_memory));

    // A text would be cut off without a word.
    let settings = folder.settings("Two", "types slowly");
    let entry = library.create(&settings, 0).unwrap();
    library.add_disk(&entry, Disk::Growing, 1 << 20).unwrap();
    let (worker, reports) = work(&library, &library.with_id(&entry.id).unwrap());
    worker.send(WorkerCommand::Type("long".into(), Layout::Us));
    worker.send(WorkerCommand::Snapshot("One".into()));
    let mut problems = std::iter::from_fn(|| reports.recv_timeout(PATIENCE).ok());
    let is_refused = |report| match report {
        Report::Problem(problem) => problem.contains("typed into the machine"),
        _ => false,
    };
    assert!(problems.any(is_refused));
    worker.send(WorkerCommand::StopTyping);
    worker.send(WorkerCommand::Snapshot("One".into()));
    worker.send(WorkerCommand::PowerOff);
    while !matches!(reports.recv_timeout(PATIENCE).unwrap(), Report::Ended(None)) {}
    assert_eq!(library.snapshots(&entry).unwrap().len(), 1);
}

/// Nothing is heard here: the stand-in has no sound.
fn muted_machines_stay_so() {
    let folder = Folder::new("mute");
    let library = folder.library();
    let work = |name: &str, faults: &str, sound: Sound| {
        let settings = Settings {
            sound,
            ..folder.settings(name, faults)
        };
        let entry = library.create(&settings, 0).unwrap();
        library.add_disk(&entry, Disk::Growing, 1 << 20).unwrap();
        let entry = library.with_id(&entry.id).unwrap();
        let (worker, reports) = work(&library, &entry);
        (entry, worker, reports)
    };
    /// What is said about the sound until one of these
    fn told(reports: &Receiver<Report>, is_last: impl Fn(&Report) -> bool) -> Vec<bool> {
        let mut told = vec![];
        loop {
            let report = reports.recv_timeout(PATIENCE).unwrap();
            if let Report::Muted(muted) = report {
                told.push(muted);
            }
            if is_last(&report) {
                return told;
            }
        }
    }
    let started = |report: &Report| matches!(report, Report::Openness(_));
    let changed = |report: &Report| matches!(report, Report::Muted(_));
    let ended = |report: &Report| matches!(report, Report::Ended(None));

    let (entry, worker, reports) = work("One", "", Sound::Speakers);
    assert_eq!(told(&reports, started), [false]);
    let before = fs::read(entry.folder.join("machine.json")).unwrap();
    worker.send(WorkerCommand::Mute(true));
    assert_eq!(told(&reports, changed), [true]);
    // Another process has it then, which is silent before it goes on.
    worker.send(WorkerCommand::Snapshot("Now".into()));
    assert_eq!(told(&reports, started), [true]);
    // It tells its state before it goes on, so that line can come a moment later.
    wait_until(|| log_of(&entry).contains("goes on\n"));
    let log = log_of(&entry);
    let places = ["muted true\n", "goes on\n"].map(|part| log.find(part));
    assert!(places[0].is_some() && places[0] < places[1], "{log}");
    assert_eq!(fs::read(entry.folder.join("machine.json")).unwrap(), before);
    worker.send(WorkerCommand::Save);
    told(&reports, ended);
    // But not after its end
    let (sender, reports) = mpsc::channel();
    let program = env::current_exe().unwrap();
    let claim = library.claim(&entry).unwrap();
    let report = move |report| _ = sender.send(report);
    let worker = Worker::start(claim, program, None, true, report);
    assert_eq!(told(&reports, started), [false]);
    assert!(!log_of(&entry).contains("muted true"));
    worker.send(WorkerCommand::PowerOff);
    told(&reports, ended);

    // Without speakers, and where opening them failed
    for (name, faults, sound, expected) in [
        ("Two", "", Sound::None, "does not use the speakers"),
        ("Three", "no speakers", Sound::Speakers, "not now"),
    ] {
        let (_, worker, reports) = work(name, faults, sound);
        worker.send(WorkerCommand::Mute(true));
        let is_refused = |report: &Report| match report {
            Report::Problem(problem) => problem.contains(expected),
            _ => false,
        };
        assert!(!told(&reports, is_refused).contains(&true));
        worker.send(WorkerCommand::PowerOff);
        assert!(told(&reports, ended).is_empty());
    }
}

fn snapshots_come_by_themselves() {
    let folder = Folder::new("automatic");
    let entry = with_two_disks(&folder);
    let library = folder.library();
    let run = |arguments: &[&str]| execute(&folder, arguments, "");
    let names = || {
        let snapshots = library.snapshots(&entry).unwrap();
        snapshots
            .into_iter()
            .map(|one| one.name)
            .collect::<Vec<_>>()
    };
    assert_eq!(library.automatic(&entry), Ok(None));
    assert!(!run(&["automatic-snapshots", "Old", "week"]).0);
    assert!(!run(&["automatic-snapshots", "Old", "hour", "0"]).0);
    let (success, text) = run(&["automatic-snapshots", "Old", "start", "2"]);
    assert!(success, "{text}");
    library.take_snapshot(&entry, "Mine").unwrap();
    for _ in 0..3 {
        let (success, text) = execute(&folder, &[], "start Old\npower-off Old\n");
        assert!(success, "{text}");
    }
    assert_eq!(names(), ["Mine", "Automatic 2", "Automatic 3"]);
    assert!(
        library
            .snapshots(&entry)
            .unwrap()
            .iter()
            .all(|one| !one.has_memory)
    );

    // While it runs
    // Two stay, so that one with a wrong time is still there after the next.
    let two = Automatic {
        often: Often::Hour,
        kept: 2,
    };
    library.set_automatic(&entry, None).unwrap();
    let work = |claim| {
        let (sender, reports) = mpsc::channel();
        let report = move |report| _ = sender.send(report);
        let times = Times {
            look: Duration::from_millis(20),
            first: Duration::from_millis(100),
            again: Duration::from_secs(3600),
        };
        let program = env::current_exe().unwrap();
        let worker = Worker::start_with_times(claim, program, None, true, times, report);
        (worker, reports)
    };
    let (worker, reports) = work(library.claim(&entry).unwrap());
    let next = |wanted: &dyn Fn(&Report) -> bool| {
        let mut reports = std::iter::from_fn(|| reports.recv_timeout(PATIENCE).ok());
        assert!(reports.any(|report| wanted(&report)));
    };
    let is_start = |report: &Report| matches!(report, Report::Started(Some(_)));
    next(&is_start);
    // The last one was a moment ago, so nothing is due yet.
    library.set_automatic(&entry, Some(two)).unwrap();
    thread::sleep(Duration::from_millis(400));
    assert_eq!(names().len(), 3);
    let list = entry.folder.join("snapshots.json");
    let set_times = |time: u64| {
        let old = fs::read_to_string(&list).unwrap();
        let mut json: serde_json::Value = serde_json::from_str(&old).unwrap();
        for snapshot in json["snapshots"].as_array_mut().unwrap() {
            snapshot["time"] = time.into();
        }
        // At once, because the machine reads it all the time
        let new = list.with_extension("new");
        fs::write(&new, json.to_string()).unwrap();
        fs::rename(new, &list).unwrap();
    };
    // As if hours had passed, and as if the clock had been wrong and was set back
    for (time, wanted) in [
        (1_000_000, ["Mine", "Automatic 3", "Automatic 4"]),
        (10_000_000_000, ["Mine", "Automatic 4", "Automatic 5"]),
    ] {
        set_times(time);
        next(&|report| matches!(report, Report::TakingSnapshot));
        next(&is_start);
        next(&|report| matches!(report, Report::State(MachineState::Running)));
        assert_eq!(names(), wanted);
        assert!(library.snapshots(&entry).unwrap()[2].has_memory);
        // It goes on, and only once for each hour.
        thread::sleep(Duration::from_millis(400));
        assert_eq!(names(), wanted);
    }
    worker.send(WorkerCommand::PowerOff);
    next(&|report| matches!(report, Report::Ended(None)));
    // What nobody may see again is not even in the trash.
    assert_eq!(library.trash(), Ok(vec![]));
}

/// Whatever the process does, nobody waits for it for long.
fn every_process_can_be_ended() {
    let folder = Folder::new("deaf");
    let library = folder.library();
    let short = Duration::from_millis(500);
    for (name, faults, problem) in [
        ("One", "never reads", "does not answer"),
        ("Two", "never reads, talks without end", "does not answer"),
        ("Three", "refuses everything", "never"),
    ] {
        let entry = library.create(&folder.settings(name, faults), 0).unwrap();
        let mut running = start(&library, &entry).unwrap();
        running.limit_patience(short);
        let start_time = Instant::now();
        let mut move_much = || {
            let inputs = (0..1000).map(|x| Input::MovePointer { x, y: 0 });
            inputs
                .filter_map(|input| running.send_input(input).err())
                .count()
        };
        let mut problems = move_much();
        if faults.contains("never reads") {
            // Until nothing has room any more on the way. Then nobody hears it again.
            wait_until(|| {
                let new = move_much();
                problems += new;
                problems != 0 && new == 0
            });
            // Longer than what has room on the way
            let text = "x".repeat(MAX_LINE * 40);
            assert_refused(running.send_serial(&text), problem);
        }
        assert_refused(running.pause(), problem);
        assert_refused(running.save(), problem);
        running.power_off().unwrap();
        let passed = start_time.elapsed();
        assert!(passed < Duration::from_secs(20), "{faults}: {passed:?}");
        // The process is gone, too.
        drop(running);
        assert_eq!(library.condition(&entry), Ok(Condition::Off), "{faults}");
        library.claim(&entry).unwrap();
    }
}

/// As if the guest had taken over the process
fn floods_have_to_wait() {
    let folder = Folder::new("floods");
    let library = folder.library();
    let settings = folder.settings("Test", "talks without end");
    let entry = library.create(&settings, 0).unwrap();
    let mut running = start(&library, &entry).unwrap();
    let sent = || {
        let count = fs::read_to_string(entry.folder.join("sent")).unwrap_or_default();
        // It can be empty for a moment.
        count.parse::<usize>().unwrap_or(0) * MAX_LINE
    };
    // Nobody reads, so the machine stands still after a while.
    let mut last = 0;
    wait_until(|| {
        thread::sleep(Duration::from_secs(1));
        let now = sent();
        now > 0 && now == mem::replace(&mut last, now)
    });
    assert!((8 << 20..=20 << 20).contains(&last), "{last}");
    // It goes on as soon as somebody reads, and does what it is told.
    running.pause().unwrap();
    let events = running.events().unwrap();
    let space = |event: &Event| match event {
        Event::Serial { text, .. } => text.len(),
        _ => 0,
    };
    let space: usize = events.iter().map(space).sum();
    assert!((1 << 20..=17 << 20).contains(&space), "{space}");
    wait_until(|| sent() > last);
    running.power_off().unwrap();
    let log = entry.folder.join("log.txt").metadata().unwrap().len();
    assert!((1 << 20..=16 << 20).contains(&log), "{log}");
}

fn failures_are_reported() {
    let folder = Folder::new("failures");
    let library = folder.library();
    let machine = |fault: &str| library.create(&folder.settings(fault, fault), 0).unwrap();
    assert_refused(
        start(&library, &machine("cannot start")),
        "the stand-in cannot start",
    );
    assert_refused(start(&library, &machine("other protocol")), "protocol 99");
    let entry = machine("nothing");
    let claim = library.claim(&entry).unwrap();
    assert_refused(
        Running::start(claim, Path::new("/nowhere"), None),
        "cannot start",
    );
    // Nothing keeps it after that. The process that could not become the program
    // may need a moment to end, and has the lock until then.
    let start_of_wait = Instant::now();
    while library.condition(&entry) != Ok(Condition::Off) {
        assert!(start_of_wait.elapsed() < PATIENCE, "it is still in use");
        thread::sleep(Duration::from_millis(5));
    }

    let mut running = start(&library, &machine("cannot save")).unwrap();
    assert_refused(running.save(), "the stand-in cannot save");
    // It goes on, so that the user can make room and try again.
    assert_eq!(running.state(), MachineState::Running);
    running.power_off().unwrap();

    let entry = machine("dies while saving");
    let mut running = start(&library, &entry).unwrap();
    assert_refused(running.save(), "log.txt");
    assert_eq!(running.state(), MachineState::Failed);
    running.power_off().unwrap();
    drop(running);
    assert_eq!(library.condition(&entry), Ok(Condition::Off));

    let mut running = start(&library, &machine("powers off")).unwrap();
    wait_until(|| {
        running.events().unwrap();
        running.state() == MachineState::Off
    });
    running.power_off().unwrap();
}

/// The command line with a library in `folder`
fn command(folder: &Folder, arguments: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_vblub-manager"));
    command.arg("--folder").arg(folder.0.join("library"));
    command.arg("--program").arg(env::current_exe().unwrap());
    command.args(arguments).current_dir(&folder.0);
    // The tests never touch the settings of whoever runs them.
    let home = folder.0.join("home");
    for name in ["HOME", "LOCALAPPDATA", "XDG_DATA_HOME"] {
        command.env(name, &home);
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

fn execute(folder: &Folder, arguments: &[&str], input: &str) -> (bool, String) {
    let mut process = command(folder, arguments).spawn().unwrap();
    // Fails if the program does not need its input and ended already.
    _ = process.stdin.take().unwrap().write_all(input.as_bytes());
    let Output {
        status,
        stdout,
        stderr,
    } = process.wait_with_output().unwrap();
    let text = String::from_utf8(stdout).unwrap() + std::str::from_utf8(&stderr).unwrap();
    (status.success(), text)
}

/// The advice names what this program has.
fn commands_say_how_to_try_without_the_sandbox() {
    let folder = Folder::new("no-card");
    fs::write(folder.0.join("rom"), "finds no card").unwrap();
    let create = ["create", "A", "--firmware", "rom", "--no-disk"];
    assert!(execute(&folder, &create, "").0);
    fs::write(folder.0.join("silent"), "is not heard").unwrap();
    let create = ["create", "B", "--firmware", "silent", "--no-disk"];
    assert!(execute(&folder, &create, "").0);
    let advice = "try it with `vblub-manager sandbox off`";
    for is_locked_in in [true, false] {
        if !is_locked_in {
            assert!(execute(&folder, &["sandbox", "off"], "").0);
        }
        let (_, text) = execute(&folder, &["start", "a"], "power-off a\n");
        assert!(text.contains(&format!("A: {}\n", graphics::SLOW)), "{text}");
        assert_eq!(text.contains(advice), is_locked_in, "{text}");
        assert!(!text.contains("--no-sandbox"), "{text}");

        let (_, text) = execute(&folder, &["start", "b"], "power-off b\n");
        let expected = match is_locked_in {
            true => format!(
                "B: the guest is not heard: no reason. If this began with an update of your \
                 system, {advice}\n"
            ),
            false => "B: the guest is not heard: no reason\n".into(),
        };
        assert!(text.contains(&expected), "{text}");
    }
}

fn machines_do_not_control_the_terminal() {
    let folder = Folder::new("terminal");
    fs::write(folder.0.join("rom"), "controls the terminal").unwrap();
    let create = ["create", "A", "--firmware", "rom", "--no-disk"];
    assert!(execute(&folder, &create, "").0);
    let (_, text) = execute(&folder, &[], "start a\nsave a\nserial a\npower-off a\n");
    for (count, part) in [
        // The second line is clearly a part of the message.
        (1, "A: ?]0;title??[2J?2Jbad?good\n  other: ?fine\n"),
        // The answer to `save`
        (1, "\n?]0;title??[2J?2Jbad?good\n  other: ?fine\n"),
    ] {
        assert_eq!(text.matches(part).count(), count, "{part:?} in {text:?}");
    }
    let is_bad = |c: char| (c.is_control() && c != '\n') || c == '\u{202e}';
    assert!(!text.contains(is_bad), "{text:?}");
}

fn groups_start_in_order() {
    let folder = Folder::new("groups");
    fs::write(folder.0.join("rom"), "").unwrap();
    fs::write(folder.0.join("bad"), "cannot start").unwrap();
    let run = |arguments: &[&str], input: &str| {
        let (success, text) = execute(&folder, arguments, input);
        assert!(success, "{arguments:?}: {text}");
        text
    };
    let refused = |arguments: &[&str], part: &str| {
        let (success, text) = execute(&folder, arguments, "");
        assert!(!success && text.contains(part), "{arguments:?}: {text}");
    };
    for (name, place, head_start) in [("A", "2", "0"), ("B", "1", "1"), ("C", "3", "0")] {
        run(
            &[
                "create",
                name,
                "--firmware",
                "rom",
                "--no-disk",
                "--group",
                "Daily use",
                "--place",
                place,
                "--head-start",
                head_start,
            ],
            "",
        );
    }
    run(&["create", "Alone", "--firmware", "rom", "--no-disk"], "");
    refused(&["change", "alone", "--place", "2"], "--group before");
    refused(&["change", "a", "--place", "0"], "1 to 99");
    refused(&["change", "a", "--head-start", "long"], "a number");
    refused(&["start-group", "Nobody"], "no group");
    let shown = run(&["show", "b"], "");
    assert!(
        shown.contains("Daily use, place 1, head start 1 seconds"),
        "{shown}"
    );

    // One runs already, one is paused.
    let start = Instant::now();
    let input = "start c\nstart b\npause b\nstart-group \"daily USE\"\nlist\n\
                 save-group \"Daily use\"\nlist\n";
    let text = run(&[], input);
    assert!(start.elapsed() >= Duration::from_secs(1));
    let started = text.find("B: running").unwrap()..text.find("A: running").unwrap();
    assert!(!started.is_empty(), "{text}");
    for part in [
        "C: running",
        "Alone: off",
        "A: saved",
        "B: saved",
        "C: saved",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
    // The first failure ends it.
    run(&["discard", "b"], "");
    run(&["change", "b", "--firmware", "bad"], "");
    refused(
        &["start-group", "Daily use"],
        "B: the stand-in cannot start",
    );
    assert!(run(&["list"], "").contains("A: saved"));
    run(&["change", "b", "--no-group"], "");
    let text = run(&["start-group", "daily use"], "list\n");
    assert!(
        text.contains("B: off") && text.contains("A: running"),
        "{text}"
    );
}

fn commands_control_machines() {
    let folder = Folder::new("commands");
    // Whoever only reads the help gets no folders for it.
    for words in ["help", "create --help", "delete -h", "start one --help"] {
        let words: Vec<_> = words.split(' ').collect();
        let (success, text) = execute(&folder, &words, "");
        assert!(success && text.starts_with("Usage"), "{words:?}: {text}");
    }
    let version = concat!("vblub-manager ", env!("CARGO_PKG_VERSION"), "\n");
    assert_eq!(execute(&folder, &["--version"], ""), (true, version.into()));
    assert!(!folder.0.join("library").exists() && !folder.0.join("home").exists());
    fs::write(folder.0.join("rom"), "").unwrap();
    fs::write(folder.0.join("off"), "powers off").unwrap();
    let run = |arguments: &[&str], input: &str| {
        let (success, text) = execute(&folder, arguments, input);
        assert!(success, "{arguments:?}: {text}");
        text
    };
    let refused = |arguments: &[&str], part: &str| {
        let (success, text) = execute(&folder, arguments, "");
        assert!(!success && text.contains(part), "{arguments:?}: {text}");
    };
    run(
        &["create", "My Mac", "--firmware", "rom", "--boot-args", "-v"],
        "",
    );
    refused(&["create", "Other"], "--firmware is missing");
    refused(
        &["create", "Other", "--firmware", "nowhere"],
        "cannot read nowhere",
    );
    refused(&["create", "Other", "--speed", "3"], "no option --speed");
    refused(
        &["create", "Other", "--firmware", "rom", "--disk-size", "0"],
        "1 to 2048",
    );
    if cfg!(unix) {
        // Nobody has so much space where tests run, or it is no warning.
        let (large, free) = ("2048", folder.library().free_space().unwrap());
        let create = ["create", "Large", "--firmware", "rom", "--disk-size", large];
        let (success, text) = execute(&folder, &create, "");
        assert!(success, "{text}");
        assert_eq!(text.contains("GB are free where"), free < 2048 << 30);
        run(&["delete", "large"], "");
    }
    refused(&["change", "my mac", "--memory", "9999"], "1 to 2048");
    refused(
        &["change", "my mac", "--network", "all"],
        "isolated, nat, host, between or none",
    );
    refused(
        &["change", "my mac", "--mac", "01:02:03:04:05:06"],
        "address",
    );
    refused(&["change", "my mac", "--sound", "loud"], "none or speakers");
    refused(
        &["change", "my mac", "--controller", "wheel"],
        "keys or gamepad",
    );
    #[cfg(target_os = "macos")]
    refused(
        &["change", "my mac", "--real-disk", "disk99999"],
        "there is no disk disk99999",
    );
    refused(
        &["create", "Other", "--real-disk", "disk99999"],
        "no option --real-disk",
    );
    refused(
        &["change", "my mac", "--priority", "high"],
        "normal, low or lowest",
    );
    refused(&["change", "my mac", "--processor", "7410"], "7455 or 7400");
    refused(&["change", "my mac", "--forward", "80"], "8080:80");
    refused(
        &["change", "my mac", "--forward", "8080:80"],
        "need the network nat",
    );
    let shown = run(&["show", "my mac"], "");
    let usual = "quality:    full\naddresses:  automatic\nreaches:    none\n";
    assert!(shown.contains(usual), "{shown}");
    refused(&["change", "my mac", "--reach", "80"], "network host");
    refused(&["change", "my mac", "--quality", "bad"], "bad-wifi");
    refused(&["change", "my mac", "--router", "10.1.2.1"], "--address");
    refused(&["change", "my mac", "--address", "8.8.8.8"], "private");
    let host = [
        "change",
        "my mac",
        "--network",
        "host",
        "--reach",
        "8080:80",
    ];
    assert!(run(&host, "").contains("often ask for no password"));
    // Only for new ones
    let own = "--quality modem --address 10.1.2.3 --router 10.1.2.4 --name-server 10.1.2.5";
    let own: Vec<_> = ["change", "my mac"]
        .into_iter()
        .chain(own.split(' '))
        .collect();
    assert_eq!(run(&own, ""), "");
    let shown = run(&["show", "my mac"], "");
    let lines = "network:    host\nquality:    modem\naddresses:  10.1.2.3, router 10.1.2.4, \
                 name server 10.1.2.5\nreaches:    8080:80\n";
    assert!(shown.contains(lines), "{shown}");
    let usual = [
        "change",
        "my mac",
        "--quality",
        "full",
        "--no-address",
        "--no-reach",
    ];
    run(&usual, "");
    let nat = ["change", "my mac", "--network", "nat"];
    run(&[&nat[..], &["--forward", "8080:80"]].concat(), "");
    run(&["change", "my mac", "--forward", "2222:22"], "");
    let shown = run(&["show", "my mac"], "");
    assert!(shown.contains("forwards:   8080:80 2222:22\n"), "{shown}");
    let wrong = ["change", "my mac", "--open-to", "8.8.8.0/24"];
    refused(&wrong, "not a range of private addresses");
    run(&["home-network", "on"], "");
    let open = ["change", "my mac", "--open-to", "10.1.2.0/24"];
    assert!(run(&open, "").contains("Every device in this network"));
    assert!(run(&["show", "my mac"], "").contains("open to:    10.1.2.0/24\n"));
    // Only for those who switch it on
    assert_eq!(run(&["change", "my mac", "--memory", "128"], ""), "");
    refused(
        &["change", "my mac", "--no-forwards"],
        "nothing can be open",
    );
    run(&["clone", "my mac", "Twin", "--full"], "");
    let shown = run(&["show", "Twin"], "");
    assert!(
        shown.contains("forwards:   none\nopen to:    none\nshare:      -\n"),
        "{shown}"
    );
    run(&["change", "my mac", "--not-open"], "");
    run(&["delete", "Twin"], "");
    refused(
        &["change", "my mac", "--network-name", "Office"],
        "--network between",
    );
    run(
        &["change", "my mac", "--no-forwards", "--network", "between"],
        "",
    );
    let shown = run(&["show", "my mac"], "");
    assert!(
        shown.contains("between \"Machines\", 10.0.3.1\n"),
        "{shown}"
    );
    run(
        &[
            "change",
            "my mac",
            "--network-name",
            "Office",
            "--network-number",
            "9",
        ],
        "",
    );
    let shown = run(&["show", "my mac"], "");
    assert!(shown.contains("between \"Office\", 10.0.3.9\n"), "{shown}");
    refused(&["change", "my mac", "--network-number", "0"], "1 to 250");
    refused(&["change", "my mac", "--network-number", "251"], "1 to 250");
    refused(&["pause", "my mac"], "does not run");
    refused(&["list", "all"], "\"all\"");
    refused(&["fly"], "unknown command");
    run(
        &[
            "change",
            "my mac",
            "--memory",
            "256",
            "--no-boot-args",
            "--no-forwards",
            "--network",
            "none",
            "--mac",
            "02:12:34:56:78:9a",
            "--sound",
            "speakers",
            "--controller",
            "keys",
            "--processor",
            "7400",
            "--priority",
            "low",
            "--dvd",
            "rom",
        ],
        "",
    );
    let shown = run(&["show", "MY MAC"], "");
    // The complete path, although only its end was given
    let rom = folder.0.join("rom");
    let dvd = format!("dvd:        {}", rom.display());
    for part in [
        "256 MB",
        "boot-args:  -",
        "state:      off",
        "network:    none",
        "sound:      speakers",
        "controller: keys",
        "processor:  7400",
        "priority:   low",
        "02:12:34:56:78:9a",
        &dvd,
    ] {
        assert!(shown.contains(part), "{shown}");
    }

    let text = run(
        &[],
        "start \"my mac\"\nlist\npause \"my mac\"\nlist\ncontinue my-mac\nreset my-mac\nlist\nsave my-mac\nlist\n",
    );
    let usage = "My Mac: running, processor 35 %, disks 1.2 MB/s, network 1 KB/s, speed 80 %";
    for part in [
        "My Mac: running\n",
        "My Mac: paused\n",
        "My Mac: saved\n",
        usage,
    ] {
        assert!(text.contains(part), "{text}");
    }
    let picture = folder.0.join("picture.ppm");
    let commands = format!(
        "start my-mac\npause-all\nlist\npause-all\ncontinue-all\nlist\npicture my-mac \"{}\"\n",
        picture.display()
    );
    let text = run(&[], &commands);
    assert!(text.contains("My Mac: paused\n"), "{text}");
    assert!(text.contains("My Mac: running\n"), "{text}");
    assert!(fs::read(&picture).unwrap().starts_with(b"P6\n2 2\n"));
    let (success, text) = execute(&folder, &[], &commands);
    assert!(!success && text.contains("is there already"), "{text}");
    let commands = "start my-mac\nserial my-mac \"boot cd\"\nserial my-mac \u{20ac}\npause my-mac\nserial my-mac\nserial my-mac x\n";
    let (success, text) = execute(&folder, &[], commands);
    assert!(!success && text.contains("boot cd"), "{text}");
    assert!(text.contains("no character \u{20ac}"), "{text}");
    assert!(text.contains("does not run"), "{text}");
    fs::write(folder.0.join("text"), "\"\n").unwrap();
    let file = folder.0.join("text");
    let commands = format!(
        "start my-mac\ntype my-mac \"Ay\"\ntype my-mac y --german\ntype my-mac --file \"{}\"\nserial my-mac\nstop-typing my-mac\n",
        file.display()
    );
    let text = run(&[], &commands);
    for part in [
        "[[2, 4], [0, 28]]",
        "[[0, 29]]",
        "[[2, 52], [0, 40]]",
        "My Mac: the text was typed",
        "My Mac: typing stopped with 2 keys left",
    ] {
        assert!(text.contains(part), "{part} {text}");
    }
    let commands = "start my-mac\ntype my-mac \u{2192}\ntype my-mac a --french\n";
    let (success, text) = execute(&folder, &[], commands);
    assert!(
        !success && text.contains("no keys for '\u{2192}'"),
        "{text}"
    );
    assert!(text.contains("no option --french"), "{text}");
    refused(&["type", "my-mac", "a"], "does not run");
    let text = run(&[], "start my-mac\nshut-down my-mac\nserial my-mac\nlist\n");
    // It is released again, and only the system can switch the machine off.
    for part in ["button true\n", "button false\n", "My Mac: running"] {
        assert!(text.contains(part), "{part} {text}");
    }
    refused(&["shut-down", "my-mac"], "does not run");
    // The end of the input saves the machine.
    run(&["start", "my-mac"], "list\n");
    assert!(run(&["list"], "").contains("My Mac: saved"));
    let text = run(&["discard", "my-mac"], "");
    assert!(text.contains("moved to"), "{text}");
    let text = run(&["start", "my-mac"], "power-off my-mac\n");
    assert!(text.contains("ok"), "{text}");
    assert!(run(&["list"], "").contains("My Mac: off"));
    run(&["change", "my-mac", "--firmware", "off"], "");
    let text = run(&["start", "my-mac"], "");
    assert!(run(&["list"], "").contains("My Mac: off"), "{text}");
    let (success, text) = execute(&folder, &[], "start nobody\nlist\n");
    assert!(
        !success && text.contains("no machine") && text.contains("My Mac"),
        "{text}"
    );
    let text = run(&["compact", "my-mac"], "");
    assert!(text.contains("1 MB, before 1 MB"), "{text}");
    // Nothing has erased the disk yet, so nobody knows what is empty.
    let text = run(&["check-disk", "my-mac"], "");
    let says = |part| text.contains(part);
    // The size counts like the one that it was made with.
    assert!(says("Cannot say whether") && says("\n20 GB, "), "{text}");
    let (success, text) = execute(&folder, &["shrink-disk", "my-mac"], "");
    assert!(!success && text.contains("nothing was changed"), "{text}");
    let (success, text) = execute(&folder, &["check-disk", "my-mac", "--second"], "");
    assert!(
        !success && text.contains("does not have this disk"),
        "{text}"
    );
    run(&["delete", "my-mac"], "");
    assert_eq!(run(&["list"], ""), "");
}

fn killed_command_line_saves_machines() {
    let folder = Folder::new("killed");
    let library = folder.library();
    let entry = folder.machine("");
    let mut manager = command(&folder, &["start", "test"]).spawn().unwrap();
    // Asked for, so that the machine certainly runs
    let mut input = manager.stdin.take().unwrap();
    input.write_all(b"list\n").unwrap();
    let mut output = manager.stdout.take().unwrap();
    let mut text = [0; 14];
    output.read_exact(&mut text).unwrap();
    assert_eq!(&text, b"Test: running\n");
    manager.kill().unwrap();
    manager.wait().unwrap();
    wait_until(|| library.condition(&entry) == Ok(Condition::Saved));
    let mut running = start(&library, &entry).unwrap();
    running.save().unwrap();
    assert_eq!(
        fs::read_to_string(entry.folder.join("run/state")).unwrap(),
        "2"
    );
}
