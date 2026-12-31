//! Gives USB devices of this computer to a machine, and takes them back. What only the
//! system can do is behind [`UsbComputer`]. All of it runs on other threads, because
//! disks can take long to be ejected, and people to type their password.
//!
//! Whatever goes wrong, the device goes back: nobody keeps it who does not have the
//! machine, too.

#[cfg(not(target_os = "linux"))]
use super::{NOT_HERE, system};
use super::{UsbDevice, UsbDevices, UsbNews, UsbState};
use crate::{
    Library, Running,
    library::{self, Condition, condition_of},
    quoted_name, quoted_names,
    real_disks::Wake,
};
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};
use vblub_control::{files, usb::Speed};

/// So many devices fit into a machine.
const PORTS: usize = 2;
/// The devices that a machine has, in its folder. It only counts while somebody uses
/// the machine.
const RECORD: &str = "usb.json";
/// More than any record needs
const MAX_RECORD: u64 = 1 << 16;
/// How long the end of a machine waits for its devices. They go back later, too, but
/// then nobody is told.
const PATIENCE: Duration = Duration::from_secs(40);

/// What a machine needs from this computer for USB devices. Tests make one up.
#[doc(hidden)]
pub trait UsbComputer: Send + Sync + fmt::Debug {
    /// Why nothing of this works here at all, if so
    fn check(&self) -> Result<(), String>;
    fn list(&self, library: &Library) -> Result<UsbDevices, String>;
    /// Stops using the disk that is mounted there. Never forces it: if a program still
    /// uses the disk, this fails.
    fn eject(&self, place: &str) -> Result<(), String>;
    /// Uses the disks of the device again that were ejected, because no machine gets
    /// it. macOS does not do that by itself.
    fn mount_again(&self, device: &UsbDevice) -> Result<(), String>;
    /// Asks the person for a password and takes the device away from this computer.
    /// Ends soon if it is cancelled meanwhile.
    fn take(
        &self,
        device: &UsbDevice,
        machine: &str,
        cancel: &Cancel,
    ) -> Result<TakenUsb, UsbFailure>;
}

#[doc(hidden)]
#[derive(Debug)]
pub struct TakenUsb {
    /// The machine's end of the way to the device
    pub way: File,
    pub speed: Speed,
    pub held: Box<dyn HeldUsb>,
}

/// A device that this computer does not use. Dropping it gives it back, too.
#[doc(hidden)]
pub trait HeldUsb: Send + fmt::Debug {
    /// Returns the device as soon as this computer has it again, perhaps with another
    /// number, or None if it is not plugged in any more. An error means that nobody
    /// knows.
    fn give_back(self: Box<Self>) -> Result<Option<UsbDevice>, String>;
}

#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsbFailure {
    pub why: String,
    /// Whether this computer has the device
    pub is_here: bool,
    /// Whether somebody closed the window for the password
    pub is_declined: bool,
}

/// Says whether somebody does not want it any more. All clones are the same.
#[doc(hidden)]
#[derive(Clone, Debug, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    pub(super) fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

#[cfg(target_os = "linux")]
pub(crate) type ThisUsbComputer = super::linux::Linux<super::linux::ThisHost>;

#[cfg(not(target_os = "linux"))]
#[derive(Debug)]
pub(crate) struct ThisUsbComputer;

#[cfg(not(target_os = "linux"))]
impl ThisUsbComputer {
    pub fn new() -> Self {
        Self
    }
}

#[cfg(not(target_os = "linux"))]
impl UsbComputer for ThisUsbComputer {
    fn check(&self) -> Result<(), String> {
        Err(NOT_HERE.into())
    }

    fn list(&self, library: &Library) -> Result<UsbDevices, String> {
        system::list(library)
    }

    fn eject(&self, _: &str) -> Result<(), String> {
        Err(NOT_HERE.into())
    }

    fn mount_again(&self, _: &UsbDevice) -> Result<(), String> {
        Err(NOT_HERE.into())
    }

