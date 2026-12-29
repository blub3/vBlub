use super::*;
use crate::closing::fill;
use crate::{Line, MAX_LINE, read_line};
use std::{
    env,
    io::BufReader,
    process::{Child, ChildStdout, Command, Stdio, id},
    sync::mpsc::{self, Receiver},
    thread,
    time::Instant,
};

/// How long something may take that should come at once
const PATIENCE: Duration = Duration::from_secs(30);

/// A folder in which others cannot exchange anything. Not in `target`, because its
/// path can be too long for a socket.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("vblub-{name}-{}", id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn api(&self) -> PathBuf {
        self.0.join("api")
    }

    fn names(&self) -> Vec<String> {
        let files = fs::read_dir(self.api()).unwrap();
        let names = files.map(|file| file.unwrap().file_name().into_string().unwrap());
        let mut names: Vec<_> = names.filter(|name| name != LOCK).collect();
        names.sort_unstable();
        names
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.0);
    }
}

fn connect_all(folder: &Path) -> Vec<Connection> {
    let all = connect(folder).unwrap().into_iter();
    all.map(|found| found.connection.unwrap()).collect()
}

fn accept(listener: &Listener) -> Connection {
    let connection = listener.accept().unwrap().unwrap();
    connection.set_read_timeout(Some(PATIENCE)).unwrap();
    connection
}

#[track_caller]
fn assert_refused<T>(result: Result<T, String>, part: &str) {
    match result {
        Ok(_) => panic!("it worked"),
        Err(problem) => assert!(problem.contains(part), "{problem}"),
    }
}

#[test]
fn programs_find_each_other() {
    let folder = Folder::new("find");
    let api = folder.0.join("not/there/yet/api");
    assert!(connect(&api).unwrap().is_empty());
    assert!(!api.exists());
    let listeners = [(); 3].map(|()| Listener::open(&api).unwrap());
    let mut clients = connect_all(&api);
    assert_eq!(clients.len(), 3);
    for (n, client) in clients.iter_mut().enumerate() {
        client.write_all(&[n as u8]).unwrap();
        client.set_read_timeout(Some(PATIENCE)).unwrap();
    }
    let mut greeted = vec![];
    for listener in &listeners {
        let mut one = accept(listener);
        let mut number = [0];
        one.read_exact(&mut number).unwrap();
        greeted.push(number[0]);
        // More than fits on the way, so both sides have to work.
        let mut other = one.clone();
        let writer = thread::spawn(move || other.write_all(&vec![number[0]; 1 << 20]));
        let mut data = vec![0; 1 << 20];
        clients[usize::from(number[0])]
            .read_exact(&mut data)
            .unwrap();
        assert!(data.iter().all(|&byte| byte == number[0]));
        writer.join().unwrap().unwrap();
    }
    greeted.sort_unstable();
    assert_eq!(greeted, [0, 1, 2]);
    // Whoever ends takes the files away, and both sides notice it.
    drop(listeners);
    assert_eq!(clients[0].read(&mut [0]).unwrap_or(0), 0);
    assert!(connect(&api).unwrap().is_empty());
    let left = fs::read_dir(&api).unwrap();
    assert_eq!(left.count(), 1);
}

#[test]
fn waits_can_be_ended() {
    let folder = Folder::new("wait");
    let listener = Listener::open(&folder.api()).unwrap();
    let closer = listener.closer();
    let waiting = thread::spawn(move || listener.accept().unwrap().is_none());
    thread::sleep(Duration::from_millis(50));
    closer.close();
    assert!(waiting.join().unwrap());
    // It is gone, and that does not matter.
    closer.close();

    let listener = Listener::open(&folder.api()).unwrap();
    let client = connect_all(&folder.api()).pop().unwrap();
    let mut one = accept(&listener);
    let other = one.clone();
    let reading = thread::spawn(move || one.read(&mut [0]));
    thread::sleep(Duration::from_millis(50));
    other.close();
    // Not an error because its time was over
    assert_eq!(reading.join().unwrap().unwrap(), 0);
    // Somebody who says nothing keeps nobody forever.
    let mut quiet = client;
    drop(other);
    let next = connect_all(&folder.api()).pop().unwrap();
    let mut one = accept(&listener);
    one.set_read_timeout(Some(Duration::from_millis(50)))
        .unwrap();
    let error = one.read(&mut [0]).unwrap_err();
    assert!(matches!(
        error.kind(),
        ErrorKind::WouldBlock | ErrorKind::TimedOut
    ));
    assert_eq!(quiet.read(&mut [0]).unwrap_or(0), 0);
    drop(next);
}

