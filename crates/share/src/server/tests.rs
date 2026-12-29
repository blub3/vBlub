use super::*;
use crate::{
    folder::{self, Entry, Id, Info, OpenPart, Part, Space},
    memory::{MemoryFolder, random_bytes},
};

fn request(command: u8, id: u16, data: &[u8]) -> Vec<u8> {
    let mut all = vec![0, command];
    all.extend(id.to_be_bytes());
    all.extend([0; 4]);
    all.extend((data.len() as u32).to_be_bytes());
    all.extend([0; 4]);
    all.extend(data);
    all
}

const LOGIN: &[u8] = b"\x12\x06AFP2.2\x0fNo User Authent";

struct Client(Box<dyn Stream>);

impl Client {
    fn send(&mut self, mut data: &[u8]) {
        let start = Instant::now();
        while !data.is_empty() {
            match self.0.write(data) {
                Ok(count) => data = &data[count..],
                Err(error) => assert_eq!(error.kind(), ErrorKind::WouldBlock),
            }
            assert!(start.elapsed() < Duration::from_secs(20));
        }
    }

    /// None if the server has ended the connection
    fn bytes(&mut self, count: usize) -> Option<Vec<u8>> {
        let start = Instant::now();
        let mut data = vec![0; count];
        let mut filled = 0;
        while filled < count {
            match self.0.read(&mut data[filled..]) {
                Ok(0) => return None,
                Ok(count) => filled += count,
                Err(error) => {
                    assert_eq!(error.kind(), ErrorKind::WouldBlock);
                    thread::sleep(Duration::from_millis(1));
                }
            }
            assert!(start.elapsed() < Duration::from_secs(20));
        }
        Some(data)
    }

    /// The next answer: number of the request, result and data
    fn answer(&mut self) -> Option<(u8, u16, i32, Vec<u8>)> {
        let header = self.bytes(HEADER)?;
        let number = |at: usize| u32::from_be_bytes(header[at..at + 4].try_into().unwrap());
        assert_eq!(header[0], 1);
        let id = u16::from_be_bytes([header[2], header[3]]);
        let data = self.bytes(number(8) as usize)?;
        Some((header[1], id, number(4) as i32, data))
    }

    fn log_in(server: &mut Server) -> Self {
        let mut client = Self(server.accept());
        client.send(&request(OPEN_SESSION, 1, &[1, 4, 0, 0, 4, 0]));
        let (_, _, code, options) = client.answer().unwrap();
        assert_eq!((code, &options[..]), (0, &[0, 4, 0, 2, 0, 0][..]));
        client.send(&request(COMMAND, 2, LOGIN));
        assert_eq!(client.answer(), Some((COMMAND, 2, 0, vec![])));
        client
    }
}

fn server() -> Server {
    Server::new(Box::new(MemoryFolder::sample())).unwrap()
}

#[test]
fn everybody_can_ask_for_the_status() {
    let mut client = Client(server().accept());
    // Leopard sends two bytes, Mac OS 9 none.
    for data in [&[0x0f, 0][..], &[]] {
        client.send(&request(GET_STATUS, 7, data));
        let (command, id, code, status) = client.answer().unwrap();
        assert_eq!((command, id, code), (GET_STATUS, 7, 0));
        let place = |at: usize| usize::from(u16::from_be_bytes([status[at], status[at + 1]]));
        let text = |at: usize| &status[at + 1..][..status[at].into()];
        assert_eq!(text(place(0)), b"vBlub");
        assert_eq!(status[place(2)], 1);
        assert_eq!(text(place(2) + 1), b"AFP2.2");
        assert_eq!(status[place(4)], 1);
        assert_eq!(text(place(4) + 1), b"No User Authent");
        // No picture; the flags, the name again, and the two places after it
        assert_eq!((place(6), place(8)), (0, 0x20));
        assert_eq!(text(10), b"vBlub");
        assert_eq!(place(16), 0);
        assert_eq!(status[place(18)..], [1, 6, 1, 10, 0, 2, 4]);
    }
}