    fn take(&self, _: &UsbDevice, _: &str, _: &Cancel) -> Result<TakenUsb, UsbFailure> {
        Err(UsbFailure {
            why: NOT_HERE.into(),
            is_here: true,
            is_declined: false,
        })
    }
}

/// A device in [`RECORD`]
#[derive(Clone, Serialize, Deserialize)]
struct Recorded {
    plugged_in: u64,
    name: String,
    vendor: u16,
    product: u16,
    location: u32,
    #[serde(default)]
    socket: Option<String>,
    keeps_files: bool,
}

impl Recorded {
    fn new(device: &UsbDevice) -> Self {
        Self {
            plugged_in: device.plugged_in,
            name: device.name.clone(),
            vendor: device.vendor,
            product: device.product,
            location: device.location,
            socket: device.socket.clone(),
            keeps_files: device.keeps_files,
        }
    }

    fn device(self, machine: &str) -> UsbDevice {
        UsbDevice {
            plugged_in: self.plugged_in,
            name: self.name,
            vendor: self.vendor,
            product: self.product,
            // Its place says which one it is, as long as a machine has it.
            serial: None,
            location: self.location,
            socket: self.socket,
            mounted: vec![],
            keeps_files: self.keeps_files,
            is_empty: false,
            // Only the question before the giving needs it.
            proof: None,
            machine: Some(machine.into()),
        }
    }
}

fn read_record(folder: &Path) -> Result<Vec<Recorded>, String> {
    let path = folder.join(RECORD);
    if path.symlink_metadata().is_err() {
        return Ok(vec![]);
    }
    let data = files::read_plain(&path, MAX_RECORD).map_err(library::cannot("read", &path))?;
    serde_json::from_slice(&data).map_err(|error| format!("{} is damaged: {error}", path.display()))
}

fn write_record(folder: &Path, devices: &[Recorded]) -> Result<(), String> {
    let path = folder.join(RECORD);
    if devices.is_empty() {
        return match fs::remove_file(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                Err(library::cannot("remove", &path)(error))
            }
            _ => Ok(()),
        };
    }
    let data = serde_json::to_vec(devices).map_err(|error| error.to_string())?;
    files::replace(&library::text(&path)?, |file| file.write_all(&data))
}

/// Notes for each device which machine has it, also if another vBlub runs that. The
/// system may not name such a device any more, or call it strange. The library must be
/// locked.
pub(super) fn name_machines(
    library: &Library,
    mut devices: UsbDevices,
) -> Result<UsbDevices, String> {
    for entry in library.list()? {
        // That of a machine that nobody uses is an old one.
        let is_there = !entry.is_link() && files::is_there(&entry.folder.join(RECORD));
        if !is_there || condition_of(&entry) != Condition::InUse {
            continue;
        }
        for given in read_record(&entry.folder)? {
            let given = given.device(&entry.id);
            // Not by the name, which two devices can have
            devices
                .refused
                .retain(|one| one.location != Some(given.location));
            match devices.offered.iter_mut().find(|one| one.is_still(&given)) {
                Some(device) => device.machine = given.machine,
                None => devices.offered.push(given),
            }
        }
    }
    Ok(devices)
}

/// How far a new thread has come with a device
enum Step {
    /// It is the right one, and nobody else gets it.
    Found(UsbDevice),
    AsksPassword,
    /// Before anything happened to a device
    Refused(String),
    Taken(TakenUsb),
    /// No machine gets it, and whether its disks are where they were
    NotTaken(UsbFailure, Result<(), String>),
}

type Back = Result<Option<UsbDevice>, String>;

#[derive(Debug)]
enum Stage {
    Taking(Receiver<Step>),
    InMachine(Box<dyn HeldUsb>),
    Returning(Receiver<Back>, Reason),
    Over,
}

#[derive(Debug)]
enum Reason {
    /// Somebody wants it back, or the machine has ended.
    Wanted,
    /// The machine has lost it.
    Lost,
    /// The machine did not take it, and why
    NotTaken(String),
}

