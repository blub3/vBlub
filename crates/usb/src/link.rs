//! One socket between the manager and its helper. Each message is one line of text
//! and arrives whole; one of them brings the open file of the device along.

use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    io::retry_on_intr,
    net::{
        AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
        SendAncillaryMessage, SendFlags, SocketFlags, SocketType, recvmsg, sendmsg, socketpair,
    },
};
use std::{
    io::{self, IoSlice, IoSliceMut},
    mem::MaybeUninit,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    time::{Duration, Instant},
};

pub struct Link(OwnedFd);

pub struct Message {
    pub text: String,
    pub file: Option<OwnedFd>,
}

/// So many bytes of a message arrive. The rest of a longer one is lost.
pub const LONGEST: usize = 1024;

impl Link {
    /// Neither end is handed on to other programs by accident.
    pub fn pair() -> io::Result<(Self, OwnedFd)> {
        let (ours, theirs) = socketpair(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )?;
        Ok((Self(ours), theirs))
    }

    pub fn new(socket: OwnedFd) -> Self {
        Self(socket)
    }

    pub fn socket(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }

    /// Whether the other side has it open. A side that ended has not, however it ended.
    pub fn is_open(&self) -> bool {
        let mut look = [PollFd::new(&self.0, PollFlags::empty())];
        let ends = PollFlags::HUP | PollFlags::ERR | PollFlags::NVAL;
        // A signal can interrupt this, too, although it does not wait.
        let result = retry_on_intr(|| poll(&mut look, Some(&Timespec::default())));
        result.is_ok() && !look[0].revents().intersects(ends)
    }

    /// Waits so long for a message, or for the end of the other side. Whether there is
    /// one of both.
    pub fn has_news(&self, longest: Duration) -> bool {
        let start = Instant::now();
        loop {
            let mut look = [PollFd::new(&self.0, PollFlags::IN)];
            let rest = longest.saturating_sub(start.elapsed());
            match poll(&mut look, Timespec::try_from(rest).ok().as_ref()) {
                // A signal came. That says nothing about the other side.
                Err(rustix::io::Errno::INTR) => {}
                result => return result.is_ok_and(|count| count > 0),
            }
        }
    }

    pub fn say(&self, text: &str) -> io::Result<()> {
        self.send(text, &[])
    }

    pub fn pass(&self, text: &str, file: &OwnedFd) -> io::Result<()> {
        self.send(text, &[file.as_fd()])
    }

    fn send(&self, text: &str, files: &[BorrowedFd]) -> io::Result<()> {
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut extra = SendAncillaryBuffer::new(&mut space);
        if !files.is_empty() && !extra.push(SendAncillaryMessage::ScmRights(files)) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let text = [IoSlice::new(text.as_bytes())];
        sendmsg(&self.0, &text, &mut extra, SendFlags::NOSIGNAL)?;
        Ok(())
    }

    /// Waits. `None`: the other side is gone, whatever became of it.
    pub fn hear(&self) -> Option<Message> {
        let mut bytes = [0; LONGEST];
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut extra = RecvAncillaryBuffer::new(&mut space);
        let length = loop {
            let mut text = [IoSliceMut::new(&mut bytes)];
            match recvmsg(&self.0, &mut text, &mut extra, RecvFlags::CMSG_CLOEXEC) {
                Err(rustix::io::Errno::INTR) => {}
                Err(_) => return None,
                Ok(received) => break received.bytes,
            }
        };
        let mut file = None;
        for message in extra.drain() {
            if let RecvAncillaryMessage::ScmRights(files) = message {
                file = files.last();
            }
        }
        if length == 0 {
            return None;
        }
        let text = String::from_utf8_lossy(&bytes[..length]).trim().into();
        Some(Message { text, file })
    }
}

#[test]
fn a_file_changes_hands() {
    use std::{
        fs::File,
        io::{Read, Write},
    };
    let _starts = crate::STARTS.read();
    let (ours, theirs) = Link::pair().unwrap();
    let theirs = Link::new(theirs);
    let (mut reader, writer) = io::pipe().unwrap();
    assert!(!ours.has_news(Duration::from_millis(1)));
    theirs.say(&"x".repeat(LONGEST)).unwrap();
    assert_eq!(ours.hear().unwrap().text.len(), LONGEST);
    theirs.say("first\n").unwrap();
    theirs.pass("second", &writer.into()).unwrap();
    assert!(ours.is_open());
    assert!(ours.has_news(Duration::ZERO));
    drop(theirs);
    assert!(!ours.is_open());
    let first = ours.hear().unwrap();
    assert_eq!((first.text.as_str(), first.file.is_none()), ("first", true));
    let second = ours.hear().unwrap();
    assert_eq!(second.text, "second");
    let mut file = File::from(second.file.unwrap());
    file.write_all(b"x").unwrap();
    // The last copy
    drop(file);
    let mut text = String::new();
    reader.read_to_string(&mut text).unwrap();
    assert_eq!(text, "x");
    assert!(ours.hear().is_none());
    assert!(ours.say("nobody").is_err());
}

/// The C library tells all threads with a signal when one of them wants to become another
/// user. That interrupts whatever waits.
#[test]
fn a_signal_does_not_end_the_waiting() {
    use std::sync::atomic::{AtomicBool, Ordering};
    if rustix::process::geteuid().is_root() {
        return;
    }
    let _starts = crate::STARTS.read();
    let (ours, theirs) = Link::pair().unwrap();
    let is_over = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !is_over.load(Ordering::Relaxed) {
                assert!(crate::kernel::become_user(1, 1).is_err());
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        let (start, longest) = (Instant::now(), Duration::from_millis(300));
        let has_news = ours.has_news(longest);
        let waited = start.elapsed();
        // Before anything can panic, or the other thread would go on for ever
        is_over.store(true, Ordering::Relaxed);
        assert!(!has_news && waited >= longest, "{waited:?}");
    });
    drop(theirs);
    assert!(ours.has_news(Duration::from_secs(60)));
}
