use super::*;
use crate::packet::{ETHERNET_HEADER, Ipv4, TYPE_IP, Udp};
use std::{env, process, thread};

const ALL: MacAddress = [0xff; 6];

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let name = format!("vblub-between-{name}-{}", process::id());
        let path = env::temp_dir().join(name);
        _ = fs::remove_dir_all(&path);
        Self(path)
    }

    fn join(&self, number: u8) -> Between {
        Between::join(&self.0, number).unwrap()
    }

    /// Without the lock for joining
    fn files(&self) -> Vec<String> {
        let files = fs::read_dir(&self.0).unwrap();
        let names = files.map(|file| file.unwrap().file_name().into_string().unwrap());
        names.filter(|name| name != "meeting.lock").collect()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.0);
    }
}

fn card(number: u8) -> MacAddress {
    [2, 0, 0, 0, 0, number]
}

fn frame(to: MacAddress, from: u8, text: &[u8]) -> Vec<u8> {
    // Not a type that the gateway knows; AppleTalk, for example
    [&to[..], &card(from), &[0x80, 0x9b], text].concat()
}

/// Lets time pass until `network` has a frame, at most for some seconds.
fn wait(network: &mut Between) -> Option<Vec<u8>> {
    for _ in 0..500 {
        let now = network.next.unwrap_or_default();
        if let Some(frame) = network.receive(now) {
            return Some(frame);
        }
        thread::sleep(Duration::from_millis(5));
    }
    None
}

/// What comes in a short time
fn get(network: &mut Between) -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    for _ in 0..20 {
        let now = network.next.unwrap_or_default();
        frames.extend(std::iter::from_fn(|| network.receive(now)));
        thread::sleep(Duration::from_millis(2));
    }
    frames
}

/// Lets everybody in who waits at the doors.
fn settle(networks: &mut [&mut Between]) {
    for _ in 0..3 {
        for network in &mut *networks {
            assert_eq!(get(network), Vec::<Vec<u8>>::new());
        }
    }
}

#[test]
fn frames_go_to_all_and_then_to_one() {
    let folder = Folder::new("frames");
    let [mut one, mut two, mut three] = [1, 2, 3].map(|number| folder.join(number));
    settle(&mut [&mut one, &mut two, &mut three]);
    for network in [&one, &two, &three] {
        assert_eq!(network.others.len(), 2);
    }
    let now = Duration::from_secs(1);
    let call = frame(ALL, 1, b"who is there?");
    one.send(&call, now);
    assert_eq!(wait(&mut two), Some(call.clone()));
    assert_eq!(wait(&mut three), Some(call));
    // Now they know where the first card is.
    let answer = frame(card(1), 2, b"two");
    two.send(&answer, now);
    assert_eq!(wait(&mut one), Some(answer));
    assert!(get(&mut three).is_empty());
    let unknown = frame(card(9), 1, b"nine");
    one.send(&unknown, now);
    assert_eq!(wait(&mut two), Some(unknown.clone()));
    assert_eq!(wait(&mut three), Some(unknown));

    // Something moves, so they look soon; later less often.
    let soon = one.next_event().unwrap() - one.moved;
    assert!(soon <= Duration::from_millis(60), "{soon:?}");

    drop(two);
    let last = frame(ALL, 3, b"still here");
    three.send(&last, now);
    assert_eq!(wait(&mut one), Some(last));
    assert!(get(&mut one).is_empty());
    assert_eq!((one.others.len(), folder.files().len()), (1, 4));
    // It comes back.
    let mut two = folder.join(2);
    settle(&mut [&mut one, &mut two, &mut three]);
    assert_eq!((one.others.len(), two.others.len()), (2, 2));
    drop((one, two, three));
    assert!(folder.files().is_empty());
}

#[test]
fn different_folders_are_different_networks() {
    let (folder, other) = (Folder::new("this"), Folder::new("that"));
    let (mut one, mut two) = (folder.join(1), other.join(2));
    one.send(&frame(ALL, 1, b"hello"), Duration::ZERO);
    settle(&mut [&mut one, &mut two]);
    assert!(one.others.is_empty() && two.others.is_empty());
}