impl fmt::Debug for Step {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Step")
    }
}

#[derive(Debug)]
struct Given {
    /// For the process of the machine
    number: u32,
    plugged_in: u64,
    /// None until it was found
    device: Option<UsbDevice>,
    stage: Stage,
    cancel: Cancel,
}

/// What happened to devices of a machine
#[derive(Debug)]
pub(crate) enum UsbReport {
    News(UsbNews),
    /// The machine does not get a device, and nothing happened to it, for this reason.
    Refused(String),
    /// Something else that people should know
    Problem(String),
}

/// All devices of this computer that a machine has
#[derive(Debug)]
pub(crate) struct UsbGuard {
    computer: Arc<dyn UsbComputer>,
    library: PathBuf,
    /// The folder of the machine
    folder: PathBuf,
    name: String,
    wake: Wake,
    given: Vec<Given>,
    reports: Vec<UsbReport>,
    next_number: u32,
}

impl Drop for UsbGuard {
    fn drop(&mut self) {
        // Those that it has go back by themselves.
        self.given.iter().for_each(|given| given.cancel.cancel());
    }
}

/// What the thread of a new device needs
struct Taker {
    computer: Arc<dyn UsbComputer>,
    library: PathBuf,
    folder: PathBuf,
    name: String,
    plugged_in: u64,
    ejects: Vec<String>,
    is_empty: bool,
    cancel: Cancel,
    steps: Sender<Step>,
    wake: Wake,
}

impl Taker {
    fn tell(&self, step: Step) {
        // If nobody listens, a device in it goes back.
        _ = self.steps.send(step);
        self.wake.call();
    }

    fn run(self) {
        let device = match self.find() {
            Ok(device) => device,
            Err(problem) => return self.tell(Step::Refused(problem)),
        };
        self.tell(Step::Found(device.clone()));
        let mut has_ejected = false;
        self.tell(match self.take(&device, &mut has_ejected) {
            Ok(taken) => Step::Taken(taken),
            Err(failure) => {
                let is_needed = has_ejected && failure.is_here;
                let mounted = is_needed.then(|| self.computer.mount_again(&device));
                Step::NotTaken(failure, mounted.unwrap_or(Ok(())))
            }
        });
    }

    /// Looks for the device, and whether everything is as the person has seen it.
    fn find(&self) -> Result<UsbDevice, String> {
        let library = Library::open_existing(&self.library)?;
        let devices = self.computer.list(&library)?;
        // So that no other machine gets it at the same time
        let _lock = library.lock()?;
        let devices = name_machines(&library, devices)?;
        let mut offered = devices.offered.into_iter();
        let mut device = offered
            .find(|device| device.plugged_in == self.plugged_in)
            .ok_or("the USB device is not there any more, or no machine may get it")?;
        if device.machine.is_some() {
            return Err(format!(
                "a machine has {} already",
                quoted_name(&device.name)
            ));
        }
        self.check_places(&device)?;
        let medium = self.check_medium(&device);
        medium.map_err(|why| format!("{}: {why}", quoted_name(&device.name)))?;
        let mut recorded = read_record(&self.folder)?;
        recorded.push(Recorded::new(&device));
        write_record(&self.folder, &recorded)?;
        let id = self.folder.file_name().and_then(|name| name.to_str());
        device.machine = id.map(Into::into);
        Ok(device)
    }

    fn check_places(&self, device: &UsbDevice) -> Result<(), String> {
        let mut places = device.mounted.iter();
        match places.find(|place| !self.ejects.contains(place)) {
            Some(place) => Err(format!(
                "this computer has opened {} only now, at {}, so nothing happened to it. \
                 Press the switch again, and vBlub closes that first",
                quoted_name(&device.name),
                quoted_name(place)
            )),
            None => Ok(()),
        }
    }

