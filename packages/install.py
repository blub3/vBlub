#!/usr/bin/env python3
"""Installs vBlub on Linux for you alone, from the unpacked package that this file is in.

    ./install.py          installs vBlub, or puts this version in the place of an older one
    ./install.py remove   takes away what this program installed, and nothing else

It needs no password and changes nothing for others. It never touches your machines and settings. It makes:

    ~/.local/share/vblub-app/VERSION    the package; the version before stays, too
    ~/.local/share/vblub-app/current    a link to the version that counts
    ~/.local/bin/vblub-manager          links to files in there: the command, the entry
    ~/.local/share/applications/...     in the menu, and its icon
    ~/.local/share/icons/hicolor/...

If XDG_DATA_HOME is set, that is the place instead of ~/.local/share.
"""

import argparse
import ctypes
import errno
import fcntl
import hashlib
import os
import re
import shlex
import subprocess
import sys
import tempfile
from contextlib import contextmanager
from pathlib import Path

NAME = "io.github.blub3.vblub"
PROGRAMS = ["vblub-app", "vblub", "vblub-manager", "vblub-usb"]
# For giving USB devices of this computer to machines. Only an administrator can install that,
# with the first of these files, which vBlub shows when somebody needs it.
USB = ["usb-helper.sh", f"{NAME}.policy"]
USB_HELPER = Path("/usr/lib/vblub/vblub-usb")
# Written by make.py, in the form that sha256sum reads. The first line has the version.
LIST = "files.txt"
# The only file of a version that is not in the package: it has the path of the program.
ENTRY = "installed.desktop"
UNFINISHED = "new-"
# What vblub-app only looks for when it opens its window, and the packages of Debian, Ubuntu and Mint
WINDOW = {
    "libX11.so.6": "libx11-6",
    "libX11-xcb.so.1": "libx11-xcb1",
    "libXcursor.so.1": "libxcursor1",
    "libXi.so.6": "libxi6",
    "libxkbcommon.so.0": "libxkbcommon0",
    "libxkbcommon-x11.so.0": "libxkbcommon-x11-0",
    "libwayland-client.so.0": "libwayland-client0",
    "libvulkan.so.1": "libvulkan1",
}
# The drivers for Vulkan say in folders with this name where they are.
DRIVERS = "vulkan/icd.d"


class Problem(Exception):
    """Something that the user can read"""


class Places:
    def __init__(self):
        home, data = (Path(os.environ.get(name, "")) for name in ["HOME", "XDG_DATA_HOME"])
        if not home.is_absolute():
            raise Problem("HOME does not say where your home folder is")
        # vBlub itself ignores others, too.
        data = data if data.is_absolute() else home / ".local" / "share"
        if re.search(r"[\0-\x1f\x7f]", str(data)):
            raise Problem(f"the path {str(data)!r} cannot be in a menu")
        self.app = data / "vblub-app"
        self.current = self.app / "current"
        self.icons = data / "icons" / "hicolor"
        # Through "current", so that an update changes all of them at the same moment
        self.links = {
            home / ".local" / "bin" / "vblub-manager": self.current / "vblub-manager",
            data / "applications" / f"{NAME}.desktop": self.current / ENTRY,
            self.icons / "256x256" / "apps" / f"{NAME}.png": self.current / "menu" / f"{NAME}.png",
        }
        self.machines = data / "vblub"

    def version(self):
        """The folder of the version that counts"""
        return self.app / os.readlink(self.current) if self.current.is_symlink() else None

    def versions(self):
        """All folders that this program made, also those that it could not finish"""
        def is_own(path):
            # An interrupted removal can leave an empty one.
            is_empty = re.search(r"-[0-9a-f]{8}(-\d+)?$", path.name) and not any(path.iterdir())
            return path.name.startswith(UNFINISHED) or (path / LIST).is_file() or is_empty

        return [path for path in self.app.iterdir() if path.is_dir() and not path.is_symlink() and is_own(path)]


def in_shell(path):
    return shlex.quote(str(path))


def is_there(path):
    """Also for a link that leads nowhere"""
    return os.path.lexists(path)


def flush(path):
    """Waits until the disk has it, so that a power failure cannot mix old and new."""
    file = os.open(path, os.O_RDONLY)
    try:
        os.fsync(file)
    finally:
        os.close(file)


def write(path, data, mode=0o644):
    path.write_bytes(data)
    path.chmod(mode)
    flush(path)