#[test]
fn strangers_stay_outside() {
    let folder = Folder::new("strangers");
    let mut one = folder.join(1);
    let address = one.door.as_ref().unwrap().listener.local_addr().unwrap();
    let connect = || {
        let stream = TcpStream::connect(address).unwrap();
        // Later, macOS refuses this if the other side closed it.
        let time = Some(Duration::from_secs(5));
        stream.set_read_timeout(time).unwrap();
        stream
    };
    let is_closed = |stream: &mut TcpStream| match stream.read(&mut [0]) {
        Ok(count) => count == 0,
        Err(error) => !matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut),
    };

    let mut wrong = connect();
    wrong.write_all(&[7; 32]).unwrap();
    wrong.write_all(&[0, 14]).unwrap();
    wrong.write_all(&frame(ALL, 7, b"")).unwrap();
    let mut silent: Vec<_> = (0..6).map(|_| connect()).collect();
    silent[0].write_all(&[1; 31]).unwrap();
    settle(&mut [&mut one]);
    assert!(one.others.is_empty());
    assert!(is_closed(&mut wrong));
    let strangers = |one: &Between| one.door.as_ref().unwrap().strangers.len();
    assert_eq!(strangers(&one), MAX_STRANGERS);
    // Their time is over, and then that of the last two.
    for left in [2, 0] {
        thread::sleep(TIME_FOR_SECRET + Duration::from_millis(100));
        settle(&mut [&mut one]);
        assert_eq!(strangers(&one), left);
    }
    assert!(silent.iter_mut().all(is_closed));

    // Who knows the secret comes in, also in two parts.
    let secret = one.door.as_ref().unwrap().secret;
    let mut known = connect();
    known.write_all(&secret[..9]).unwrap();
    settle(&mut [&mut one]);
    known.write_all(&secret[9..]).unwrap();
    settle(&mut [&mut one]);
    assert_eq!(one.others.len(), 1);
    // But only for as long as it makes sense.
    known.write_all(&[0xff, 0xff, 1, 2, 3]).unwrap();
    settle(&mut [&mut one]);
    assert!(one.others.is_empty() && is_closed(&mut known));
}

#[test]
fn secrets_are_compared() {
    let secret = [5; 32];
    assert!(is_equal(&secret, &secret));
    let mut other = secret;
    other[31] = 4;
    assert!(!is_equal(&other, &secret));
    assert!(!is_equal(&secret[..31], &secret));
    let folder = Folder::new("secrets");
    let [one, two] = [1, 2].map(|number| folder.join(number).door.unwrap().secret);
    assert_ne!(one, two);
}

#[cfg(unix)]
#[test]
fn only_the_user_reads_the_secret() {
    use std::os::unix::fs::PermissionsExt;
    let folder = Folder::new("rights");
    let _one = folder.join(1);
    let rights = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(rights(&folder.0), 0o700);
    for file in folder.files() {
        assert_eq!(rights(&folder.0.join(file)), 0o600);
    }
}

#[test]
fn nobody_visits_the_dead() {
    let folder = Folder::new("dead");
    fs::create_dir_all(&folder.0).unwrap();
    // Another program has the port of a machine that crashed.
    let other = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    other.set_nonblocking(true).unwrap();
    let port = other.local_addr().unwrap().port();
    fs::write(alive_file(&folder.0, port), "").unwrap();
    fs::write(secret_file(&folder.0, port), [3; 32]).unwrap();
    fs::write(folder.0.join("notes.txt"), "").unwrap();
    let one = folder.join(1);
    assert!(one.others.is_empty());
    assert!(other.accept().is_err());
    assert!(!alive_file(&folder.0, port).exists());
    assert_eq!(folder.files().len(), 3);
}

#[test]
fn a_machine_that_stands_still_holds_nobody_up() {
    let folder = Folder::new("paused");
    let [mut one, mut two] = [1, 2].map(|number| folder.join(number));
    settle(&mut [&mut one, &mut two]);
    let full = frame(ALL, 1, &[7; MAX_FRAME_BYTES - ETHERNET_HEADER]);
    const COUNT: usize = 20_000;
    let start = Instant::now();
    for _ in 0..COUNT {
        one.send(&full, Duration::ZERO);
    }
    assert!(start.elapsed() < Duration::from_secs(10));
    assert_eq!(one.others[0].unsent.len(), MAX_WAITING);
    let mut count = 0;
    while let Some(frame) = {
        one.work(Duration::ZERO);
        let frames = get(&mut two);
        assert!(frames.iter().all(|frame| *frame == full));
        count += frames.len();
        frames.into_iter().next()
    } {
        assert_eq!(frame.len(), MAX_FRAME_BYTES);
    }
    assert!((MAX_WAITING..COUNT).contains(&count), "{count}");
    let next = frame(ALL, 1, b"again");
    one.send(&next, Duration::ZERO);
    assert_eq!(wait(&mut two), Some(next));
}