    /// The question said something else if the medium has come or gone since then.
    fn check_medium(&self, device: &UsbDevice) -> Result<(), String> {
        match (self.is_empty, device.is_empty) {
            (false, true) => Err(
                "it is empty now, as a stick is after ejecting. Pull it out, put \
                                  it in again, and try it once more"
                    .into(),
            ),
            (true, false) => Err(
                "it is not empty any more: somebody has put something into it. \
                                  Press the switch again if the machine shall get that, too"
                    .into(),
            ),
            _ => Ok(()),
        }
    }

    fn take(&self, device: &UsbDevice, has_ejected: &mut bool) -> Result<TakenUsb, UsbFailure> {
        let is_here = |why| UsbFailure {
            why,
            is_here: true,
            is_declined: false,
        };
        for place in &device.mounted {
            self.check_wanted()?;
            let ejected = self.computer.eject(place);
            ejected.map_err(|why| {
                is_here(format!("{} cannot be ejected: {why}", quoted_name(place)))
            })?;
            *has_ejected = true;
        }
        // It can be mounted again, or be another one by now.
        let library = Library::open_existing(&self.library).map_err(is_here)?;
        let devices = self.computer.list(&library).map_err(is_here)?;
        let mut devices = devices.offered.iter();
        match devices.find(|one| one.plugged_in == device.plugged_in) {
            None => {
                return Err(UsbFailure {
                    why: "it is not there any more".into(),
                    is_here: false,
                    is_declined: false,
                });
            }
            Some(now) if !now.mounted.is_empty() => {
                let places = quoted_names(&now.mounted);
                return Err(is_here(format!("this computer uses it again, at {places}")));
            }
            // Nobody knows who took the medium away: a person, or this computer, just because
            // the disk is not used any more.
            Some(now) => self.check_medium(now).map_err(is_here)?,
        }
        self.check_wanted()?;
        self.tell(Step::AsksPassword);
        self.computer.take(device, &self.name, &self.cancel)
    }

    fn check_wanted(&self) -> Result<(), UsbFailure> {
        if self.cancel.is_cancelled() {
            return Err(UsbFailure {
                why: "nobody wants it any more".into(),
                is_here: true,
                is_declined: false,
            });
        }
        Ok(())
    }
}

impl UsbGuard {
    pub fn new(
        computer: Arc<dyn UsbComputer>,
        folder: &Path,
        name: &str,
        wake: Wake,
    ) -> Result<Self, String> {
        // One of a run that ended without its manager
        write_record(folder, &[])?;
        let library = folder.ancestors().nth(2);
        Ok(Self {
            computer,
            library: library.ok_or("the machine is in no library")?.into(),
            folder: folder.into(),
            name: name.into(),
            wake,
            given: vec![],
            reports: vec![],
            next_number: 1,
        })
    }

    /// Whether the machine has a device, or one is on its way there or back
    pub fn is_used(&self) -> bool {
        !self.given.is_empty()
    }

    pub fn take_reports(&mut self) -> Vec<UsbReport> {
        std::mem::take(&mut self.reports)
    }

    /// Begins to hand it over; the reports say what becomes of that.
    pub fn give(
        &mut self,
        plugged_in: u64,
        ejects: Vec<String>,
        is_empty: bool,
    ) -> Result<(), String> {
        self.computer.check()?;
        if self.given.iter().any(|given| given.is(plugged_in)) {
            return Err("the machine has this USB device already, or is just getting it".into());
        }
        if self.given.len() >= PORTS {
            return Err(
                "both USB ports of the machine for devices of this computer are taken; take one \
                 back first"
                    .into(),
            );
        }
        let (steps, new_steps) = mpsc::channel();
        let cancel = Cancel::default();
        let taker = Taker {
            computer: self.computer.clone(),
            library: self.library.clone(),
            folder: self.folder.clone(),
            name: self.name.clone(),
            plugged_in,
            ejects,
            is_empty,
            cancel: cancel.clone(),
            steps,
            wake: self.wake.clone(),
        };
        let thread = thread::Builder::new().spawn(move || taker.run());
        thread.map_err(|error| format!("cannot start a thread: {error}"))?;
        self.given.push(Given {
            number: self.next_number,
            plugged_in,
            device: None,
            stage: Stage::Taking(new_steps),
            cancel,
        });
        self.next_number += 1;
        Ok(())
    }

