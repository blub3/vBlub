//! Watches the machine's picture on a thread of its own, shows it to the
//! manager in a shared file, and stores single pictures. Also tells which kind
//! of mouse the guest understands, which can change as rarely as the size.

use crate::{control::Output, saved, usage::Counter};
use std::{
    io::Write,
    path::Path,
    sync::{
        Arc,
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use vblub_control::{Answer, ErrorKind, Event, picture::PictureWriter};
use vblub_machine::{Board, Picture, WatchedScreen};

const TIME_PER_PICTURE: Duration = Duration::from_millis(33);

/// Both are answered by the thread.
pub enum Request {
    Share { id: u64, folder: String },
    Take { id: u64, path: String },
}

enum Message {
    Request(Request),
    Moving(bool),
}

/// The thread, which ends with this
pub struct Screen {
    /// None only while this is dropped
    sender: Option<Sender<Message>>,
    thread: Option<JoinHandle<()>>,
}

impl Screen {
    pub fn watch(board: Arc<Board>, output: Output, work: Counter) -> Self {
        let (sender, receiver) = mpsc::channel();
        let watcher = Watcher {
            board,
            output,
            work,
            size: [0; 2],
            is_relative: false,
            shared: None,
            watched: WatchedScreen::default(),
        };
        Self {
            sender: Some(sender),
            thread: Some(thread::spawn(move || watcher.run(&receiver))),
        }
    }

    fn send(&self, message: Message) {
        if let Some(sender) = &self.sender {
            // The thread only ends when the sender is gone.
            _ = sender.send(message);
        }
    }

    pub fn request(&self, request: Request) {
        self.send(Message::Request(request));
    }

    /// Tells whether the machine runs, so that the picture can change.
    pub fn set_moving(&self, moving: bool) {
        self.send(Message::Moving(moving));
    }
}

impl Drop for Screen {
    /// Waits for answers that are not written yet, and for the shared file to
    /// go away.
    fn drop(&mut self) {
        self.sender = None;
        if let Some(thread) = self.thread.take() {
            _ = thread.join();
        }
    }
}

struct Watcher {
    board: Arc<Board>,
    output: Output,
    /// How long this thread worked
    work: Counter,
    /// Width and height that the manager knows, 0 if the screen is off
    size: [usize; 2],
    /// The kind of mouse that the manager knows
    is_relative: bool,
    shared: Option<PictureWriter>,
    /// What `shared` shows
    watched: WatchedScreen,
}

impl Watcher {
    fn run(mut self, messages: &Receiver<Message>) {
        let mut moving = false;
        loop {
            let message = if moving {
                messages.recv_timeout(TIME_PER_PICTURE)
            } else {
                messages.recv().map_err(|_| RecvTimeoutError::Disconnected)
            };
            match message {
                Ok(Message::Moving(now)) => moving = now,
                Ok(Message::Request(Request::Share { id, folder })) => {
                    let answer = self.share(&folder);
                    self.output.answer(id, answer);
                }
                Ok(Message::Request(Request::Take { id, path })) => {
                    let answer = self.take(&path);
                    self.output.answer(id, answer);
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            // Also once after the machine paused
            let start = Instant::now();
            self.refresh();
            self.work.add_work(start);
        }
    }

    fn refresh(&mut self) {
        let size = if let Some(shared) = &mut self.shared {
            let is_new = self.board.watch_screen(&mut self.watched);
            let picture = self.watched.picture();
            if is_new {
                shared.show(picture.width, &picture.pixels);
            }
            [picture.width, picture.height]
        } else {
            self.board.screen_size().unwrap_or_default()
        };
        if size != self.size {
            self.size = size;
            let [width, height] = size.map(|length| length as u32);
            self.output.event(Event::PictureSize { width, height });
        }
        let mut relative = false;
        self.board
            .use_pointer(|pointer| relative = pointer.is_relative());
        if relative != self.is_relative {
            self.is_relative = relative;
            self.output.event(Event::PointerKind { relative });
        }
    }

    fn share(&mut self, folder: &str) -> Answer {
        // The new file is empty until the picture is different.
        self.shared = None;
        self.watched = WatchedScreen::default();
        let writer = match PictureWriter::new(Path::new(folder)) {
            Ok(writer) => writer,
            Err(error) => {
                let message = format!("cannot share the picture in {folder}: {error}");
                return Answer::error(ErrorKind::Failed, message);
            }
        };
        let Some(path) = writer.path().to_str().map(String::from) else {
            return Answer::error(ErrorKind::Failed, "the path is not Unicode");
        };
        self.shared = Some(writer);
        self.refresh();
        Answer::PictureShared { path }
    }

    fn take(&self, path: &str) -> Answer {
        let mut picture = Picture::default();
        if !self.board.read_screen(&mut picture) {
            return Answer::error(ErrorKind::NotNow, "the screen is off");
        }
        let (width, height) = (picture.width as u32, picture.height as u32);
        let mut data = format!("P6\n{width} {height}\n255\n").into_bytes();
        for pixel in &picture.pixels {
            let [_, colours @ ..] = pixel.to_be_bytes();
            data.extend(colours);
        }
        match saved::replace(path, |file| file.write_all(&data)) {
            Ok(()) => Answer::PictureTaken { width, height },
            Err(message) => Answer::Error {
                kind: ErrorKind::Failed,
                message,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io, sync::Mutex};
    use vblub_control::{MachineMessage, parse_machine_message};
    use vblub_machine::{Machine, TIME_BASE_HZ};
    use vblub_ppc::Bus;

    /// What was written so far
    #[derive(Clone, Default)]
    struct Lines(Arc<Mutex<Vec<u8>>>);

    impl Write for Lines {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Lines {
        fn take(&self) -> Vec<MachineMessage> {
            let bytes = std::mem::take(&mut *self.0.lock().unwrap());
            let lines = bytes.split_inclusive(|byte| *byte == b'\n');
            lines
                .map(|line| parse_machine_message(line.trim_ascii_end()).unwrap())
                .collect()
        }
    }

    /// Tells the mouse at the second port of the USB controller to use the simple
    /// protocol of firmwares, as Mac OS 9 does.
    fn choose_simple_protocol(machine: &mut Machine) {
        const REGISTERS: u32 = 0x9000_0000;
        const ENDPOINT: u32 = 0x2000;
        const TRANSFER: u32 = 0x3000;
        const PACKET: u32 = 0x4000;
        let write = |address: u32, value: u32| {
            machine
                .board
                .write_u32(address, value.swap_bytes())
                .unwrap();
        };
        for (register, value) in [(0x10, REGISTERS), (4, 2)] {
            write(0xf280_0000, 1 << 13 | register);
            write(0xf2c0_0000, value);
        }
        // The request, its transfer and the answer without contents
        write(PACKET, 0x0b21);
        write(PACKET + 4, 0);
        let transfers = [
            [2 << 24, PACKET, TRANSFER + 16, PACKET + 7],
            [2 << 19 | 3 << 24, 0, TRANSFER + 32, 0],
        ];
        for (place, value) in (TRANSFER..).step_by(4).zip(transfers.concat()) {
            write(place, value);
        }
        let endpoint = [64 << 16, TRANSFER + 32, TRANSFER, 0];
        for (place, value) in (ENDPOINT..).step_by(4).zip(endpoint) {
            write(place, value);
        }
        // Runs, resets the port, and has something to send.
        for (register, value) in [
            (0x18, 0x1000),
            (4, 2 << 6 | 1 << 4),
            (0x58, 1 << 4),
            (0x20, ENDPOINT),
            (8, 2),
        ] {
            write(REGISTERS + register, value);
        }
        for _ in 0..3 {
            machine.advance_time(TIME_BASE_HZ / 1000);
        }
    }

    #[test]
    fn manager_learns_which_mouse_the_guest_understands() {
        let mut machine = Machine::new(1 << 20, &[0; 4]).unwrap();
        let lines = Lines::default();
        let mut watcher = Watcher {
            board: machine.board.clone(),
            output: Output::new(lines.clone()),
            work: Counter::default(),
            size: [0; 2],
            is_relative: false,
            shared: None,
            watched: WatchedScreen::default(),
        };
        watcher.refresh();
        assert_eq!(lines.take(), []);
        // Another system can start after the first.
        for relative in [true, false] {
            if relative {
                choose_simple_protocol(&mut machine);
            } else {
                machine.restart();
            }
            watcher.refresh();
            let event = MachineMessage::Event(Event::PointerKind { relative });
            assert_eq!(lines.take(), [event]);
            // Once each
            watcher.refresh();
            assert_eq!(lines.take(), []);
        }
    }
}
