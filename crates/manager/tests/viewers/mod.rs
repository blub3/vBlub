//! Tests what VNC viewers can do with machines. The viewer is a small one of our own.

use super::*;
use std::{
    io::Write,
    net::{Ipv4Addr, TcpListener, TcpStream},
};
use vblub_manager::{KnownMachines, ViewerSettings, Want};
use vblub_vnc::Password;

const SHIFT: u32 = 0xffe1;
/// For all that comes before the first picture. The machine takes two seconds of it at
/// most.
const TIME_TO_GREET: Duration = Duration::from_secs(5);

/// A host with one machine, "Seen", that has a disk
struct Seen {
    host: Host,
    news: Receiver<(String, HostNews)>,
    library: Library,
    entry: Entry,
    folder: Folder,
}

struct Viewer {
    stream: TcpStream,
    size: [usize; 2],
}

/// One that was free a moment ago
fn free_port() -> u16 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.local_addr().unwrap().port()
}

impl Seen {
    fn new(name: &str, faults: &str) -> Self {
        let folder = Folder::new(name);
        let library = folder.library();
        let entry = library.create(&folder.settings("Seen", faults), 0).unwrap();
        library.add_disk(&entry, Disk::Growing, 1 << 20).unwrap();
        let entry = library.with_id(&entry.id).unwrap();
        let (sender, news) = mpsc::channel();
        let tell = move |id: &str, one| _ = sender.send((id.to_string(), one));
        let host = Host::start(env::current_exe().unwrap(), None, false, tell);
        Self {
            host,
            news,
            library,
            entry,
            folder,
        }
    }

    fn begin(&self) {
        let (library, id) = (self.library.folder().into(), self.entry.id.clone());
        self.host.start_machine(library, id, StartFrom::Usual);
    }

    fn start(&self) {
        self.begin();
        self.wait_for_state(MachineState::Running);
    }

    fn wait_for(&self, is_it: impl Fn(&Report) -> bool) {
        loop {
            match self.news.recv_timeout(PATIENCE).unwrap().1 {
                HostNews::Report(report) if is_it(&report) => return,
                HostNews::Refused(problem) => panic!("{problem:?}"),
                _ => {}
            }
        }
    }

    fn wait_for_state(&self, wanted: MachineState) {
        self.wait_for(|report| matches!(report, Report::State(state) if *state == wanted));
    }

    /// The next thing that somebody does with the keyboard or the pointer
    fn next_input(&self) -> String {
        loop {
            let (_, news) = self.news.recv_timeout(PATIENCE).unwrap();
            if let HostNews::Report(Report::Event(Event::Serial { port: 1, text })) = news {
                return text;
            }
        }
    }

    fn ask(&self, command: WorkerCommand) {
        assert_eq!(self.host.ask(&self.entry.id, command), Some(Ok(())));
    }

    fn change(&self, change: impl FnOnce(&mut ViewerSettings)) {
        let mut viewers = self.library.viewers(&self.entry).unwrap();
        change(&mut viewers);
        self.library.set_viewers(&self.entry, &viewers).unwrap();
    }

    fn switch_on(&self) {
        self.change(|viewers| {
            viewers.is_on = true;
            viewers.port = free_port();
        });
    }

    fn password(&self) -> String {
        let password = self.library.viewer_password(&self.entry);
        password.unwrap().unwrap()
    }