    /// Begins to take it back, or gives up to hand it over.
    pub fn take_back(&mut self, plugged_in: u64, machine: &mut Running) -> Result<(), String> {
        let given = self.given.iter_mut().find(|given| given.is(plugged_in));
        let given = given.ok_or("the machine does not have this USB device")?;
        given.cancel.cancel();
        if matches!(given.stage, Stage::InMachine(_)) {
            // First, so that the guest does not write any more. If this fails, the end of
            // the way tells the machine.
            _ = machine.pull_out(given.number);
            given.begin_return(Reason::Wanted, &self.wake, &mut self.reports);
        }
        Ok(())
    }

    /// Goes on with what the other threads have done. `pulled_out` are the numbers of
    /// devices that the machine does not have any more.
    pub fn follow(&mut self, pulled_out: &[u32], machine: &mut Running) {
        let mut has_changed = false;
        for given in &mut self.given {
            if pulled_out.contains(&given.number) && matches!(given.stage, Stage::InMachine(_)) {
                given.begin_return(Reason::Lost, &self.wake, &mut self.reports);
            }
            given.follow(machine, &self.wake, &mut self.reports);
            has_changed |= given.is_over();
        }
        if has_changed {
            self.given.retain(|given| !given.is_over());
            self.write_down();
        }
    }

    fn write_down(&mut self) {
        // Another thread can be about to add one, under the lock.
        let result = Library::open_existing(&self.library).and_then(|library| {
            let _lock = library.lock()?;
            let mut recorded = read_record(&self.folder)?;
            recorded.retain(|one| self.given.iter().any(|given| given.is(one.plugged_in)));
            write_record(&self.folder, &recorded)
        });
        if let Err(problem) = result {
            self.reports.push(UsbReport::Problem(problem));
        }
    }

    /// The machine has ended. Waits until this computer has everything again, but not
    /// for ever.
    pub fn give_all_back(&mut self, machine: &mut Running) {
        for given in &mut self.given {
            given.cancel.cancel();
            if matches!(given.stage, Stage::InMachine(_)) {
                given.begin_return(Reason::Wanted, &self.wake, &mut self.reports);
            }
        }
        let end = Instant::now() + PATIENCE;
        while self.is_used() && Instant::now() < end {
            self.follow(&[], machine);
            if self.is_used() {
                thread::sleep(Duration::from_millis(5));
            }
        }
        if self.is_used() {
            for given in &mut self.given {
                let failure = UsbFailure {
                    why: "nobody knows yet whether this computer has it again".into(),
                    is_here: false,
                    is_declined: false,
                };
                given.finish(failure.into(), &mut self.reports);
            }
            self.given.clear();
            self.write_down();
        }
    }
}

impl From<UsbFailure> for UsbState {
    fn from(failure: UsbFailure) -> Self {
        let UsbFailure { why, is_here, .. } = failure;
        match failure.is_declined && is_here {
            true => Self::NoPassword,
            false => Self::Failed { why, is_here },
        }
    }
}

impl Given {
    /// Whether people mean this one with this number
    fn is(&self, plugged_in: u64) -> bool {
        self.plugged_in == plugged_in
    }

    fn is_over(&self) -> bool {
        matches!(self.stage, Stage::Over)
    }

    fn report(&self, state: UsbState, reports: &mut Vec<UsbReport>) {
        if let Some(mut device) = self.device.clone() {
            if !state.is_given() {
                device.machine = None;
            }
            reports.push(UsbReport::News(UsbNews { device, state }));
        }
    }

