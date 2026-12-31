//! The sandbox of macOS

use crate::{Needs, Network, Protection, ShaderFolder};
use rustix::fs::{Mode, OFlags, getpath, open};
use std::{
    ffi::{CStr, CString, OsStr, c_char, c_int},
    fmt::Write,
    fs, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr,
};

// In libSystem, but in no header. Chromium and Firefox use it, too.
unsafe extern "C" {
    /// `parameters` are names and values in turn, and a null pointer at the end.
    fn sandbox_init_with_parameters(
        profile: *const c_char,
        flags: u64,
        parameters: *const *const c_char,
        error: *mut *mut c_char,
    ) -> c_int;
    fn sandbox_free_error(error: *mut c_char);
    /// From now on, this process has its own folder for caches and for temporary
    /// files, with this name in those of the user. WebKit uses it, too.
    fn _set_user_dir_suffix(name: *const c_char) -> bool;
}

/// What every program needs. Apple's own list, `system.sb`, is private, and
/// allows more: all of these are from a list of what was refused.
const BASE: &str = r#"(version 1)
(deny default)
; Whoever knows a complete path can ask whether something is there, but neither
; read it nor list a folder. Following links needs it.
(allow file-read-metadata)
(allow file-read* file-map-executable
  (subpath "/System/Library/Frameworks")
  (subpath "/System/Library/PrivateFrameworks")
  (subpath "/System/Cryptexes")
  (subpath "/System/Volumes/Preboot/Cryptexes")
  (subpath "/Library/Apple/System/Library/Frameworks")
  (subpath "/Library/Apple/System/Library/PrivateFrameworks")
  (subpath "/usr/lib"))
(allow file-read*
  (literal "/")
  (literal "/dev/random")
  (literal "/dev/urandom")
  (literal "/private/etc/localtime")
  (subpath "/System/Library/CoreServices/SystemVersion.bundle")
  (literal "/System/Library/CoreServices/SystemVersion.plist")
  (subpath "/private/var/db/dyld")
  (subpath "/private/var/db/timezone")
  (subpath "/usr/share/icu")
  (subpath "/usr/share/zoneinfo.default"))
(allow file-read* file-write-data (literal "/dev/null"))
(allow file-read* file-write-data file-ioctl (literal "/dev/dtracehelper"))
(allow signal (target self))
(allow process-info* (target self))
(allow sysctl-read
  (sysctl-name-prefix "hw.")
  (sysctl-name-prefix "machdep.cpu.")
  (sysctl-name-prefix "kern.os")
  (sysctl-name-prefix "kern.secure")
  (sysctl-name "kern.hostname" "kern.version" "kern.usrstack64" "kern.argmax"
    "kern.maxfilesperproc" "kern.hv_vmm_present" "kern.boottime" "kern.clockrate"
    "sysctl.proc_cputype" "vm.loadavg"))
(allow ipc-posix-shm-read* (ipc-posix-name "apple.shm.notification_center"))
(allow mach-lookup
  (global-name "com.apple.logd")
  (global-name "com.apple.system.logger")
  (global-name "com.apple.system.notification_center")
  (global-name "com.apple.system.opendirectoryd.libinfo"))
"#;

const OUTSIDE: &str = r#"
; Names, and the networks that this computer is in
(allow network-outbound (literal "/private/var/run/mDNSResponder"))
(allow file-read* (literal "/private/etc/hosts") (literal "/private/etc/services")
  (literal "/private/etc/resolv.conf") (literal "/private/var/run/resolv.conf"))
(allow sysctl-read (sysctl-name-prefix "net.routetable"))
(allow network-outbound (remote ip "*:*"))
(allow network-bind network-inbound (local udp "*:*"))
(deny network-outbound (remote ip "localhost:*"))
"#;

const SPEAKERS: &str = r#"
(allow mach-lookup
  (global-name "com.apple.audio.audiohald")
  (global-name "com.apple.audio.AudioComponentRegistrar"))