/// Whether each of so many steps of another thread is finished soon. It may hang.
fn assert_soon(steps: &Receiver<()>, count: usize) {
    /// The system may be busy, but nobody sleeps for ever.
    const SOON: Duration = Duration::from_secs(5);
    for step in 0..count {
        let result = steps.recv_timeout(SOON);
        assert!(result.is_ok(), "step {step} of {count}: {result:?}");
    }
}

/// Windows does not always wake somebody who begins to read in the moment in which the
/// other end goes.
#[test]
fn every_end_is_heard() {
    const ROUNDS: usize = 1000;
    let folder = Folder::new("ends");
    let workers = [(); 4].map(|()| {
        let listener = Listener::open(&folder.api()).unwrap();
        let (sender, steps) = mpsc::channel();
        // Without a limit in time, and nobody waits for it: it hangs if it fails.
        thread::spawn(move || {
            for _ in 0..ROUNDS {
                let mut client = connect_to(&listener.files.socket).unwrap();
                let mut one = listener.accept().unwrap().unwrap();
                let writer = thread::spawn(move || client.write_all(b"short").unwrap());
                let mut text = vec![];
                one.read_to_end(&mut text).unwrap();
                assert_eq!(text, b"short");
                writer.join().unwrap();
                sender.send(()).unwrap();
            }
        });
        steps
    });
    workers.iter().for_each(|steps| assert_soon(steps, ROUNDS));
}

#[test]
fn every_message_is_heard() {
    const ROUNDS: usize = 10_000;
    let folder = Folder::new("messages");
    let listener = Listener::open(&folder.api()).unwrap();
    let mut client = connect_to(&listener.files.socket).unwrap();
    let mut one = listener.accept().unwrap().unwrap();
    let (sender, steps) = mpsc::channel();
    // Both wait for each other all the time, without a limit.
    thread::spawn(move || {
        let mut number = [0; 8];
        while one.read_exact(&mut number).is_ok() {
            one.write_all(&number).unwrap();
        }
    });
    thread::spawn(move || {
        for round in 0..ROUNDS {
            client.write_all(&round.to_le_bytes()).unwrap();
            let mut number = [0; 8];
            client.read_exact(&mut number).unwrap();
            assert_eq!(usize::from_le_bytes(number), round);
            sender.send(()).unwrap();
        }
    });
    assert_soon(&steps, ROUNDS);
}

/// Whoever reads again after a limit in time gets everything, and nothing twice.
#[test]
fn limits_lose_nothing() {
    const ROUNDS: u32 = 1000;
    let folder = Folder::new("limits");
    let listener = Listener::open(&folder.api()).unwrap();
    let mut client = connect_to(&listener.files.socket).unwrap();
    let mut one = accept(&listener);
    let writing = thread::spawn(move || {
        for round in 0..ROUNDS {
            // Around the moment in which the time is over
            thread::sleep(Duration::from_micros(u64::from(round % 97) * 25));
            client.write_all(&round.to_le_bytes()).unwrap();
        }
    });
    one.set_read_timeout(Some(Duration::from_millis(1)))
        .unwrap();
    let (mut all, mut data, mut limits) = (vec![], [0; 100], 0);
    loop {
        match one.read(&mut data) {
            Ok(0) => break,
            Ok(count) => all.extend_from_slice(&data[..count]),
            Err(error) => {
                let kinds = [ErrorKind::WouldBlock, ErrorKind::TimedOut];
                assert!(kinds.contains(&error.kind()), "{error}");
                limits += 1;
            }
        }
    }
    writing.join().unwrap();
    let expected: Vec<u8> = (0..ROUNDS).flat_map(u32::to_le_bytes).collect();
    assert!(all == expected, "{} bytes", all.len());
    assert!(limits > 0);
}

/// A read whose time is over must be over for the system, too: on Windows, it was not in
/// about 1 of 10,000 cases, and that looked like an error of the connection.
#[test]
fn quiet_connections_last() {
    const LIMITS: usize = 600;
    let folder = Folder::new("quiet");
    let listener = Listener::open(&folder.api()).unwrap();
    let work: Vec<_> = (0..50)
        .map(|_| {
            let mut client = connect_to(&listener.files.socket).unwrap();
            let mut one = accept(&listener);
            thread::spawn(move || {
                one.set_read_timeout(Some(Duration::from_millis(1)))
                    .unwrap();
                for round in 0..LIMITS {
                    let error = one.read(&mut [0]).unwrap_err();
                    let kinds = [ErrorKind::WouldBlock, ErrorKind::TimedOut];
                    assert!(kinds.contains(&error.kind()), "{round}: {error}");
                }
                one.set_read_timeout(Some(PATIENCE)).unwrap();
                client.write_all(b"x").unwrap();
                let mut byte = [0];
                one.read_exact(&mut byte).unwrap();
                assert_eq!(&byte, b"x");
            })
        })
        .collect();
    // All of them, so that each error is shown
    let results: Vec<_> = work.into_iter().map(|one| one.join()).collect();
    assert!(results.iter().all(Result::is_ok));
}