#[test]
fn requests_can_come_in_any_pieces() {
    let mut client = Client::log_in(&mut server());
    let volumes = request(COMMAND, 9, &[16]);
    for byte in &volumes {
        client.send(&[*byte]);
    }
    assert_eq!(client.answer().unwrap().1, 9);
    // Many at once are answered in their order.
    let many: Vec<u8> = (100..150)
        .flat_map(|id| request(COMMAND, id, &[16]))
        .collect();
    let mut rest = &many[..];
    for id in 100..150 {
        while let Ok(count @ 1..) = client.0.write(rest) {
            rest = &rest[count..];
        }
        assert_eq!(client.answer().unwrap().1, id);
    }
    // An answer to a tickle has no answer, nor has a tickle.
    client.send(&[&[1][..], &request(TICKLE, 1, &[])[1..]].concat());
    client.send(&request(TICKLE, 1, &[]));
    client.send(&request(COMMAND, 10, &[99]));
    assert_eq!(client.answer(), Some((COMMAND, 10, -5024, vec![])));
    client.send(&request(CLOSE_SESSION, 11, &[]));
    assert_eq!(client.answer(), None);
}

#[test]
fn a_guest_that_fetches_nothing_has_to_wait() {
    let mut server = server();
    let mut client = Client::log_in(&mut server);
    client.send(&request(COMMAND, 3, b"\x18\x00\x00\x20\x06Shared"));
    let open = [
        &[26, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0, 1, 2, 8][..],
        b"3 MB.bin",
    ]
    .concat();
    client.send(&request(COMMAND, 4, &open));
    client.answer().unwrap();
    assert_eq!(client.answer(), Some((COMMAND, 4, 0, vec![0, 0, 0, 1])));
    let read = [&[27, 0, 0, 1, 0, 0, 0, 0, 0, 16, 0, 0, 0, 0][..]].concat();
    let read = request(COMMAND, 5, &read);
    let mut taken = 0;
    // It takes no more after a while, and goes on when something was fetched.
    for _ in 0..100 {
        match client.0.write(&read) {
            Ok(HEADER) => {
                assert_eq!(client.0.write(&read[HEADER..]).ok(), Some(14));
                taken += 1;
            }
            Ok(_) => panic!("more than a header"),
            Err(error) => {
                assert_eq!(error.kind(), ErrorKind::WouldBlock);
                break;
            }
        }
    }
    assert_eq!(taken, MAX_WAITING);
    for _ in 0..taken {
        assert_eq!(client.answer().unwrap().3.len(), 256 << 10);
    }
    client.send(&read);
    assert!(client.answer().is_some());
}

#[test]
fn a_new_login_ends_the_old_one() {
    let mut server = server();
    let mut old = Client::log_in(&mut server);
    // Asking is no login.
    let mut other = Client(server.accept());
    other.send(&request(GET_STATUS, 1, &[]));
    other.answer().unwrap();
    old.send(&request(COMMAND, 3, &[16]));
    assert!(old.answer().is_some());
    let mut new = Client::log_in(&mut server);
    assert_eq!(old.answer(), None);
    new.send(&request(COMMAND, 3, &[16]));
    assert!(new.answer().is_some());
    // A connection that ends takes nothing with it.
    drop((old, other));
    new.send(&request(COMMAND, 4, &[16]));
    assert!(new.answer().is_some());
    // Nor does the server, as long as somebody is connected.
    drop(server);
    new.send(&request(COMMAND, 5, &[16]));
    assert!(new.answer().is_some());
}

#[test]
fn what_makes_no_sense_ends_the_connection() {
    let mut server = server();
    // A command before the session
    let mut client = Client(server.accept());
    assert!(client.0.write(&request(COMMAND, 1, LOGIN)).is_ok());
    let error = client.0.write(LOGIN).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidData);
    // A request that is too long
    let mut client = Client::log_in(&mut server);
    let mut long = request(COMMAND, 1, &[]);
    long[8..12].copy_from_slice(&((MAX_REQUEST + MAX_COMMAND) as u32 + 1).to_be_bytes());
    let error = client.0.write(&long).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidData);
    let random = random_bytes(200_000);
    for start in 0..200 {
        let mut client = Client(server.accept());
        let mut rest = &random[start * 1000..][..1000];
        while let Ok(count @ 1..) = client.0.write(rest) {
            rest = &rest[count..];
        }
        _ = client.0.read(&mut [0; 1000]);
    }
    // The server is still there.
    Client::log_in(&mut server);
}