#[test]
fn each_guest_gets_its_address_from_its_own_machine() {
    let folder = Folder::new("dhcp");
    let [mut one, mut two] = [7, 8].map(|number| folder.join(number));
    settle(&mut [&mut one, &mut two]);
    let mut request = vec![0; 240];
    request[..3].copy_from_slice(&[1, 1, 6]);
    request[28..34].copy_from_slice(&card(7));
    request[236..].copy_from_slice(&[99, 130, 83, 99]);
    request.extend([53, 1, 1, 255]);
    let datagram = Udp {
        from: 68,
        to: 67,
        data: &request,
    };
    let packet = datagram.build([0; 4], [255; 4]);
    let discover = Ethernet {
        to: ALL,
        from: card(7),
        kind: TYPE_IP,
        data: &packet,
    };
    one.send(&discover.build(), Duration::ZERO);
    let offer = one.receive(Duration::ZERO).unwrap();
    let packet = Ipv4::parse(&offer[ETHERNET_HEADER..]).unwrap();
    let answer = Udp::parse(&packet).unwrap().data;
    assert_eq!(answer[16..20], [10, 0, 3, 7]);
    // Neither a way out nor a server for names
    let options = &answer[240..];
    assert!(
        options
            .windows(6)
            .any(|part| part == [1, 4, 255, 255, 255, 0])
    );
    let mut at = 0;
    while options[at] != 255 {
        assert!(![3, 6].contains(&options[at]));
        at += 2 + usize::from(options[at + 1]);
    }

    // The server has a card, and nothing for it reaches the other guest.
    let ask = |address: [u8; 4]| {
        let mut data = vec![0, 1, 8, 0, 6, 4, 0, 1];
        data.extend(card(7));
        data.extend([10, 0, 3, 7]);
        data.extend([0; 6]);
        data.extend(address);
        [&ALL[..], &card(7), &[8, 6], &data].concat()
    };
    one.send(&ask([10, 0, 3, 254]), Duration::ZERO);
    let reply = one.receive(Duration::ZERO).unwrap();
    assert_eq!(reply[6..12], gateway::GATEWAY_MAC);
    one.send(&frame(gateway::GATEWAY_MAC, 7, b"?"), Duration::ZERO);
    assert!(get(&mut two).is_empty());
    // The guests find each other by themselves.
    let question = ask([10, 0, 3, 8]);
    one.send(&question, Duration::ZERO);
    assert_eq!(wait(&mut two), Some(question));
    // Nobody else can speak as the server.
    let mut false_server = frame(ALL, 0, b"I am the server");
    false_server[6..12].copy_from_slice(&gateway::GATEWAY_MAC);
    one.send(&false_server, Duration::ZERO);
    assert!(get(&mut two).is_empty());
}

#[test]
fn a_network_has_room_for_some_machines() {
    let folder = Folder::new("full");
    let mut all: Vec<_> = (0..MAX_MEMBERS)
        .map(|number| folder.join(number as u8))
        .collect();
    let one_more = Between::join(&folder.0, 99);
    assert!(one_more.err().unwrap().to_string().contains("16 machines"));
    let mut all: Vec<_> = all.iter_mut().collect();
    settle(&mut all);
    for network in &all {
        assert_eq!(network.others.len(), MAX_MEMBERS - 1);
    }
}

#[test]
fn waiting_frames_are_saved() {
    let folder = Folder::new("state");
    let [mut one, mut two] = [1, 2].map(|number| folder.join(number));
    settle(&mut [&mut one, &mut two]);
    let frames = [b"one", b"two"].map(|text| frame(ALL, 1, text));
    for frame in &frames {
        one.send(frame, Duration::ZERO);
    }
    for _ in 0..500 {
        two.work(Duration::ZERO);
        if two.waiting.len() == 2 {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(two.receive(Duration::ZERO).as_ref(), Some(&frames[0]));
    let state = vblub_state::save(&two);
    drop(two);
    let mut two = folder.join(2);
    vblub_state::restore(&mut two, &state).unwrap();
    assert_eq!(two.next_event(), Some(Duration::ZERO));
    assert_eq!(two.receive(Duration::ZERO).as_ref(), Some(&frames[1]));
    // It is in the network again.
    let hello = frame(ALL, 2, b"back");
    two.send(&hello, Duration::ZERO);
    assert_eq!(wait(&mut one), Some(hello));

    // Alone, it has only its own server.
    let mut alone = Between::alone(1);
    alone.send(&frames[0], Duration::ZERO);
    assert_eq!(
        (alone.receive(Duration::ZERO), alone.next_event()),
        (None, None)
    );
}
