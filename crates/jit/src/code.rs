//! Memory for generated code.

use std::{io, ptr};

/// A fixed area that can be written and executed. Code is only added at the
/// end; [`CodeBuffer::truncate`] drops everything behind a position.
pub struct CodeBuffer {
    start: *mut u8,
    capacity: usize,
    used: usize,
    /// Something was written since the last `make_visible`.
    is_changed: bool,
}

// SAFETY: the area belongs to this object alone.
unsafe impl Send for CodeBuffer {}

impl CodeBuffer {
    /// The system provides the memory when it is first written.
    pub fn new(capacity: usize) -> io::Result<Self> {
        Ok(Self {
            start: allocate(capacity)?,
            capacity,
            used: 0,
            is_changed: false,
        })
    }

    pub fn used(&self) -> usize {
        self.used
    }

    pub fn free(&self) -> usize {
        self.capacity - self.used
    }

    pub fn address(&self, offset: usize) -> *const u8 {
        assert!(offset <= self.capacity);
        self.start.wrapping_add(offset)
    }

    /// # Panics
    /// If there is not enough room.
    pub fn append(&mut self, code: &[u8]) {
        assert!(code.len() <= self.free(), "no room for code");
        // SAFETY: the target is inside the area, which nothing else refers to.
        unsafe { ptr::copy_nonoverlapping(code.as_ptr(), self.start.add(self.used), code.len()) }
        self.used += code.len();
        self.is_changed = true;
    }

    /// Overwrites four bytes, the distance of a jump. Not to be called while
    /// another thread executes the code.
    pub fn patch(&mut self, offset: usize, value: i32) {
        assert!(offset + 4 <= self.used);
        // SAFETY: the target is inside the used part of the area.
        unsafe { ptr::write_unaligned(self.start.add(offset).cast(), value) }
        self.is_changed = true;
    }

    /// Makes sure that the processor runs the code that was written last, and
    /// nothing that it read from the same place before. The thread that wrote the
    /// code calls this before it runs any of it.
    ///
    /// By Intel's manual (volume 3, "Handling Self- and Cross-Modifying Code") a
    /// jump to the new code would be enough. But on GitHub's virtual machines with
    /// a Xeon 8573C, 20 of 688 runs of a test ran old bytes after `memcpy` had
    /// copied the new ones with `rep movsb`, and 0 of 688 when it did not. With
    /// this, 0 of 639 failed, and 13 of 639 without. Whether the processor or the
    /// virtual machine is to blame is not known.
    ///
    /// `cpuid` serializes, which is the other way that the manual allows.
    pub fn make_visible(&mut self) {
        if std::mem::take(&mut self.is_changed) {
            // The answer does not matter.
            std::arch::x86_64::__cpuid(0);
        }
    }

    pub fn truncate(&mut self, used: usize) {
        assert!(used <= self.used);
        self.used = used;
    }
}

impl Drop for CodeBuffer {
    fn drop(&mut self) {
        // SAFETY: `allocate` returned this area, and nobody runs its code when
        // its owner goes away.
        unsafe { release(self.start, self.capacity) }
    }
}

#[cfg(unix)]
fn allocate(bytes: usize) -> io::Result<*mut u8> {
    #[cfg(target_os = "macos")]
    const FLAGS: i32 = libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_JIT;
    #[cfg(not(target_os = "macos"))]
    const FLAGS: i32 = libc::MAP_PRIVATE | libc::MAP_ANON;
    let access = libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC;
    // SAFETY: a new mapping at an address that the system chooses.
    let start = unsafe { libc::mmap(ptr::null_mut(), bytes, access, FLAGS, -1, 0) };
    if start == libc::MAP_FAILED {
        Err(io::Error::last_os_error())
    } else {
        Ok(start.cast())
    }
}

#[cfg(unix)]
unsafe fn release(start: *mut u8, bytes: usize) {
    // SAFETY: the caller passes an area from `allocate`.
    unsafe { libc::munmap(start.cast(), bytes) };
}

#[cfg(windows)]
fn allocate(bytes: usize) -> io::Result<*mut u8> {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc,
    };
    let kind = MEM_COMMIT | MEM_RESERVE;
    // SAFETY: a new area at an address that the system chooses.
    let start = unsafe { VirtualAlloc(ptr::null(), bytes, kind, PAGE_EXECUTE_READWRITE) };
    if start.is_null() {
        Err(io::Error::last_os_error())
    } else {
        Ok(start.cast())
    }
}

#[cfg(windows)]
unsafe fn release(start: *mut u8, _bytes: usize) {
    use windows_sys::Win32::System::Memory::{MEM_RELEASE, VirtualFree};
    // SAFETY: the caller passes an area from `allocate`.
    unsafe { VirtualFree(start.cast(), 0, MEM_RELEASE) };
}