    /// None if nobody listens, or the password is wrong
    fn try_to_connect(&self, password: &str) -> Option<Viewer> {
        let port = self.library.viewers(&self.entry).unwrap().port;
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).ok()?;
        // Linux can lose a connection that comes while the port closes. Then nobody ever
        // answers, and only another attempt helps.
        _ = stream.set_read_timeout(Some(TIME_TO_GREET));
        let mut version = [0; 12];
        stream.read_exact(&mut version).ok()?;
        stream.write_all(b"RFB 003.008\n").ok()?;
        let mut kinds = [0; 2];
        stream.read_exact(&mut kinds).ok()?;
        assert_eq!(kinds, [1, 2], "only with a password");
        stream.write_all(&[2]).ok()?;
        let mut challenge = [0; 16];
        stream.read_exact(&mut challenge).ok()?;
        let answer = Password::parse(password).unwrap().answer(&challenge);
        stream.write_all(&answer).ok()?;
        let mut result = [0; 4];
        stream.read_exact(&mut result).ok()?;
        if result != [0; 4] {
            return None;
        }
        // Others may look, too.
        stream.write_all(&[1]).ok()?;
        let mut start = [0; 24];
        stream.read_exact(&mut start).ok()?;
        let mut name = vec![0; usize::from(start[23])];
        stream.read_exact(&mut name).ok()?;
        assert_eq!(name, b"Seen");
        let size = [0, 2].map(|at| usize::from(start[at]) << 8 | usize::from(start[at + 1]));
        // Only pixels as they are, and changes of the size
        let wanted = [[0, 0, 0, 0], (-223_i32).to_be_bytes()].concat();
        let message = [&[2, 0, 0, 2][..], &wanted].concat();
        stream.write_all(&message).ok()?;
        _ = stream.set_read_timeout(Some(PATIENCE));
        Some(Viewer { stream, size })
    }

    /// Waits until the machine lets viewers in.
    fn connect(&self) -> Viewer {
        let password = self.password();
        let mut viewer = None;
        wait_until(|| {
            viewer = self.try_to_connect(&password);
            viewer.is_some()
        });
        viewer.unwrap()
    }
}

impl Viewer {
    /// The number of the key as VNC has it
    fn key(&mut self, key: u32, pressed: bool) {
        let mut message = vec![4, pressed.into(), 0, 0];
        message.extend(key.to_be_bytes());
        self.stream.write_all(&message).unwrap();
    }

    fn pointer(&mut self, buttons: u8) {
        self.stream.write_all(&[5, buttons, 0, 0, 0, 0]).unwrap();
    }

    /// Waits for the picture of the stand-in, which can come after an empty one.
    fn see(&mut self) {
        loop {
            let [width, height] = self.size.map(|size| (size as u16).to_be_bytes());
            let ask = [&[3, 0, 0, 0, 0, 0][..], &width, &height].concat();
            self.stream.write_all(&ask).unwrap();
            let mut head = [0; 4];
            self.stream.read_exact(&mut head).unwrap();
            assert_eq!(head[0], 0, "an update");
            let mut seen = None;
            for _ in 0..u16::from_be_bytes([head[2], head[3]]) {
                let mut area = [0; 12];
                self.stream.read_exact(&mut area).unwrap();
                let number = |at| usize::from(u16::from_be_bytes([area[at], area[at + 1]]));
                if area[8..] == (-223_i32).to_be_bytes() {
                    self.size = [number(4), number(6)];
                    continue;
                }
                let mut pixels = vec![0; 4 * number(4) * number(6)];
                self.stream.read_exact(&mut pixels).unwrap();
                seen = Some(pixels);
            }
            if self.size == [2, 2] && seen.is_some_and(|pixels| pixels.len() == 16) {
                return;
            }
        }
    }

    fn wait_for_end(mut self) {
        // It may still send something.
        let mut rest = Vec::new();
        match self.stream.read_to_end(&mut rest) {
            Err(error) if error.kind() != io::ErrorKind::ConnectionReset => panic!("{error}"),
            _ => {}
        }
    }
}

fn key(usage: u8, pressed: bool) -> String {
    format!("{:?}", Request::Key { usage, pressed })
}

pub fn viewers_see_and_use_machines() {
    let seen = Seen::new("viewers", "none");
    seen.start();
    // Also while it runs
    seen.switch_on();
    let mut viewer = seen.connect();
    // The first one, too, hears of the right size at once.
    assert_eq!(viewer.size, [2, 2]);
    viewer.see();
    let mut other = seen.connect();
    other.see();
    viewer.key('a'.into(), true);
    assert_eq!(seen.next_input(), key(4, true));
    viewer.key('a'.into(), false);
    assert_eq!(seen.next_input(), key(4, false));
    // The layout counts.
    seen.change(|viewers| viewers.layout = Layout::German);
    viewer.wait_for_end();
    other.wait_for_end();
    let mut viewer = seen.connect();
    viewer.key('y'.into(), true);
    assert_eq!(seen.next_input(), key(0x1d, true));
    viewer.key('y'.into(), false);
    assert_eq!(seen.next_input(), key(0x1d, false));

    // Nothing that they do arrives. A key of the window does, so nothing is on its way.
    seen.change(|viewers| viewers.only_looks = true);
    viewer.wait_for_end();
    let mut viewer = seen.connect();
    viewer.key('a'.into(), true);
    viewer.pointer(1);
    viewer.see();
    let window = Input::Key {
        usage: 9,
        pressed: true,
    };
    seen.ask(WorkerCommand::Input(window));
    assert_eq!(seen.next_input(), key(9, true));

    let old = seen.password();
    seen.library.renew_viewer_password(&seen.entry).unwrap();
    assert_ne!(seen.password(), old);
    viewer.wait_for_end();
    let viewer = seen.connect();
    assert!(seen.try_to_connect(&old).is_none());

    seen.change(|viewers| viewers.is_on = false);
    viewer.wait_for_end();
    let password = seen.password();
    wait_until(|| seen.try_to_connect(&password).is_none());
    // The machine did not notice any of it.
    seen.ask(WorkerCommand::PowerOff);
}