#[test]
fn limits_are_kept() {
    let folder = Folder::new("exact");
    let listener = Listener::open(&folder.api()).unwrap();
    let _client = connect_to(&listener.files.socket).unwrap();
    let mut one = accept(&listener);
    // Less than Windows can count, and more than one of its waits
    for time in [Duration::from_micros(200), Duration::from_millis(1200)] {
        one.set_read_timeout(Some(time)).unwrap();
        let start = Instant::now();
        assert!(one.read(&mut [0]).is_err());
        let took = start.elapsed();
        assert!(took >= time && took < PATIENCE / 2, "{time:?}: {took:?}");
    }
}

/// Somebody who does not read must not keep a thread either.
#[test]
fn writes_can_be_ended() {
    let folder = Folder::new("write");
    let listener = Listener::open(&folder.api()).unwrap();
    let _client = connect_all(&folder.api()).pop().unwrap();
    let mut one = accept(&listener);
    let other = one.clone();
    one.0.set_nonblocking(true).unwrap();
    let count = fill(&mut one);
    one.0.set_nonblocking(false).unwrap();
    println!("{count} bytes did fit");
    // What somebody who reads nothing can cost
    const MOST: usize = 32 << 20;
    assert!(count < MOST);
    // Also a long message does not fit then.
    let writing = thread::spawn(move || one.write_all(&vec![0; MOST]).is_err());
    thread::sleep(Duration::from_millis(50));
    assert!(!writing.is_finished());
    other.close();
    assert!(writing.join().unwrap());

    // Nor does it if it is the first one.
    let _client = connect_all(&folder.api()).pop().unwrap();
    let mut one = accept(&listener);
    let other = one.clone();
    let writing = thread::spawn(move || one.write_all(&vec![0; 2 * MOST]).is_err());
    thread::sleep(Duration::from_millis(500));
    assert!(!writing.is_finished());
    other.close();
    assert!(writing.join().unwrap());
}

/// The other end hears of it at once, and not when all programs are gone that were started
/// meanwhile.
#[test]
fn started_programs_keep_no_connection() {
    let folder = Folder::new("started");
    let listener = Listener::open(&folder.api()).unwrap();
    let client = connect_all(&folder.api()).pop().unwrap();
    let mut one = accept(&listener);
    let clone = client.clone();
    let (mut program, _output) = start_program(&folder.0.join("other"));
    drop((client, clone));
    let result = one.read(&mut [0]);
    program.kill().unwrap();
    program.wait().unwrap();
    assert_eq!(result.unwrap(), 0);
}

/// The same limits as for the messages of a machine
#[test]
fn lines_have_a_limit() {
    let folder = Folder::new("lines");
    let listener = Listener::open(&folder.api()).unwrap();
    let mut client = connect_all(&folder.api()).pop().unwrap();
    let mut one = BufReader::new(accept(&listener));
    let writer = thread::spawn(move || {
        client.write_all(&vec![b'a'; 3 * MAX_LINE]).unwrap();
        client.write_all(b"\nshort\nhalf").unwrap();
    });
    assert_eq!(read_line(&mut one).unwrap(), Line::TooLong);
    assert_eq!(
        read_line(&mut one).unwrap(),
        Line::Complete(b"short".into())
    );
    assert_eq!(read_line(&mut one).unwrap(), Line::End);
    writer.join().unwrap();
}

const CRASHES: &str = "VBLUB_TEST_CRASHES_IN";

/// Does nothing unless the next test starts it.
#[test]
fn program_that_crashes() {
    if let Some(folder) = env::var_os(CRASHES) {
        let _listener = Listener::open(Path::new(&folder)).unwrap();
        println!("ready");
        // Until it is killed, and longer than anybody waits for something else
        thread::sleep(2 * PATIENCE);
    }
}

/// Starts it, and waits until it is ready.
fn start_program(api: &Path) -> (Child, BufReader<ChildStdout>) {
    let mut program = Command::new(env::current_exe().unwrap())
        .args(["--exact", "local::tests::program_that_crashes"])
        .arg("--nocapture")
        .env(CRASHES, api)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(program.stdout.take().unwrap());
    loop {
        match read_line(&mut output).unwrap() {
            Line::Complete(line) if line.ends_with(b"ready") => break,
            Line::End => panic!("it ended"),
            _ => {}
        }
    }
    (program, output)
}