(allow iokit-open (iokit-user-client-class "IOAudioEngineUserClient"))
(allow ipc-posix-shm-read* ipc-posix-shm-write-data (ipc-posix-name-regex #"^AudioIO"))
(allow file-read* file-map-executable
  (subpath "/System/Library/Components")
  (subpath "/System/Library/Extensions")
  (subpath "/Library/Audio/Plug-Ins/HAL"))
"#;

const GRAPHICS: &str = r#"
(allow file-read* file-map-executable
  (subpath "/System/Library/Extensions")
  (subpath "/Library/GPUBundles"))
(allow iokit-open
  (iokit-connection "IOAccelerator")
  (iokit-user-client-class "IOSurfaceRootUserClient" "IOAccelerationUserClient"
    "AGPMClient" "AppleGraphicsControlClient"))
(allow mach-lookup
  (global-name "com.apple.cvmsServ")
  (global-name "com.apple.CARenderServer")
  (global-name "com.apple.CoreDisplay.master")
  (xpc-service-name "com.apple.MTLCompilerService"))
"#;

/// The rules as text. The paths are not in it, because their characters could be
/// read as rules; they come as parameters, which nobody interprets.
#[derive(Default)]
struct Profile {
    text: String,
    parameters: Vec<CString>,
}

/// Which files a rule is for
#[derive(Clone, Copy)]
enum What {
    File,
    Below,
}

impl Profile {
    fn new(needs: &Needs) -> Result<Self, String> {
        let mut profile = Self {
            text: BASE.into(),
            parameters: Vec::new(),
        };
        for path in &needs.read {
            profile.allow("file-read*", What::File, path)?;
        }
        for path in &needs.read_below {
            profile.allow("file-read*", What::Below, path)?;
        }
        for path in &needs.libraries {
            profile.allow("file-read* file-map-executable", What::File, path)?;
        }
        for path in &needs.change {
            profile.allow("file-read* file-write-data", What::File, path)?;
        }
        for path in &needs.replace {
            profile.allow_creating(What::File, path)?;
            // For storing the change of a name, somebody has to open the folder.
            if let Some(folder) = folder_of(path) {
                profile.allow("file-read-data", What::File, folder)?;
            }
        }
        for path in &needs.create_in {
            // Also the folder itself, to list it and to store new names.
            profile.allow("file-read*", What::Below, path)?;
            profile.allow_creating(What::Below, path)?;
        }
        for path in &needs.change_below {
            profile.allow("file-read*", What::Below, path)?;
            profile.allow_changing(path)?;
        }
        profile.allow_network(&needs.network);
        if needs.speakers {
            profile.text.push_str(SPEAKERS);
        }
        if needs.graphics {
            profile.text.push_str(GRAPHICS);
            // Without a folder, it is only slower.
            if let Some(folder) = needs.shaders.as_ref().and_then(own_cache) {
                profile.allow_folders(&folder)?;
            }
        }
        Ok(profile)
    }

    /// Returns the name of a parameter with this value.
    fn parameter(&mut self, value: CString) -> String {
        let place = self.parameters.iter().position(|known| *known == value);
        let place = place.unwrap_or_else(|| {
            self.parameters.push(value);
            self.parameters.len() - 1
        });
        format!("PATH{place}")
    }

    fn filters(&mut self, what: What, path: &Path) -> Result<Vec<String>, String> {
        let kind = match what {
            What::File => "literal",
            What::Below => "subpath",
        };
        let filter = |path| format!("({kind} (param \"{}\"))", self.parameter(path));
        Ok(real_paths(path)?.into_iter().map(filter).collect())
    }

    fn allow(&mut self, operations: &str, what: What, path: &Path) -> Result<(), String> {
        for filter in self.filters(what, path)? {
            _ = writeln!(self.text, "(allow {operations} {filter})");
        }
        Ok(())
    }

    /// Only ordinary files: the manager or the next start could follow a link.
    fn allow_creating(&mut self, what: What, path: &Path) -> Result<(), String> {
        for filter in self.filters(what, path)? {
            _ = writeln!(
                self.text,
                "(allow file-read* file-write-create file-write-data file-write-unlink \
                 (require-all {filter} (vnode-type REGULAR-FILE)))"
            );
            // Somebody else can have put a link in the place of a file. It has to go, or
            // the file could never be written.
            if matches!(what, What::File) {
                _ = writeln!(
                    self.text,
                    "(allow file-write-unlink (require-all {filter} (vnode-type SYMLINK)))"
                );
            }
        }
        Ok(())
    }

    /// Files and folders with their dates, rights and attributes, but no links, which
    /// could lead somebody else out of the folder.
    ///
    /// Nobody has run this on a Mac yet. If a call of `vblub-share` is refused, such as
    /// the one that clones a file, the guest cannot write; nothing gets lost.
    fn allow_changing(&mut self, path: &Path) -> Result<(), String> {
        for filter in self.filters(What::Below, path)? {
            _ = writeln!(
                self.text,
                "(allow file-write-create file-write-data file-write-unlink file-write-mode \
                 file-write-owner file-write-times file-write-xattr \
                 (require-all {filter} \
                 (require-any (vnode-type REGULAR-FILE) (vnode-type DIRECTORY))))"
            );
        }
        // The folder itself stays where it is.
        for filter in self.filters(What::File, path)? {
            _ = writeln!(self.text, "(deny file-write-unlink {filter})");
        }
        Ok(())
    }

    /// Metal makes folders of its own in its cache.
    fn allow_folders(&mut self, path: &Path) -> Result<(), String> {
        for filter in self.filters(What::Below, path)? {
            _ = writeln!(
                self.text,
                "(allow file-read* {filter})\n\
                 (allow file-write-create file-write-data file-write-mode file-write-unlink \
                 (require-all {filter} \
                 (require-any (vnode-type REGULAR-FILE) (vnode-type DIRECTORY))))"
            );
        }
        Ok(())
    }

    fn allow_network(&mut self, network: &Network) {
        if network.outside {
            self.text.push_str(OUTSIDE);
        }
        let text = &mut self.text;
        // The last fitting rule counts.
        if network.this_computer {
            text.push_str(
                "(allow network-outbound (remote ip \"localhost:*\"))\n\
                 (allow network-bind network-inbound (local ip \"localhost:*\"))\n",
            );
        }
        // Before listening, somebody looks whether another program does.
        for port in network.listen.iter().chain(&network.reach) {
            _ = writeln!(
                text,
                "(allow network-outbound (remote ip \"localhost:{port}\"))"
            );
        }
        let place = if network.listen_to_others {
            "*"
        } else {
            "localhost"
        };
        for port in &network.listen {
            _ = writeln!(
                text,
                "(allow network-bind network-inbound (local ip \"{place}:{port}\"))"
            );
        }
    }

    fn apply(&self) -> Result<(), String> {
        let text = CString::new(self.text.as_str()).expect("no zero in the rules");
        let names = (0..self.parameters.len()).map(|n| format!("PATH{n}"));
        let names: Vec<_> = names
            .map(|name| CString::new(name).expect("letters and digits"))
            .collect();
        let mut pointers = Vec::new();
        for (name, value) in names.iter().zip(&self.parameters) {
            pointers.extend([name.as_ptr(), value.as_ptr()]);
        }
        pointers.push(ptr::null());
        let mut error = ptr::null_mut();
        // SAFETY: all strings end with a zero and live until the call returns,
        // and the list ends with a null pointer.
        let result = unsafe {
            sandbox_init_with_parameters(text.as_ptr(), 0, pointers.as_ptr(), &mut error)
        };
        if result == 0 {
            return Ok(());
        }
        if error.is_null() {
            return Err("macOS gave no reason".into());
        }
        // SAFETY: if there is an error, it is a string that has to be given back.
        let message = unsafe {
            let message = CStr::from_ptr(error).to_string_lossy().trim().to_string();
            sandbox_free_error(error);
            message
        };
        Err(message)
    }
}

/// The name is long, so that nobody else has the same one.
fn name_of(shaders: &ShaderFolder) -> String {
    format!("io.github.blub3.vblub.machine-{}", shaders.number())
}

/// Gives this process its own folder for caches, and returns it. The user's one
/// has the shaders of all programs, which load them without a doubt.
fn own_cache(shaders: &ShaderFolder) -> Option<PathBuf> {
    let name = name_of(shaders);
    let suffix = CString::new(name.as_str()).expect("letters and digits");
    // SAFETY: the name ends with a zero, and the system copies it.
    if !unsafe { _set_user_dir_suffix(suffix.as_ptr()) } {
        return None;
    }
    // Asking also makes the folder, which would not be possible later, and the
    // system remembers the answer.
    cache_folder().filter(|folder| folder.ends_with(name))
}

pub fn remove_shaders(shaders: &ShaderFolder) -> io::Result<()> {
    let folder = cache_folder().ok_or(io::ErrorKind::NotFound)?;
    let folder = folder.join(name_of(shaders));
    match folder.symlink_metadata() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        // Follows no links
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(folder),
        Ok(_) => Err(io::Error::other("it is not a folder")),
        Err(error) => Err(error),
    }
}

fn cache_folder() -> Option<PathBuf> {
    let mut path = vec![0; 1024];
    // SAFETY: it writes at most as much as there is room.
    let length = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_CACHE_DIR,
            path.as_mut_ptr().cast(),
            path.len(),
        )
    };
    // With the zero at the end
    path.truncate(length.checked_sub(1).filter(|_| length <= path.len())?);
    Some(PathBuf::from(OsStr::from_bytes(&path)))
}