pub fn viewers_leave_nothing_pressed() {
    let seen = Seen::new("viewers-keys", "types slowly");
    seen.switch_on();
    seen.start();
    let mut viewer = seen.connect();
    let window = |pressed| WorkerCommand::Input(Input::Key { usage: 5, pressed });
    seen.host.send(&seen.entry.id, window(true));
    assert_eq!(seen.next_input(), key(5, true));
    for (sign, usage) in [('a', 4), ('b', 5)] {
        viewer.key(sign.into(), true);
        assert_eq!(seen.next_input(), key(usage, true));
    }
    viewer.pointer(1);
    assert!(seen.next_input().starts_with("MovePointer"));
    let button = |pressed| format!("PointerButton {{ button: 0, pressed: {pressed} }}");
    assert_eq!(seen.next_input(), button(true));
    // The window still holds the other key.
    drop(viewer);
    assert_eq!(seen.next_input(), key(4, false));
    assert_eq!(seen.next_input(), button(false));
    seen.host.send(&seen.entry.id, window(false));
    assert_eq!(seen.next_input(), key(5, false));

    // With Shift, the text would be another one.
    let mut viewer = seen.connect();
    viewer.key(SHIFT, true);
    assert_eq!(seen.next_input(), key(0xe1, true));
    seen.ask(WorkerCommand::Type("a".into(), Layout::Us));
    let mut is_released = false;
    seen.wait_for_typing(&mut is_released);
    assert!(is_released, "before the text");
    // Together, they would type something else.
    viewer.key('a'.into(), true);
    seen.wait_for(|report| matches!(report, Report::Event(Event::Typed { left: 1 })));
    assert_eq!(seen.next_input(), key(4, true));

    // The machine goes on in another process, and the viewer stays.
    viewer.see();
    seen.ask(WorkerCommand::Snapshot("One".into()));
    assert_eq!(seen.next_input(), "ReleaseKeys");
    viewer.key('c'.into(), true);
    // It counts only once the machine runs again.
    let mut is_pressed = false;
    wait_until(|| {
        while let Ok((_, news)) = seen.news.try_recv() {
            if let HostNews::Report(Report::Event(Event::Serial { port: 1, text })) = news {
                is_pressed |= text == key(6, true);
            }
        }
        viewer.key('c'.into(), false);
        viewer.key('c'.into(), true);
        is_pressed
    });
    seen.ask(WorkerCommand::Save);
    seen.wait_for(|report| matches!(report, Report::Ended(None)));
    let log = log_of(&seen.entry);
    let mut inputs = log.lines().filter(|line| line.starts_with("input: "));
    assert_eq!(inputs.next_back(), Some("input: ReleaseKeys"));
    viewer.wait_for_end();
    let condition = seen.library.condition(&seen.entry);
    assert_eq!(condition, Ok(Condition::Saved));
    // It continues, and they can come again.
    seen.start();
    seen.connect().see();
    seen.ask(WorkerCommand::PowerOff);
}

impl Seen {
    fn wait_for_typing(&self, is_released: &mut bool) {
        loop {
            let (_, news) = self.news.recv_timeout(PATIENCE).unwrap();
            if let HostNews::Report(Report::Event(Event::Serial { port, text })) = news {
                match port {
                    1 => *is_released |= text == "ReleaseKeys",
                    _ if text == "[[0, 4]]\n" => return,
                    _ => {}
                }
            }
        }
    }
}