#[test]
fn crashed_programs_are_cleaned_up() {
    let folder = Folder::new("crash");
    let alive = Listener::open(&folder.api()).unwrap();
    let (mut program, _output) = start_program(&folder.api());
    assert_eq!(connect(&folder.api()).unwrap().len(), 2);
    program.kill().unwrap();
    program.wait().unwrap();
    // It left its files, but nobody answers there.
    assert_eq!(folder.names().len(), 4);
    assert_eq!(connect(&folder.api()).unwrap().len(), 1);
    let _next = Listener::open(&folder.api()).unwrap();
    assert_eq!(folder.names().len(), 4);
    assert_eq!(connect(&folder.api()).unwrap().len(), 2);
    drop(alive);
}

#[test]
fn long_paths_are_refused() {
    let folder = Folder::new("long");
    let api = folder.0.join("a".repeat(120)).join("api");
    assert_refused(Listener::open(&api), "too long");
    // Nothing is left of it.
    assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 0);
    fs::write(folder.api(), "").unwrap();
    assert_refused(Listener::open(&folder.api()), "not a folder");
    assert_refused(connect(&folder.api()), "not a folder");
}

#[cfg(unix)]
mod rights {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};

    fn set_mode(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn assert_nobody_takes_part(folder: &Path, part: &str) {
        assert_refused(Listener::open(folder), part);
        assert_refused(connect(folder), part);
    }

    #[test]
    fn only_the_user_has_rights() {
        let folder = Folder::new("rights");
        let api = folder.api();
        let _listener = Listener::open(&api).unwrap();
        let mode = |path: &Path| fs::symlink_metadata(path).unwrap().mode() & 0o777;
        assert_eq!(mode(&api), 0o700);
        for name in folder.names() {
            assert_eq!(mode(&api.join(&name)), 0o600, "{name}");
        }
        for others in [0o750, 0o701, 0o722] {
            set_mode(&api, others);
            assert_nobody_takes_part(&api, "other users have rights");
        }
        set_mode(&api, 0o700);
        // Everybody could put another one in its place.
        set_mode(&folder.0, 0o777);
        assert_nobody_takes_part(&api, "every user can exchange");
        // But not in a folder like /tmp
        set_mode(&folder.0, 0o1777);
        assert_eq!(connect(&api).unwrap().len(), 1);
        if !rustix::process::geteuid().is_root() {
            assert_refused(connect(Path::new("/usr")), "belongs to another user");
        }
    }

    #[test]
    fn links_are_refused() {
        let folder = Folder::new("link");
        // Where it leads would be good enough.
        let other = folder.0.join("other");
        let _listener = Listener::open(&other).unwrap();
        let before = fs::read_dir(&other).unwrap().count();
        symlink(&other, folder.api()).unwrap();
        assert_nobody_takes_part(&folder.api(), "is a link");
        assert_eq!(fs::read_dir(&other).unwrap().count(), before);
        // Also one that leads nowhere: nothing is created there.
        fs::remove_file(folder.api()).unwrap();
        symlink(folder.0.join("nowhere"), folder.api()).unwrap();
        assert_nobody_takes_part(&folder.api(), "is a link");
        assert!(!folder.0.join("nowhere").exists());
    }

    #[test]
    fn exchanged_folders_are_noticed() {
        let folder = Folder::new("exchange");
        let (api, old) = (folder.api(), folder.0.join("old"));
        let other = folder.0.join("other");
        let make = |mode| {
            fs::create_dir(&other).unwrap();
            set_mode(&other, mode);
        };
        for (mode, is_link, problem) in [
            (0o700, false, "somebody exchanged"),
            (0o777, false, "other users have rights"),
            (0o700, true, "is a link"),
        ] {
            make(mode);
            let result = Listener::open_with(&api, || {
                fs::rename(&api, &old).unwrap();
                if is_link {
                    symlink(&other, &api).unwrap();
                } else {
                    fs::rename(&other, &api).unwrap();
                }
            });
            assert_refused(result, problem);
            // Nothing stays that somebody could connect to.
            assert!(find(&api, SOCKET).unwrap().is_empty());
            assert!(find(&api, ALIVE).unwrap().is_empty());
            if is_link {
                fs::remove_file(&api).unwrap();
                fs::remove_dir_all(&other).unwrap();
            } else {
                fs::remove_dir_all(&api).unwrap();
            }
            fs::remove_dir_all(&old).unwrap();
        }
    }
}

/// A guest can be allowed to reach ports of this computer (`--reach`). If this
/// ever listens at one, that has to be refused there.
#[test]
fn a_listener_has_no_port() {
    let folder = Folder::new("port");
    let listener = Listener::open(&folder.api()).unwrap();
    let address = listener.socket.local_addr().unwrap();
    assert!(address.is_unix() && address.as_socket().is_none());
}