def read_list(folder):
    """The version, and the checksum of each file"""
    try:
        first, *lines = (folder / LIST).read_text(encoding="utf-8").splitlines()
    except (OSError, ValueError) as error:
        raise Problem(f"this is not the whole package: {folder / LIST} cannot be read ({error})") from None
    version = re.fullmatch(r"# vBlub ([0-9A-Za-z.-]+)", first)
    files = dict(reversed(line.split("  ", 1)) for line in lines if "  " in line)
    needed = [*PROGRAMS, *USB, f"menu/{NAME}.desktop", f"menu/{NAME}.png"]
    is_inside = all(not Path(name).is_absolute() and ".." not in Path(name).parts for name in files)
    if not version or len(files) != len(lines) or not is_inside or not files.keys() >= set(needed):
        raise Problem(f"{folder / LIST} is damaged")
    return version[1], files


def quoted(path):
    """For "Exec=": first the quotes of a command, then the escapes of any text"""
    text = re.sub(r'(["`$\\])', r"\\\1", str(path)).replace("%", "%%")
    return f'"{text}"'.replace("\\", "\\\\")


def entry(places, template):
    program = places.current / "vblub-app"
    # With TryExec, no menu shows it while the program is missing.
    lines = f"TryExec={str(program).replace(chr(92), chr(92) * 2)}\nExec={quoted(program)}\n"
    text, count = re.subn(r"^Exec=.*\n", lambda _: lines, template.decode(), flags=re.MULTILINE)
    if count != 1:
        raise Problem("the entry for the menu is damaged")
    return text.encode()


def read_file(folder, name, checksum):
    try:
        data = (folder / name).read_bytes()
    except OSError as error:
        raise Problem(f"{folder / name} cannot be read ({error.strerror})") from None
    if hashlib.sha256(data).hexdigest() != checksum:
        raise Problem(f"{folder / name} is damaged")
    return data


def is_whole(places, folder, files):
    """Whether a folder has a version with all files as they were"""
    try:
        data = {name: read_file(folder, name, checksum) for name, checksum in files.items()}
        is_entry_right = (folder / ENTRY).read_bytes() == entry(places, data[f"menu/{NAME}.desktop"])
        return is_entry_right and all(os.access(folder / name, os.X_OK) for name in PROGRAMS)
    except (OSError, Problem):
        return False


def copy(places, package, files):
    """Copies the package into an unfinished folder. The list comes first, for `remove_version`."""
    folder = Path(tempfile.mkdtemp(prefix=UNFINISHED, dir=places.app))
    try:
        write(folder / LIST, (package / LIST).read_bytes())
        for name, checksum in files.items():
            data = read_file(package, name, checksum)
            path = folder / name
            path.parent.mkdir(parents=True, exist_ok=True)
            write(path, data, 0o755 if name in [*PROGRAMS, "install.py"] else 0o644)
        template = read_file(folder, f"menu/{NAME}.desktop", files[f"menu/{NAME}.desktop"])
        write(folder / ENTRY, entry(places, template))
        folder.chmod(0o755)
        for path in [path for path in folder.rglob("*") if path.is_dir()] + [folder]:
            flush(path)
        try_programs(folder)
        return folder
    except BaseException:
        remove_version(folder)
        raise


def try_programs(folder):
    for name in PROGRAMS:
        command = [folder / name, "--help"]
        try:
            result = subprocess.run(command, stdin=subprocess.DEVNULL, capture_output=True, timeout=60, check=False)
        except (OSError, subprocess.TimeoutExpired) as error:
            if isinstance(error, PermissionError) and os.statvfs(folder).f_flag & os.ST_NOEXEC:
                error = f"no program may start from the disk with {folder.parent}, because it was mounted with noexec"
            raise Problem(f"{name} does not start on this computer: {error}") from None
        if result.returncode != 0:
            reason = result.stderr.decode(errors="replace").strip() or f"it ended with {result.returncode}"
            raise Problem(f"{name} does not start on this computer: {reason}")


def other_usb_helper(folder):
    """The one that an administrator installed for USB devices, if this version cannot use it: "older"
    also for one that does not say what it is, or "newer" """
    if not USB_HELPER.is_file():
        return None
    answers = []
    for program in [USB_HELPER, folder / USB_HELPER.name]:
        try:
            result = subprocess.run([program, "--version"], stdin=subprocess.DEVNULL, capture_output=True, timeout=60)
            answers.append(result.stdout)
        except (OSError, subprocess.TimeoutExpired):
            answers.append(None)
    if answers[0] == answers[1]:
        return None
    theirs = re.fullmatch(rb"vblub-usb helper (\d+)\s*", answers[0] or b"")
    ours = re.search(r"^version=(\d+)$", (folder / USB[0]).read_text(), re.MULTILINE)
    return "newer" if theirs and ours and int(theirs[1]) > int(ours[1]) else "older"