/// All files that have this text
fn files_with(folder: &Path, text: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for item in fs::read_dir(folder).unwrap() {
        let path = item.unwrap().path();
        if path.is_dir() {
            found.extend(files_with(&path, text));
        } else {
            let contents = fs::read(&path).unwrap_or_default();
            let mut parts = contents.windows(text.len());
            if parts.any(|part| part == text.as_bytes()) {
                found.push(path);
            }
        }
    }
    found
}

/// Somebody copies another machine over one that runs, with a password that they know.
pub fn viewers_with_a_foreign_password_stay_out() {
    let mut seen = Seen::new("viewers-foreign", "none");
    let file = seen.folder.preferences();
    let known = KnownMachines::beside(&file);
    seen.library = seen.folder.library().knowing(Some(known.clone()));
    seen.host = Host::start(env::current_exe().unwrap(), Some(file), false, {
        let (sender, news) = mpsc::channel();
        seen.news = news;
        move |id: &str, one| _ = sender.send((id.to_string(), one))
    });
    seen.switch_on();
    seen.start();
    let viewer = seen.connect();
    let path = seen.entry.folder.join("vnc.json");
    let (own, foreign) = (seen.password(), "strangeX");
    let text = fs::read_to_string(&path).unwrap();
    fs::write(&path, text.replace(&own, foreign)).unwrap();
    viewer.wait_for_end();
    // Longer than it takes until a change counts
    thread::sleep(Duration::from_millis(1500));
    for password in [foreign, &own] {
        assert!(seen.try_to_connect(password).is_none());
    }
    // A yes counts at once here, and brings a new password.
    let wants = known.wants_of(&seen.library, &seen.entry);
    assert!(
        wants
            .iter()
            .any(|want| matches!(want, Want::Viewers { .. }))
    );
    let shown = [(seen.entry.id.clone(), wants)];
    known.accept(&seen.library, &shown).unwrap();
    assert!(![foreign, &own].contains(&&*seen.password()));
    seen.connect().see();
}

pub fn viewers_belong_to_one_machine() {
    let seen = Seen::new("viewers-files", "none");
    let (library, entry) = (&seen.library, &seen.entry);
    let is_on = |entry: &Entry| library.viewers(entry).unwrap().is_on;
    assert!(!is_on(entry));
    assert_eq!(library.viewer_password(entry), Ok(None));
    assert!(library.renew_viewer_password(entry).is_err());
    library.take_snapshot(entry, "Off").unwrap();
    seen.switch_on();
    let port = library.viewers(entry).unwrap().port;
    let own = vec![entry.folder.join("vnc.json")];
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = own[0].metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let password = seen.password();
    let everywhere = |password: &str| files_with(&seen.folder.0, password);
    seen.start();
    seen.connect().see();
    seen.ask(WorkerCommand::Snapshot("On".into()));
    seen.ask(WorkerCommand::PowerOff);
    seen.wait_for(|report| matches!(report, Report::Ended(None)));

    // Not in a clone, a snapshot, the log or the trash
    for (name, kind) in [("Linked", CloneKind::Linked), ("Full", CloneKind::Full)] {
        let clone = library.clone_machine(entry, name, kind, false).unwrap();
        assert!(!is_on(&clone));
        assert_ne!(library.viewers(&clone).unwrap().port, port);
    }
    assert_eq!(everywhere(&password), own);
    // Going back changes nothing of it, whatever it was then.
    let program = env::current_exe().unwrap();
    library.go_back(entry, "Off", &program).unwrap();
    assert!(is_on(entry));
    seen.change(|viewers| viewers.is_on = false);
    library.go_back(entry, "On", &program).unwrap();
    library.discard_state(entry).unwrap();
    assert!(!is_on(entry));
    library.delete_snapshot(entry, "Off").unwrap();
    assert_eq!(everywhere(&password), own);

    // Locked, it can only be switched off.
    seen.change(|viewers| viewers.is_on = true);
    let mut settings = library.with_id(&entry.id).unwrap().settings.unwrap();
    settings.locked = true;
    library.change(entry, &settings).unwrap();
    let mut viewers = library.viewers(entry).unwrap();
    viewers.only_looks = true;
    assert_refused(library.set_viewers(entry, &viewers), "locked");
    seen.change(|viewers| viewers.is_on = false);
    viewers = library.viewers(entry).unwrap();
    viewers.is_on = true;
    assert_refused(library.set_viewers(entry, &viewers), "locked");
    settings.locked = false;
    library.change(entry, &settings).unwrap();
    viewers.port = 80;
    assert_refused(library.set_viewers(entry, &viewers), "1024");

    // A template, and its clones
    seen.change(|viewers| viewers.is_on = true);
    library.set_template(entry, true).unwrap();
    assert_eq!(everywhere(&password), Vec::<PathBuf>::new());
    viewers.port = port;
    assert_refused(library.set_viewers(entry, &viewers), "template");
    let clone = library.clone_machine(entry, "From it", CloneKind::Linked, false);
    assert!(!is_on(&clone.unwrap()));
    library.set_template(entry, false).unwrap();
    assert!(!is_on(entry));

    // A file that nobody can use lets nobody in, and can be left behind.
    seen.switch_on();
    let password = seen.password();
    let whole = fs::read_to_string(&own[0]).unwrap();
    fs::write(&own[0], whole.replace("\"version\"", "\"other\"")).unwrap();
    let problem = library.viewers(entry).unwrap_err();
    assert!(problem.contains("damaged") && !problem.contains(&password));
    seen.begin();
    seen.wait_for(
        |report| matches!(report, Report::Problem(problem) if problem.contains("damaged")),
    );
    assert!(TcpStream::connect((Ipv4Addr::LOCALHOST, viewers.port)).is_err());
    seen.ask(WorkerCommand::PowerOff);
    library.renew_viewer_password(entry).unwrap();
    assert!(!is_on(entry));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        seen.switch_on();
        fs::set_permissions(&own[0], fs::Permissions::from_mode(0o644)).unwrap();
        assert!(library.viewers(entry).unwrap_err().contains("others can"));
        library.renew_viewer_password(entry).unwrap();
        assert!(!is_on(entry));
    }

    // Deleted machines have none, either.
    seen.switch_on();
    let password = seen.password();
    seen.wait_for(|report| matches!(report, Report::Ended(None)));
    library.delete(entry).unwrap();
    assert_eq!(everywhere(&password), Vec::<PathBuf>::new());
}