#[test]
fn the_server_asks_whether_the_guest_is_there() {
    let server = server();
    let mut connection = Connection::new(9, server.jobs.clone());
    connection.is_open = true;
    connection.spoken = Instant::now().checked_sub(TICKLE_TIME).unwrap();
    let mut room = [0; 100];
    assert_eq!(connection.read(&mut room).unwrap(), HEADER);
    assert_eq!(room[..HEADER], request(TICKLE, 1, &[]));
    assert!(connection.read(&mut room).is_err());
}

/// A disk that does not answer until the test says so
struct SlowFolder {
    folder: MemoryFolder,
    go_on: Receiver<()>,
}

impl Folder for SlowFolder {
    fn info(&mut self, id: Id) -> folder::Result<Info> {
        // An error means that it never waits again.
        _ = self.go_on.recv();
        self.folder.info(id)
    }

    fn look_up(&mut self, folder: Id, name: &[u8]) -> folder::Result<Id> {
        self.folder.look_up(folder, name)
    }

    fn list(&mut self, folder: Id) -> folder::Result<Vec<Entry>> {
        self.folder.list(folder)
    }

    fn open(&mut self, file: Id, part: Part) -> folder::Result<Box<dyn OpenPart>> {
        self.folder.open(file, part)
    }

    fn space(&mut self) -> folder::Result<Space> {
        self.folder.space()
    }
}

#[test]
fn many_connections_do_not_fill_the_memory() {
    let (go_on, waits) = channel();
    let (sender, jobs) = channel();
    let waiting = Arc::new(AtomicUsize::new(0));
    let mut server = Server {
        jobs: Jobs {
            sender,
            waiting: waiting.clone(),
        },
        connections: 0,
    };
    // What goes to the thread passes here, to be counted.
    let (counted, inbox) = channel();
    let folder = SlowFolder {
        folder: MemoryFolder::sample(),
        go_on: waits,
    };
    let worker = thread::spawn({
        let waiting = waiting.clone();
        move || work(Box::new(folder), &inbox, &waiting)
    });
    let pass = |total: &mut usize| {
        for job in jobs.try_iter() {
            *total += 1;
            counted.send(job).unwrap();
        }
    };
    let mut total = 0;
    let long = request(WRITE, 3, &vec![16; MAX_REQUEST]);
    let mut taken = 0;
    for _ in 0..300 {
        let mut client = Client(server.accept());
        client.send(&request(GET_STATUS, 1, &[]));
        assert!(client.answer().is_some());
        client.send(&request(OPEN_SESSION, 1, &[]));
        assert!(client.answer().is_some());
        // It sends as much as it can and goes without waiting for an answer.
        let mut all = request(COMMAND, 2, LOGIN);
        for _ in 0..MAX_WAITING {
            all.extend(&long);
        }
        let mut rest = &all[..];
        while let Ok(count @ 1..) = client.0.write(rest) {
            rest = &rest[count..];
        }
        taken += usize::from(rest.len() < all.len());
        drop(client);
        pass(&mut total);
        assert!(waiting.load(Ordering::Relaxed) <= MAX_WAITING);
    }
    // The thread can finish a login before the first wait, which makes room.
    assert!((1..10).contains(&taken), "{taken}");
    assert!(total <= 3 * MAX_WAITING, "{total}");

    // The disk is back. Everything that waited is done, and all ends arrived:
    // a new guest finds a server that works.
    drop(go_on);
    let start = Instant::now();
    while waiting.load(Ordering::Relaxed) > 0 {
        assert!(start.elapsed() < Duration::from_secs(20));
        thread::sleep(Duration::from_millis(1));
    }
    let mut client = Client(server.accept());
    client.send(&request(OPEN_SESSION, 1, &[]));
    client.answer().unwrap();
    client.send(&request(COMMAND, 2, LOGIN));
    pass(&mut total);
    assert_eq!(client.answer(), Some((COMMAND, 2, 0, vec![])));
    drop(client);
    drop(server);
    pass(&mut total);
    drop(counted);
    worker.join().unwrap();
}