def missing_for_window():
    """What the window needs and this computer does not have, with the packages"""
    missing = {}
    for library, package in WINDOW.items():
        try:
            ctypes.CDLL(library)
        except OSError:
            missing[library] = package
    folders = os.environ.get("XDG_DATA_DIRS", "").split(":") + ["/etc", "/usr/share", "/usr/local/share"]
    if not any(folder and any(Path(folder, DRIVERS).glob("*.json")) for folder in folders):
        missing["a graphics driver with Vulkan"] = "mesa-vulkan-drivers"
    return missing


def try_links(places):
    """Before anything is copied, because nothing works without them"""
    link = places.app / f"{UNFINISHED}current"
    link.unlink(missing_ok=True)
    try:
        link.symlink_to("nowhere")
    except OSError as error:
        if error.errno not in [errno.EPERM, errno.EOPNOTSUPP, errno.ENOSYS]:
            raise
        reason = "its file system has no links; FAT and exFAT, for example, have none"
        raise Problem(f"vBlub cannot be installed in {places.app}: {reason}") from None
    link.unlink()


def remove_version(folder):
    """Removes the files that this program wrote. The list goes last, so that this can start again
    after an interruption. Returns whether nothing of others was in there."""
    try:
        names = [line.split("  ", 1)[1] for line in (folder / LIST).read_text().splitlines() if "  " in line]
    except FileNotFoundError:
        names = []
    for path in [folder / name for name in [*names, ENTRY]]:
        # The end of the list can be missing.
        if path.is_file() or path.is_symlink():
            path.unlink()
    inner = {parent for name in names for parent in Path(name).parents} - {Path(".")}
    for name in sorted(inner, key=lambda name: len(name.parts), reverse=True):
        remove_empty(folder / name)
    (folder / LIST).unlink(missing_ok=True)
    return remove_empty(folder)


def remove_empty(folder):
    try:
        folder.rmdir()
    except FileNotFoundError:
        pass
    except OSError:
        return False
    return True


def clean(places, keep):
    for folder in places.versions():
        if folder not in keep and not remove_version(folder):
            print(f"Left alone, because it has files that are not from vBlub: {folder}")


def refuse_if_running(places):
    app = os.path.realpath(places.app)
    found = []
    for number in filter(str.isdecimal, os.listdir("/proc")):
        try:
            program = os.readlink(f"/proc/{number}/exe")
        except OSError:
            # Gone, or of another user
            continue
        if program.startswith(app + "/"):
            found.append(f"{os.path.basename(program)} (process {number})")
    if found:
        hint = ""
        if any(name.startswith("vblub-manager") for name in found):
            hint = " An AI assistant that uses vBlub keeps vblub-manager open until its session ends."
        raise Problem(f"vBlub is running: {', '.join(found)}. Close it first.{hint}")


def open_lock(places, path):
    """Another install.py can remove the folder at any moment, also right after it was made here."""
    for _ in range(100):
        try:
            places.app.mkdir(parents=True, exist_ok=True)
            return open(path, "ab")
        except (FileNotFoundError, FileExistsError) as error:
            problem = error
    # Nobody removes it that often: something else is there, such as a link that leads nowhere.
    raise problem


def is_still(path, file):
    """Whether an open file is the one with this path"""
    try:
        return os.path.samestat(os.stat(path), os.fstat(file.fileno()))
    except FileNotFoundError:
        return False


