//! Keeps this computer away from the real disk of a machine, through Disk
//! Arbitration, a part of macOS that asks programs before it mounts a volume.
//!
//! macOS would mount the disk as soon as somebody plugs it in or asks for it, and
//! writes to it at once. The guest would then find other contents than it knows.
//! No rights are needed to refuse. But an administrator can still mount it with
//! other programs, so a mount that happens anyway is noticed, too.
//!
//! All functions of macOS here are in plain C, in libraries that belong to it.

#![allow(unsafe_code, reason = "the interface of macOS is one of C")]

use super::guard::{DiskEvent, Watching};
use std::{
    ffi::{CStr, c_char, c_int, c_void},
    fmt, ptr,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

type Ref = *const c_void;
type Wake = Box<dyn Fn() + Send>;

#[derive(Default)]
struct State {
    /// The number in `disk4`, which its partitions have, too. While the machine waits
    /// for its disk, that of the one that came
    unit: Option<u32>,
    /// All disks of this size count, because one of them may be the right one.
    is_waiting: bool,
    /// In bytes
    size: u64,
    /// The name of the machine, for whoever wants to mount it
    machine: String,
    news: Vec<DiskEvent>,
    wake: Option<Wake>,
}

impl State {
    fn add(&mut self, news: DiskEvent) {
        if self.news.last() != Some(&news) {
            self.news.push(news);
        }
        if let Some(wake) = &self.wake {
            wake();
        }
    }
}

/// As long as this exists, nobody mounts the disk with the usual programs.
pub struct Watch {
    session: Ref,
    queue: Ref,
    state: Arc<Mutex<State>>,
}

// SAFETY: The session is only used by the functions that macOS calls on the queue,
// and by `drop`, which waits for them.
unsafe impl Send for Watch {}
// SAFETY: Nothing uses the session through a shared reference.
unsafe impl Sync for Watch {}

impl fmt::Debug for Watch {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("Watch").finish_non_exhaustive()
    }
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The number of `disk4` or of its partition `disk4s2`
fn unit_of(name: &str) -> Option<u32> {
    let digits = name.strip_prefix("disk")?;
    digits.split('s').next()?.parse().ok()
}

impl Watch {
    /// `machine` is its name.
    pub fn new(size: u64, machine: &str) -> Result<Self, String> {
        let state = Arc::new(Mutex::new(State {
            size,
            is_waiting: true,
            machine: machine.into(),
            ..State::default()
        }));
        // SAFETY: The arguments are those that the documentation wants. The state for
        // the functions is never freed, because nobody says when macOS calls them for
        // the last time; `drop` empties it.
        unsafe {
            let session = DASessionCreate(ptr::null());
            if session.is_null() {
                return Err("macOS does not say what happens to disks".into());
            }
            let context = Arc::into_raw(state.clone()).cast_mut().cast();
            let all = ptr::null();
            DARegisterDiskMountApprovalCallback(session, all, may_mount, context);
            DARegisterDiskAppearedCallback(session, all, appeared, context);
            DARegisterDiskDisappearedCallback(session, all, disappeared, context);
            let watched = kDADiskDescriptionWatchVolumePath;
            DARegisterDiskDescriptionChangedCallback(session, all, watched, changed, context);
            let queue = dispatch_queue_create(c"vblub.real-disk".as_ptr(), ptr::null());
            DASessionSetDispatchQueue(session, queue);
            Ok(Self {
                session,
                queue,
                state,
            })
        }
    }
}

impl Watching for Watch {
    fn protect(&self, name: &str) {
        let mut state = lock(&self.state);
        state.unit = unit_of(name);
        state.is_waiting = false;
    }

    fn wait(&self) {
        lock(&self.state).is_waiting = true;
    }

    fn set_wake(&self, wake: Box<dyn Fn() + Send>) {
        lock(&self.state).wake = Some(wake);
    }

    fn take(&self) -> Vec<DiskEvent> {
        std::mem::take(&mut lock(&self.state).news)
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        extern "C" fn nothing(_: *mut c_void) {}
        // Nothing is refused from here on.
        *lock(&self.state) = State::default();
        // SAFETY: Both came from `new`. No function runs on the queue after the
        // second line, and nobody uses them after the last ones.
        unsafe {
            DASessionSetDispatchQueue(self.session, ptr::null());
            dispatch_sync_f(self.queue, ptr::null_mut(), nothing);
            CFRelease(self.session);
            dispatch_release(self.queue);
        }
    }
}

/// # Safety
///
/// `context` has to be that of [`Watch::new`].
unsafe fn state<'a>(context: *mut c_void) -> MutexGuard<'a, State> {
    // SAFETY: It is never freed.
    lock(unsafe { &*context.cast::<Mutex<State>>() })
}

/// # Safety
///
/// `disk` has to be a disk of Disk Arbitration.
unsafe fn unit(disk: Ref) -> Option<u32> {
    // SAFETY: The text belongs to the disk, which lives longer than this function.
    unsafe {
        let name = DADiskGetBSDName(disk);
        (!name.is_null()).then(|| unit_of(CStr::from_ptr(name).to_str().ok()?))?
    }
}

/// The size of the whole disk that this is, or is a part of
///
/// # Safety
///
/// `disk` has to be a disk of Disk Arbitration.
unsafe fn whole_size(disk: Ref) -> Option<u64> {
    // SAFETY: What is copied is released, and the number belongs to the description.
    unsafe {
        let whole = DADiskCopyWholeDisk(disk);
        if whole.is_null() {
            return None;
        }
        let about = DADiskCopyDescription(whole);
        CFRelease(whole);
        if about.is_null() {
            return None;
        }
        let number = CFDictionaryGetValue(about, kDADiskDescriptionMediaSizeKey);
        let mut size = 0i64;
        let is_known =
            !number.is_null() && CFNumberGetValue(number, SINT64, (&raw mut size).cast()) != 0;
        CFRelease(about);
        is_known.then(|| u64::try_from(size).ok())?
    }
}

/// Whether it is mounted
///
/// # Safety
///
/// `disk` has to be a disk of Disk Arbitration.
unsafe fn has_place(disk: Ref) -> bool {
    // SAFETY: As above
    unsafe {
        let about = DADiskCopyDescription(disk);
        if about.is_null() {
            return false;
        }
        let place = CFDictionaryGetValue(about, kDADiskDescriptionVolumePathKey);
        CFRelease(about);
        !place.is_null()
    }
}

/// Returns null to allow it, or why not. The mount waits meanwhile, and so do those of
/// all other disks, so this must be quick.
extern "C" fn may_mount(disk: Ref, context: *mut c_void) -> Ref {
    // SAFETY: macOS calls it with what was registered.
    unsafe {
        let state = state(context);
        let is_ours = state.unit.is_some() && state.unit == unit(disk)
            || state.is_waiting && whole_size(disk) == Some(state.size);
        if !is_ours {
            return ptr::null();
        }
        let machine = &state.machine;
        let why = if state.is_waiting {
            format!("the machine {machine:?} in vBlub waits for a disk of this size")
        } else {
            format!("the machine {machine:?} in vBlub uses this disk")
        };
        let length = why.len() as isize;
        let text = CFStringCreateWithBytes(ptr::null(), why.as_ptr(), length, UTF8, 0);
        let refusal = DADissenterCreate(ptr::null(), EXCLUSIVE_ACCESS, text);
        if !text.is_null() {
            CFRelease(text);
        }
        refusal
    }
}

/// Also called for all disks that are there at the start
extern "C" fn appeared(disk: Ref, context: *mut c_void) {
    // SAFETY: As above
    unsafe {
        let mut state = state(context);
        // Only once for a disk with all its partitions
        if state.is_waiting && state.unit.is_none() && whole_size(disk) == Some(state.size) {
            state.unit = unit(disk);
            state.add(DiskEvent::Came);
        }
    }
}

extern "C" fn disappeared(disk: Ref, context: *mut c_void) {
    // SAFETY: As above
    unsafe {
        let mut state = state(context);
        if state.unit.is_some() && state.unit == unit(disk) {
            // At once, or one that comes back quickly would be missed.
            state.unit = None;
            state.is_waiting = true;
            state.add(DiskEvent::Gone);
        }
    }
}

extern "C" fn changed(disk: Ref, _: Ref, context: *mut c_void) {
    // SAFETY: As above
    unsafe {
        let mut state = state(context);
        if state.unit.is_some() && state.unit == unit(disk) {
            state.add(match has_place(disk) {
                true => DiskEvent::Mounted,
                false => DiskEvent::Unmounted,
            });
        }
    }
}

const UTF8: u32 = 0x0800_0100;
const SINT64: isize = 4;
/// `kDAReturnExclusiveAccess`
const EXCLUSIVE_ACCESS: c_int = 0xf8da_0004_u32 as c_int;

type Approve = extern "C" fn(Ref, *mut c_void) -> Ref;
type Tell = extern "C" fn(Ref, *mut c_void);
type TellChange = extern "C" fn(Ref, Ref, *mut c_void);

#[link(name = "DiskArbitration", kind = "framework")]
unsafe extern "C" {
    static kDADiskDescriptionMediaSizeKey: Ref;
    static kDADiskDescriptionVolumePathKey: Ref;
    static kDADiskDescriptionWatchVolumePath: Ref;

    fn DASessionCreate(allocator: Ref) -> Ref;
    fn DASessionSetDispatchQueue(session: Ref, queue: Ref);
    fn DARegisterDiskMountApprovalCallback(
        session: Ref,
        only: Ref,
        call: Approve,
        context: *mut c_void,
    );
    fn DARegisterDiskAppearedCallback(session: Ref, only: Ref, call: Tell, context: *mut c_void);
    fn DARegisterDiskDisappearedCallback(session: Ref, only: Ref, call: Tell, context: *mut c_void);
    fn DARegisterDiskDescriptionChangedCallback(
        session: Ref,
        only: Ref,
        keys: Ref,
        call: TellChange,
        context: *mut c_void,
    );
    fn DADiskGetBSDName(disk: Ref) -> *const c_char;
    fn DADiskCopyWholeDisk(disk: Ref) -> Ref;
    fn DADiskCopyDescription(disk: Ref) -> Ref;
    fn DADissenterCreate(allocator: Ref, status: c_int, text: Ref) -> Ref;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(value: Ref);
    fn CFDictionaryGetValue(dictionary: Ref, key: Ref) -> Ref;
    fn CFNumberGetValue(number: Ref, kind: isize, value: *mut c_void) -> u8;
    fn CFStringCreateWithBytes(
        allocator: Ref,
        bytes: *const u8,
        length: isize,
        encoding: u32,
        is_external: u8,
    ) -> Ref;
}

// In the library that every program has
unsafe extern "C" {
    fn dispatch_queue_create(name: *const c_char, attributes: Ref) -> Ref;
    fn dispatch_sync_f(queue: Ref, context: *mut c_void, call: extern "C" fn(*mut c_void));
    fn dispatch_release(queue: Ref);
}