/// The folder that a file is in
fn folder_of(path: &Path) -> Option<&Path> {
    let folder = path.parent()?;
    // A name alone is in the current folder.
    Some(if folder.as_os_str().is_empty() {
        Path::new(".")
    } else {
        folder
    })
}

/// The path of a file as the system compares it: without links, and with the
/// name as it was given when the file was created. A disk that does not
/// distinguish between capital letters, or between two ways to write an accent,
/// also opens it by other names.
fn stored_path(path: &Path) -> Option<CString> {
    // Opening a pipe must not wait.
    let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
    getpath(open(path, flags, Mode::empty()).ok()?).ok()
}

/// The paths that a rule needs for this file. More than one if it could be
/// replaced by one whose name is written differently, and none if not even its
/// folder is there.
fn real_paths(path: &Path) -> Result<Vec<CString>, String> {
    let mut paths: Vec<_> = stored_path(path).into_iter().collect();
    if let (Some(folder), Some(name)) = (folder_of(path), path.file_name())
        && let Some(folder) = stored_path(folder)
    {
        let folder = PathBuf::from(OsStr::from_bytes(folder.as_bytes()));
        let path = folder.join(name).into_os_string();
        let path = CString::new(path.as_bytes());
        paths.push(path.map_err(|_| format!("the name {} is not possible", name.display()))?);
    }
    paths.dedup();
    Ok(paths)
}