@contextmanager
def reserved(places):
    """Only one at a time"""
    path = places.app / "lock"
    while True:
        with open_lock(places, path) as file:
            try:
                fcntl.flock(file, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                raise Problem("another install.py is at work") from None
            # Somebody else may just have removed everything, with this file.
            if is_still(path, file):
                try:
                    yield
                finally:
                    if not places.current.is_symlink():
                        path.unlink()
                        remove_empty(places.app)
                return


def look_for_others(places):
    """Refuses to replace what somebody else made."""
    for link, target in places.links.items():
        if not is_there(link):
            continue
        old = os.readlink(link) if link.is_symlink() else ""
        # From a home folder that had another path
        is_left = old.endswith(str(target.relative_to(places.app.parent))) and not link.exists()
        if old != str(target) and not is_left:
            raise Problem(f"{link} is there already, and not from this program. Move it away first")
    if is_there(places.current) and not places.current.is_symlink():
        raise Problem(f"{places.current} is there already, and not from this program. Move it away first")


def switch(places, folder):
    """From here on, the new version counts."""
    new = places.app / f"{UNFINISHED}current"
    new.unlink(missing_ok=True)
    new.symlink_to(folder.name)
    new.replace(places.current)
    flush(places.app)


def install(places, package):
    if os.path.realpath(package).startswith(os.path.realpath(places.app) + "/"):
        raise Problem("this is the installed vBlub. Unpack a newer package and start install.py there")
    version, files = read_list(package)
    checksum = hashlib.sha256((package / LIST).read_bytes()).hexdigest()[:8]
    with reserved(places):
        look_for_others(places)
        refuse_if_running(places)
        try_links(places)
        old = places.version()
        # Two builds can have the same version. A damaged one is not repaired, but replaced.
        paths = (places.app / f"{version}-{checksum}{end}" for end in ["", *(f"-{number}" for number in range(2, 100))])
        folder = next(path for path in paths if not is_there(path) or is_whole(places, path, files))
        if not folder.exists():
            unfinished = copy(places, package, files)
            unfinished.rename(folder)
            flush(places.app)
        if folder != old:
            # Once more, because copying takes a while
            refuse_if_running(places)
            switch(places, folder)
        for link, target in places.links.items():
            if link.is_symlink() and os.readlink(link) == str(target):
                continue
            link.unlink(missing_ok=True)
            link.parent.mkdir(parents=True, exist_ok=True)
            link.symlink_to(target)
            if places.icons in link.parents:
                # Desktops look for new icons only if this folder is newer than their list of icons.
                os.utime(places.icons)
        # The version before can still continue machines that it saved.
        finished = [path for path in places.versions() if not path.name.startswith(UNFINISHED)]
        clean(places, finished if folder == old else [folder, old])
    if old is None:
        print(f"vBlub {version} is installed, and in the menu of your desktop.")
    elif old == folder:
        print(f"vBlub {version} was installed already.")
    else:
        print(f"vBlub {version} is installed. Your machines and settings are as before.")
        if old.exists():
            program = in_shell(old / "vblub-app")
            print(f"If a suspended machine does not continue, the version before can do it: {program}")
    command = next(iter(places.links))
    if str(command.parent) in os.environ.get("PATH", "").split(":"):
        print("The command for a terminal is vblub-manager.")
    else:
        print(f"The command for a terminal is {in_shell(command)}")
        print("After the next login, vblub-manager may be enough.")
    print(f"To remove it: {in_shell(places.current / 'install.py')} remove")
    helper = other_usb_helper(folder)
    if helper == "newer":
        print("\nUSB devices: the helper that an administrator installed is from a newer version. Use")
        print("the newer vBlub for them.")
    elif helper:
        print("\nUSB devices: the helper that an administrator installed is from another version. This")
        print(f"installs the right one: sudo /bin/sh {in_shell(folder / USB[0])} install")
    if missing := missing_for_window():
        print(f"\nIts window will probably not open yet. This computer lacks: {', '.join(missing)}.")
        print(f"On Debian, Ubuntu and Mint, this installs it: sudo apt install {' '.join(missing.values())}")
        print("vblub-manager works without.")


def remove(places):
    if not places.app.is_dir():
        print("vBlub is not installed.")
        return
    with reserved(places):
        refuse_if_running(places)
        for link, target in places.links.items():
            if link.is_symlink() and os.readlink(link) == str(target):
                link.unlink()
            elif is_there(link):
                print(f"Left alone, because it is not from this program: {link}")
        for link in [places.current, places.app / f"{UNFINISHED}current"]:
            if link.is_symlink():
                link.unlink()
        clean(places, [])
    print("vBlub is removed.")
    if USB_HELPER.is_file():
        script = in_shell(USB_HELPER.with_name(USB[0]))
        print("Its helper for USB devices is still there, because only an administrator can remove it:")
        print(f"sudo /bin/sh {script} remove")
    if places.machines.is_dir():
        print(f"Its machines and settings are still there: {places.machines}")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("command", nargs="?", choices=["install", "remove"], default="install")
    command = parser.parse_args().command
    os.umask(0o022)
    try:
        if os.geteuid() == 0:
            raise Problem("start this without sudo: it installs vBlub only for the user who starts it")
        places = Places()
        if command == "remove":
            remove(places)
        else:
            install(places, Path(__file__).resolve().parent)
    except Problem as problem:
        sys.exit(f"install.py: {problem}")
    except OSError as error:
        sys.exit(f"install.py: {error}")
    except KeyboardInterrupt:
        sys.exit("install.py: interrupted. Start it again to finish")


if __name__ == "__main__":
    main()