pub fn viewers_wait_for_their_port() {
    let seen = Seen::new("viewers-port", "none");
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    seen.change(|viewers| {
        viewers.is_on = true;
        viewers.port = port;
    });
    seen.begin();
    let is_named = |report: &Report| matches!(report, Report::Problem(problem) if problem.contains(&port.to_string()));
    seen.wait_for(is_named);
    // Another one counts at once.
    seen.switch_on();
    seen.connect().see();
    seen.ask(WorkerCommand::PowerOff);
}

pub fn commands_let_viewers_come() {
    let folder = Folder::new("viewers-commands");
    let entry = folder.machine("none");
    let library = folder.library();
    let run = |arguments: &[&str]| execute(&folder, arguments, "");
    let (_, text) = run(&["vnc", "Test"]);
    assert!(text.contains("vnc:        off\n") && !text.contains("password"));
    let port = free_port().to_string();
    let on = run(&[
        "vnc",
        "Test",
        "on",
        "--port",
        &port,
        "--only-look",
        "--german",
    ]);
    assert!(on.0, "{}", on.1);
    let expected = ViewerSettings {
        is_on: true,
        port: port.parse().unwrap(),
        only_looks: true,
        layout: Layout::German,
    };
    assert_eq!(library.viewers(&entry), Ok(expected));
    let password = library.viewer_password(&entry).unwrap().unwrap();
    // Only for somebody who asks for it
    let shown = run(&["show", "Test"]);
    assert!(shown.1.contains(&format!("vnc:        port {port}")));
    for (_, text) in [on, shown, run(&["list"])] {
        assert!(!text.contains(&password), "{text}");
    }
    let (_, text) = run(&["vnc", "Test"]);
    assert!(text.contains(&format!("vnc://127.0.0.1:{port}")));
    assert!(text.contains(&password) && text.contains("ssh"), "{text}");
    let (_, text) = run(&["vnc", "Test", "--new-password"]);
    let new = library.viewer_password(&entry).unwrap().unwrap();
    assert!(new != password && !text.contains(&new));
    for wrong in [
        &["vnc", "Test", "on", "--port", "80"][..],
        &["vnc", "Test", "--port"],
        &["vnc", "Test", "often"],
        &["vnc", "Other", "on"],
    ] {
        assert!(!run(wrong).0, "{wrong:?}");
    }
    assert!(run(&["vnc", "Test", "off"]).0);
    assert!(!library.viewers(&entry).unwrap().is_on);
}