pub fn enter(needs: &Needs) -> Protection {
    let result = Profile::new(needs).and_then(|profile| profile.apply());
    match result {
        Err(reason) => Protection::None(reason),
        Ok(()) if needs.network.this_computer => Protection::Part(
            "machines that share a network find each other on this computer, so other \
             programs that wait for connections there can be reached, too"
                .into(),
        ),
        Ok(()) => Protection::Full,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{env, os::unix::fs::symlink, process::Command};

    const NUMBER: &str = "VBLUB_SHADERS";

    /// In another process, because there is no way out of a sandbox
    fn run(shaders: &ShaderFolder) {
        let output = Command::new(env::current_exe().unwrap())
            .args(["--exact", "seatbelt::tests::keeps_shaders", "--nocapture"])
            .env(NUMBER, shaders.number())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        let errors = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{text}\n{errors}");
    }

    /// Not a test, but the process for the one below
    #[test]
    fn keeps_shaders() {
        let Ok(number) = env::var(NUMBER) else {
            return;
        };
        let of_user = cache_folder().unwrap();
        let of_all = of_user.join("com.apple.metal");
        let trial = format!("vblub-test-{number}");
        // Without the sandbox, all of this is possible.
        fs::write(of_user.join(&trial), "").unwrap();
        fs::remove_file(of_user.join(&trial)).unwrap();
        fs::read_dir(&of_user).unwrap();

        let shaders = ShaderFolder::new(&number);
        let needs = Needs {
            graphics: true,
            shaders,
            ..Needs::default()
        };
        assert_eq!(enter(&needs), Protection::Full);
        let own = cache_folder().unwrap();
        assert_eq!(own.parent(), Some(&*of_user));

        let shaders = own.join("com.apple.metal");
        fs::create_dir_all(&shaders).unwrap();
        let kept = shaders.join("kept");
        if !kept.exists() {
            fs::write(shaders.join("new"), "shader").unwrap();
            fs::rename(shaders.join("new"), &kept).unwrap();
        }
        assert_eq!(fs::read(&kept).unwrap(), b"shader");
        assert_eq!(fs::read_dir(&shaders).unwrap().count(), 1);

        symlink("/", shaders.join("link")).unwrap_err();
        fs::read_dir(&of_user).unwrap_err();
        fs::write(of_user.join(&trial), "").unwrap_err();
        fs::create_dir(of_user.join(&trial)).unwrap_err();
        fs::write(of_all.join(&trial), "").unwrap_err();
    }

    #[test]
    fn each_machine_has_its_own_shaders() {
        let of_user = cache_folder().unwrap();
        // One of the two is never used, so nobody may touch it.
        let numbers = [1, 2].map(|n| format!("{n:016x}{:016x}", std::process::id()));
        let [one, two] = numbers.map(|number| ShaderFolder::new(&number).unwrap());
        let [folder, other] = [&one, &two].map(|shaders| of_user.join(name_of(shaders)));
        fs::create_dir(&other).unwrap();
        run(&one);
        run(&one);
        assert!(folder.join("com.apple.metal/kept").exists());
        one.remove().unwrap();
        one.remove().unwrap();
        assert!(!folder.exists());
        assert!(other.exists());
        // Not through a link
        symlink(&other, &folder).unwrap();
        one.remove().unwrap_err();
        assert!(other.exists());
        fs::remove_file(folder).unwrap();
        two.remove().unwrap();
        assert!(!other.exists());
    }

    #[test]
    fn only_numbers_name_folders() {
        let right = "0123456789abcdef".repeat(2);
        assert!(ShaderFolder::new(&right).is_some());
        for wrong in [
            "",
            "../..",
            &right[1..],
            &right.to_uppercase(),
            &format!("{right}0"),
        ] {
            assert_eq!(ShaderFolder::new(wrong), None);
        }
        assert_eq!(ShaderFolder::new(&right.replace('0', "/")), None);
    }
}