    fn finish(&mut self, state: UsbState, reports: &mut Vec<UsbReport>) {
        self.stage = Stage::Over;
        self.report(state, reports);
    }

    fn begin_return(&mut self, reason: Reason, wake: &Wake, reports: &mut Vec<UsbReport>) {
        if let Stage::InMachine(held) = std::mem::replace(&mut self.stage, Stage::Over) {
            self.give_back(held, reason, wake, reports);
        }
    }

    fn give_back(
        &mut self,
        held: Box<dyn HeldUsb>,
        reason: Reason,
        wake: &Wake,
        reports: &mut Vec<UsbReport>,
    ) {
        if !matches!(reason, Reason::Lost) {
            self.report(UsbState::GivingBack, reports);
        }
        let (sender, back) = mpsc::channel();
        let wake = wake.clone();
        // If there is no thread, it goes back because nobody holds it.
        _ = thread::Builder::new().spawn(move || {
            _ = sender.send(held.give_back());
            wake.call();
        });
        self.stage = Stage::Returning(back, reason);
    }

    fn follow(&mut self, machine: &mut Running, wake: &Wake, reports: &mut Vec<UsbReport>) {
        while let Stage::Taking(steps) = &self.stage {
            let step = match steps.try_recv() {
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    let failure = UsbFailure {
                        why: "handing it over ended without a reason".into(),
                        is_here: false,
                        is_declined: false,
                    };
                    Step::NotTaken(failure, Ok(()))
                }
                Ok(step) => step,
            };
            match step {
                Step::Found(device) => {
                    self.device = Some(device);
                    self.report(UsbState::Ejecting, reports);
                }
                Step::AsksPassword => self.report(UsbState::AsksPassword, reports),
                Step::Refused(problem) => {
                    self.stage = Stage::Over;
                    if !self.cancel.is_cancelled() {
                        reports.push(UsbReport::Refused(problem));
                    }
                }
                Step::NotTaken(failure, Ok(()))
                    if failure.is_here && self.cancel.is_cancelled() =>
                {
                    self.finish(UsbState::GivenBack, reports);
                }
                Step::NotTaken(failure, Ok(())) => self.finish(failure.into(), reports),
                Step::NotTaken(mut failure, Err(problem)) => {
                    // This has to be told, whatever was the reason.
                    failure.is_declined = false;
                    failure.why += &format!(
                        ". This computer does not use its disks again: {problem}. Pull it out \
                         and plug it in again, then it does"
                    );
                    self.finish(failure.into(), reports);
                }
                Step::Taken(taken) if self.cancel.is_cancelled() => {
                    drop(taken.way);
                    self.give_back(taken.held, Reason::Wanted, wake, reports);
                }
                Step::Taken(taken) => match machine.plug_in(self.number, taken.speed, taken.way) {
                    Ok(()) => {
                        self.stage = Stage::InMachine(taken.held);
                        self.report(UsbState::InMachine, reports);
                    }
                    Err(why) => {
                        self.give_back(taken.held, Reason::NotTaken(why), wake, reports);
                    }
                },
            }
        }
        let Stage::Returning(back, reason) = &self.stage else {
            return;
        };
        let back = match back.try_recv() {
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("giving it back ended without a reason".into()),
            Ok(back) => back,
        };
        let failed = |why: &str, is_here| UsbState::Failed {
            why: why.into(),
            is_here,
        };
        let state = match (&back, reason) {
            (Err(why), _) => failed(why, false),
            (Ok(new), Reason::NotTaken(why)) => failed(why, new.is_some()),
            (Ok(Some(_)), _) => UsbState::GivenBack,
            (Ok(None), Reason::Lost) => UsbState::PulledOut,
            (Ok(None), Reason::Wanted) => failed(
                "this computer does not see it any more. If it is in the program for files, eject \
                 it there first",
                false,
            ),
        };
        if let Ok(Some(new)) = back {
            self.device = Some(new);
        }
        self.finish(state, reports);
    }
}
