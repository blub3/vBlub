#!/usr/bin/env python3
"""Tests of install.py, on Linux. The home folders are new ones, and the programs are copies of bash.

    packages/test_install.py
"""

import hashlib
import json
import os
import re
import resource
import shlex
import shutil
import subprocess
import sys
import tempfile
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.dont_write_bytecode = True
import icons  # noqa: E402
import install  # noqa: E402

NAME = "io.github.blub3.vblub"
PROGRAMS = ["vblub-app", "vblub", "vblub-manager", "vblub-usb"]
BASH = Path(shutil.which("bash")).resolve().read_bytes()
MENU = icons.linux()
# Ends install.py before a step that changes something. The number of the step is the first argument.
INTERRUPT = """
import os, runpy, sys
step, home, script = int(sys.argv[1]), sys.argv[2], sys.argv[3]
sys.argv = sys.argv[3:]
CHANGES = {"os.mkdir", "os.rename", "os.symlink", "os.remove", "os.rmdir", "os.chmod", "os.utime"}
def watch(event, arguments):
    global step
    writes = event == "open" and isinstance(arguments[2], int) and arguments[2] & (os.O_WRONLY | os.O_RDWR)
    if (writes or event in CHANGES) and any(str(argument).startswith(home) for argument in arguments):
        step -= 1
        if step == 0:
            os._exit(77)
sys.addaudithook(watch)
runpy.run_path(script, run_name="__main__")
"""


def files_below(folder):
    """What is in a folder, with everything that a change would change"""
    found = {}
    for path in sorted(folder.rglob("*")):
        state = path.lstat()
        if path.is_symlink():
            contents = os.readlink(path)
        else:
            contents = hashlib.sha256(path.read_bytes()).hexdigest() if path.is_file() else None
        found[str(path.relative_to(folder))] = (state.st_mode, contents, None if path.is_dir() else state.st_mtime_ns)
    return found


def command_of(entry):
    """Reads "Exec=" and "TryExec=" as the specification says."""
    def unescaped(text):
        return re.sub(r"\\(.)", lambda found: {"s": " ", "n": "\n", "t": "\t", "r": "\r"}.get(found[1], found[1]), text)

    lines = dict(line.split("=", 1) for line in entry.read_text().splitlines() if "=" in line)
    command = re.fullmatch(r'"((?:[^"`$\\]|\\["`$\\])*)"', unescaped(lines["Exec"]))[1]
    command = re.sub(r"\\(.)", r"\1", command)
    assert not re.search(r"(?<!%)(%%)*%(?!%)", command), command
    return command.replace("%%", "%"), unescaped(lines["TryExec"])


def started(program):
    """A program that runs until its input ends"""
    process = subprocess.Popen([program, "-c", "echo; read"], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    process.stdout.readline()
    return process


# Removes the lock and its folder once, just before a step of install.py, as another one does that
# removes vBlub. The step is the first argument.
UNLOCK = """
import os, pathlib, runpy, sys
wanted, home = sys.argv[1], sys.argv[2]
del sys.argv[:3]
app = f"{home}/.local/share/vblub-app"
is_first = True
def before(step, path):
    global is_first
    if step == wanted and is_first and str(path) == (app if step == "make" else f"{app}/lock"):
        is_first = False
        if os.path.lexists(f"{app}/lock"):
            os.remove(f"{app}/lock")
        # It stays if vBlub is installed.
        if not os.listdir(app):
            os.rmdir(app)
def watch(event, arguments):
    if event == "open":
        before("open", arguments[0])
    elif event == "fcntl.flock":
        before("lock", f"{app}/lock")
def look(path, *others, stat=os.stat, **more):
    before("look", path)
    return stat(path, *others, **more)
def is_dir(path, *others, is_dir=pathlib.Path.is_dir, **more):
    before("make", path)
    return is_dir(path, *others, **more)
sys.addaudithook(watch)
os.stat, pathlib.Path.is_dir = look, is_dir
runpy.run_path(sys.argv[0], run_name="__main__")
if is_first:
    sys.exit("nothing was removed")
"""


# As if this computer did not have the libraries in the first argument, and as if links were impossible
# if the second one is "nolinks".
LACK = """
import ctypes, errno, os, pathlib, runpy, sys
names, links = sys.argv[1].split(","), sys.argv[2]
del sys.argv[:3]
def look(name, *others):
    if name in names:
        raise OSError(f"{name}: cannot open shared object file")
def no_link(path, target, *others):
    raise PermissionError(errno.EPERM, "Operation not permitted", target, None, str(path))
ctypes.CDLL = look
if links == "nolinks":
    pathlib.Path.symlink_to = no_link
runpy.run_path(sys.argv[0], run_name="__main__")
"""


class Home:
    def __init__(self, test, name="home"):
        folder = tempfile.TemporaryDirectory()
        test.addCleanup(folder.cleanup)
        self.test = test
        self.folder = Path(folder.name)
        self.path = self.folder / name
        self.path.mkdir()
        self.data = self.path / ".local" / "share"
        self.app = self.data / "vblub-app"
        self.current = self.app / "current"
        self.usb_helper = self.folder / "root's" / "vblub-usb"
        self.links = [
            self.path / ".local" / "bin" / "vblub-manager",
            self.data / "applications" / f"{NAME}.desktop",
            self.data / "icons" / "hicolor" / "256x256" / "apps" / f"{NAME}.png",
        ]

    def package(self, build, number="0.1.0", names=PROGRAMS):
        """An unpacked package. `build` makes its files different."""
        folder = self.folder / f"package {build}"
        files = {name: BASH + f"{name} {build}".encode() for name in names}
        # A package brings its own installer, which knows its programs.
        installer = (HERE / "install.py").read_text()
        self.test.assertIn(json.dumps(PROGRAMS), installer)
        installer = installer.replace(json.dumps(PROGRAMS), json.dumps(names))
        # Never the one of this computer
        self.test.assertEqual(installer.count('"/usr/lib/vblub/vblub-usb"'), 1)
        installer = installer.replace('"/usr/lib/vblub/vblub-usb"', repr(str(self.usb_helper)))
        files |= {"install.py": installer.encode(), "openbios-ppc": build.encode()}
        files |= {name: (HERE / name).read_bytes() for name in install.USB}
        files |= {"READ ME.txt": b"Read", "OpenBIOS/COPYING.txt": b"GPL"} | MENU
        lines = [f"# vBlub {number}"]
        for name, data in files.items():
            path = folder / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
            path.chmod(0o755 if "." not in name else 0o644)
            lines.append(f"{hashlib.sha256(data).hexdigest()}  {name}")
        (folder / "files.txt").write_text("\n".join(lines) + "\n")
        return folder

    def run(self, package, *words, before=(), **options):
        environment = {"HOME": str(self.path), "PATH": os.environ["PATH"], "PYTHONDONTWRITEBYTECODE": "1"}
        environment |= options.pop("env", {})
        script = package if package.suffix == ".py" else package / "install.py"
        command = [sys.executable, *before, script, *words]
        streams = {"stdin": subprocess.DEVNULL, "stdout": subprocess.PIPE, "stderr": subprocess.STDOUT}
        options |= streams | {"text": True, "timeout": 120, "check": False}
        result = subprocess.run(command, env=environment, cwd="/", **options)
        return result.returncode, result.stdout

    def works(self, package, *words, **options):
        code, text = self.run(package, *words, **options)
        self.test.assertEqual(code, 0, text)
        return text

    def refuses(self, reason, package, *words, **options):
        """Fails, says why, and leaves everything as it was."""
        before = files_below(self.path)
        code, text = self.run(package, *words, **options)
        self.test.assertEqual(code, 1, text)
        self.test.assertRegex(text, reason)
        self.test.assertNotIn("Traceback", text)
        after = files_below(self.path)
        for folder in [".local", ".local/share"]:
            # Every program may make these.
            after.pop(folder, None), before.pop(folder, None)
        self.test.assertEqual(after, before)

    def build(self, names=PROGRAMS):
        """Which build counts now. All its files have to be from there, too."""
        build = (self.current / "openbios-ppc").read_text()
        for name in names:
            self.test.assertEqual((self.current / name).read_bytes(), BASH + f"{name} {build}".encode())
            self.test.assertTrue(os.access(self.current / name, os.X_OK))
        self.test.assertTrue((self.current / "OpenBIOS" / "COPYING.txt").is_file())
        return build

    def check(self, build, names=PROGRAMS):
        """A finished installation"""
        self.test.assertEqual(self.build(names), build)
        manager, entry, icon = self.links
        self.test.assertEqual(manager.resolve(), (self.current / "vblub-manager").resolve())
        self.test.assertEqual(command_of(entry), (str(self.current / "vblub-app"),) * 2)
        self.test.assertEqual(icon.read_bytes(), MENU[f"menu/{NAME}.png"])
        self.test.assertEqual([path for path in self.app.iterdir() if path.name.startswith("new-")], [])

    def versions(self):
        return sorted(path.joinpath("openbios-ppc").read_text() for path in self.app.glob("0*"))

    def files(self):
        return [path for path in self.path.rglob("*") if not path.is_dir() or path.is_symlink()]

    def interrupted(self, step, package, *words):
        """Whether the step was reached"""
        before = ["-c", INTERRUPT, str(step), str(self.path)]
        code, text = self.run(package, *words, before=before)
        self.test.assertIn(code, [0, 77], text)
        return code == 77


class Tests(unittest.TestCase):
    def test_versions_follow_each_other(self):
        home = Home(self)
        machine = home.data / "vblub" / "machines" / "leopard" / "disk.qcow2"
        machine.parent.mkdir(parents=True)
        machine.write_text("disk")
        (home.data / "vblub" / "vblub.json").write_text("{}")
        own = home.data / "applications" / "other.desktop"
        own.parent.mkdir()
        own.write_text("other")
        others = files_below(home.path)

        def check(build, versions):
            home.check(build)
            self.assertEqual(home.versions(), versions)
            self.assertEqual(others.items() - files_below(home.path).items(), set())

        text = home.works(home.package("a"))
        self.assertIn("is installed, and in the menu", text)
        self.assertIn(f"The command for a terminal is {home.links[0]}", text)
        check("a", ["a"])
        # The package is not needed any more.
        shutil.rmtree(home.folder / "package a")
        shown = subprocess.run([home.links[0], "-c", "echo $BASH"], capture_output=True, text=True, check=True).stdout
        self.assertEqual(shown.strip(), str(home.links[0]))
        text = home.works(home.package("b"))
        self.assertIn("Your machines and settings are as before", text)
        old = re.search(r"the version before can do it: (.+)/vblub-app", text)[1]
        self.assertEqual((Path(old) / "openbios-ppc").read_text(), "a")
        check("b", ["a", "b"])
        # Only the last one stays, and also one that counted before can come back.
        home.works(home.package("c"))
        check("c", ["b", "c"])
        home.works(home.package("b"))
        check("b", ["b", "c"])
        path = {"PATH": f"{home.links[0].parent}:{os.environ['PATH']}"}
        text = home.works(home.package("d", "0.2.0-rc.1"), env=path)
        self.assertIn("The command for a terminal is vblub-manager.", text)
        check("d", ["b", "d"])
        self.assertTrue(home.current.resolve().name.startswith("0.2.0-rc.1-"))

        installed = home.current / "install.py"
        home.refuses("this is the installed vBlub", installed)
        text = home.works(installed, "remove")
        self.assertIn(f"machines and settings are still there: {home.data / 'vblub'}", text)
        self.assertEqual(files_below(home.path).items() & others.items(), others.items())
        self.assertEqual(len(home.files()), 3)
        self.assertFalse(home.app.exists())
        self.assertIn("not installed", home.works(home.package("d"), "remove"))

    def test_a_version_without_the_usb_helper_is_replaced(self):
        def in_current(name):
            return (home.current / name).exists()

        home = Home(self)
        before = home.package("a", names=PROGRAMS[:3])
        home.works(before)
        home.check("a", PROGRAMS[:3])
        self.assertFalse(in_current("vblub-usb"))
        text = home.works(home.package("b"))
        # The old one stays as it was, and still starts.
        old = Path(re.search(r"the version before can do it: (.+)/vblub-app", text)[1])
        self.assertFalse((old / "vblub-usb").exists())
        home.check("b")
        self.assertEqual(home.versions(), ["a", "b"])
        # With its own installer, it can come back, and also remove the new one.
        home.works(before)
        home.check("a", PROGRAMS[:3])
        self.assertFalse(in_current("vblub-usb"))
        home.works(home.current / "install.py", "remove")
        self.assertEqual(home.files(), [])
        # A new package that lacks it is damaged.
        broken = home.package("c")
        text = (broken / "files.txt").read_text()
        (broken / "files.txt").write_text(re.sub(r"\w+  vblub-usb\n", "", text))
        home.refuses("files.txt is damaged", broken)

    def test_a_usb_helper_of_an_administrator_is_named(self):
        home = Home(self)
        self.assertNotIn("USB", home.works(home.package("a")))
        home.usb_helper.parent.mkdir()

        def installed(text):
            home.usb_helper.write_text(f"#!/bin/sh\n{text}\n")
            home.usb_helper.chmod(0o755)

        # The made-up helper of the package is bash. The same answer: nothing to do.
        installed("exec bash --version")
        self.assertNotIn("USB", home.works(home.package("b")))
        for other in ["echo vblub-usb helper 0", "exit 3"]:
            installed(other)
            text = home.works(home.package("b"))
            script = home.current.resolve() / "usb-helper.sh"
            self.assertIn(f"sudo /bin/sh {script} install\n", text)
            self.assertEqual(script.read_bytes(), (HERE / "usb-helper.sh").read_bytes())
        # Nobody is told to put an older one in its place.
        installed("echo vblub-usb helper 999")
        text = home.works(home.package("b"))
        self.assertIn("from a newer version", text)
        self.assertNotIn("sudo", text)
        before = files_below(home.usb_helper.parent)
        text = home.works(home.current / "install.py", "remove")
        script = shlex.quote(str(home.usb_helper.with_name("usb-helper.sh")))
        self.assertIn(f"\nsudo /bin/sh {script} remove\n", text)
        self.assertEqual(files_below(home.usb_helper.parent), before)
        self.assertEqual(home.files(), [])
        # A package that lacks what installs it is damaged.
        broken = home.package("c")
        text = (broken / "files.txt").read_text()
        (broken / "files.txt").write_text(re.sub(r"\w+  usb-helper.sh\n", "", text))
        home.refuses("files.txt is damaged", broken)

    def test_the_same_version_again_changes_nothing(self):
        home = Home(self)
        home.works(home.package("a"))
        home.works(home.package("b"))
        before = files_below(home.path)
        self.assertIn("was installed already", home.works(home.package("b")))
        self.assertEqual(files_below(home.path), before)
        # What is missing comes back.
        home.links[1].unlink()
        home.works(home.package("b"))
        home.check("b")
        for name, damage in [
            ("vblub", lambda path: path.unlink()),
            ("vblub", lambda path: path.write_text("no")),
            ("vblub", lambda path: path.chmod(0o644)),
            ("installed.desktop", lambda path: path.write_text("no")),
        ]:
            home = Home(self)
            # The second time, there is one more that is damaged.
            for _ in range(2):
                home.works(home.package("b"))
                damage(home.current / name)
            home.works(home.package("b"))
            home.check("b")
            home.works(home.package("b"), "remove")
            self.assertEqual(home.files(), [])

    def test_a_program_that_runs_stops_everything(self):
        for number, name in enumerate(PROGRAMS):
            home = Home(self)
            home.works(home.package("a"))
            if number == 1:
                # One of the version before
                program = home.current.resolve() / name
                home.works(home.package("b"))
            else:
                program = home.current / name
            with started(program) as process:
                reason = rf"vBlub is running: {name} \(process {process.pid}\)\. Close it first"
                home.refuses(reason + (r"\. An AI assistant" if number == 2 else r"\.\n"), home.package("c"))
                home.refuses(reason, home.current / "install.py", "remove")
                self.assertIsNone(process.poll())
                process.stdin.close()
            home.works(home.package("c"))
            home.check("c")

    def test_a_program_that_starts_during_an_update_stops_it(self):
        home = Home(self)
        home.works(home.package("a"))
        package = home.package("b")
        # It starts when install.py tries the new version.
        text = f"#!/bin/sh\n'{home.current}/vblub' -c 'sleep 2; :' > /dev/null 2>&1 &\n"
        (package / "vblub").write_text(text)
        files = (package / "files.txt").read_text()
        checksum = hashlib.sha256(text.encode()).hexdigest()
        (package / "files.txt").write_text(re.sub(r"\w+(  vblub\n)", rf"{checksum}\1", files))
        code, text = home.run(package)
        self.assertEqual(code, 1, text)
        self.assertIn("vBlub is running: vblub (process", text)
        home.check("a")

    def test_desktops_notice_the_icon(self):
        home = Home(self)
        home.links[2].parent.mkdir(parents=True)
        theme = home.data / "icons" / "hicolor"
        os.utime(theme, (0, 0))
        home.works(home.package("a"))
        self.assertGreater(theme.stat().st_mtime, 0)

    def test_programs_from_elsewhere_do_not_count(self):
        home = Home(self)
        package = home.package("a")
        # A neighbour whose name begins the same
        neighbour = home.data / "vblub-app-2" / "vblub"
        neighbour.parent.mkdir(parents=True)
        shutil.copy(package / "vblub", neighbour)
        for program in [package / "vblub", neighbour]:
            with started(program) as process:
                home.works(package)
                process.stdin.close()
        home.check("a")

    def interrupt_everywhere(self, prepare, words, usable):
        """Ends install.py before each of its steps, in a new home each time."""
        place = Home(self)
        packages = {build: place.package(build) for build in "0ab"}

        def attempt(step, goes_on):
            home = Home(self)
            for build in prepare:
                home.works(packages[build])
            package = packages["b"]
            if not home.interrupted(step, package, *words):
                return False
            if usable:
                # Everything of the old one, or everything of the new one
                self.assertIn(home.build(), usable)
                self.assertEqual(home.links[0].read_bytes(), (home.current / "vblub-manager").read_bytes())
                self.assertEqual(command_of(home.links[1])[0], str(home.current / "vblub-app"))
            if goes_on:
                home.works(package)
                home.check("b")
            home.works(package, "remove")
            self.assertEqual(home.files(), [], f"after step {step}")
            self.assertFalse(home.app.exists())
            return True

        # Afterwards, the same can be started again, or everything be removed.
        reached = {True: [True], False: [True]}
        with ThreadPoolExecutor(8) as pool:
            for goes_on, own in reached.items():
                while all(own):
                    own += pool.map(attempt, range(len(own), len(own) + 8), [goes_on] * 8)
        self.assertEqual(reached[True].index(False), reached[False].index(False))
        return reached[True].index(False)

    def test_an_interrupted_installation_can_go_on(self):
        self.assertGreater(self.interrupt_everywhere("", [], []), 40)

    def test_an_interrupted_update_leaves_one_that_works(self):
        self.assertGreater(self.interrupt_everywhere("0a", [], ["a", "b"]), 50)

    def test_an_interrupted_removal_can_go_on(self):
        self.assertGreater(self.interrupt_everywhere("ab", ["remove"], []), 30)

    def test_a_full_disk_changes_nothing(self):
        def small():
            resource.setrlimit(resource.RLIMIT_FSIZE, (len(BASH) // 2,) * 2)

        home = Home(self)
        home.refuses("File too large", home.package("a"), preexec_fn=small)
        self.assertFalse(home.app.exists())
        home.works(home.package("a"))
        home.refuses("File too large", home.package("b"), preexec_fn=small)
        home.check("a")

    def test_things_of_others_stay(self):
        home = Home(self)
        package = home.package("a")
        for index, path in enumerate([*home.links, home.current]):
            path.parent.mkdir(parents=True, exist_ok=True)
            for make in [lambda: path.write_text("mine"), lambda: path.symlink_to("/bin/true"), path.mkdir]:
                if index == 3 and make != path.mkdir:
                    continue
                make()
                home.refuses(f"{re.escape(str(path))} is there already, and not from this program", package)
                path.rmdir() if path.is_dir() else path.unlink()
        home.app.rmdir()
        # One that is still there, although it looks like ours
        other = home.folder / "vblub-app" / "current" / "vblub-manager"
        other.parent.mkdir(parents=True)
        other.write_text("other")
        home.links[0].symlink_to(other)
        home.refuses("vblub-manager is there already", package)
        home.links[0].unlink()
        # A link of an installation in a home folder that was somewhere else
        home.links[0].symlink_to("/home/gone/.local/share/vblub-app/current/vblub-manager")
        home.works(package)
        home.check("a")
        home.works(home.package("b"))

        # What somebody put there later
        mine = [home.app / "mine.txt", home.current.resolve() / "OpenBIOS" / "mine.txt", home.links[1]]
        home.links[1].unlink()
        for path in mine:
            path.write_text("mine")
        (home.app / "mine").mkdir()
        text = home.works(package, "remove")
        self.assertEqual(text.count("Left alone"), 2)
        self.assertEqual(sorted(home.files()), sorted(mine))
        self.assertTrue((home.app / "mine").is_dir())

    def test_damaged_packages_are_refused(self):
        home = Home(self)
        home.works(home.package("a"))

        def change(name, edit):
            def make(package):
                path = package / name
                path.write_text(edit(path.read_text(errors="replace")))
            return make

        def wrong_place(text):
            return text + f"{hashlib.sha256(b'Read').hexdigest()}  ../READ ME.txt\n"

        for reason, damage in [
            ("openbios-ppc is damaged", change("openbios-ppc", lambda text: text + "x")),
            ("READ ME.txt cannot be read", lambda package: (package / "READ ME.txt").unlink()),
            ("not the whole package", lambda package: (package / "files.txt").unlink()),
            ("files.txt is damaged", change("files.txt", lambda text: text.partition("\n")[2])),
            ("files.txt is damaged", change("files.txt", lambda text: text.replace("vBlub", "Other", 1))),
            ("files.txt is damaged", change("files.txt", lambda text: text + "more\n")),
            ("files.txt is damaged", change("files.txt", lambda text: re.sub(r"\w+  vblub\n", "", text))),
            ("files.txt is damaged", change("files.txt", wrong_place)),
        ]:
            package = home.package("b")
            damage(package)
            home.refuses(reason, package)
            shutil.rmtree(package)
        home.check("a")

    def test_a_version_that_does_not_start_is_refused(self):
        home = Home(self)
        home.works(home.package("a"))
        for script, reason in [("echo no library >&2; exit 127", "no library"), ("exit 3", "ended with 3")]:
            package = home.package("b")
            text = f"#!/bin/sh\n{script}\n"
            (package / "vblub").write_text(text)
            files = (package / "files.txt").read_text()
            checksum = hashlib.sha256(text.encode()).hexdigest()
            (package / "files.txt").write_text(re.sub(r"\w+(  vblub\n)", rf"{checksum}\1", files))
            home.refuses(f"vblub does not start on this computer: .*{reason}", package)
        home.check("a")

    def test_what_the_window_lacks_is_said(self):
        with tempfile.TemporaryDirectory() as folder:
            drivers = Path(folder, "vulkan", "icd.d")
            drivers.mkdir(parents=True)
            (drivers / "card.json").write_text("{}")
            home = Home(self)
            package = home.package("one")

            def output(names):
                before = ["-c", LACK, names, "links"]
                code, text = home.run(package, before=before, env={"XDG_DATA_DIRS": folder})
                self.assertEqual(code, 0, text)
                return text

            self.assertNotIn("lacks", output(""))
            text = output("libxkbcommon-x11.so.0,libXi.so.6")
            self.assertIn("This computer lacks: libXi.so.6, libxkbcommon-x11.so.0.\n", text)
            self.assertIn(": sudo apt install libxi6 libxkbcommon-x11-0\n", text)
        # It is installed all the same.
        self.assertTrue(home.links[0].exists())

    def test_a_missing_driver_is_said(self):
        with mock.patch.object(install, "WINDOW", {}), mock.patch.object(Path, "glob", return_value=iter([])):
            missing = {"a graphics driver with Vulkan": "mesa-vulkan-drivers"}
            self.assertEqual(install.missing_for_window(), missing)

    def test_a_file_system_without_links_is_said_before_copying(self):
        home = Home(self)
        code, text = home.run(home.package("one"), before=["-c", LACK, "", "nolinks"])
        self.assertEqual(code, 1, text)
        self.assertIn("its file system has no links; FAT and exFAT, for example, have none", text)
        self.assertFalse(home.app.exists())

    def test_noexec_is_named(self):
        refused = PermissionError(13, "Permission denied")
        folder = Path("/drive/vblub-app/new-1")
        for flag, expected in [(os.ST_NOEXEC, "the disk with /drive/vblub-app, .* noexec$"), (0, "Permission denied$")]:
            with (
                mock.patch.object(subprocess, "run", side_effect=refused),
                mock.patch.object(os, "statvfs", return_value=SimpleNamespace(f_flag=flag)),
                self.assertRaisesRegex(install.Problem, f"^vblub-app does not start on this computer: .*{expected}"),
            ):
                install.try_programs(folder)

    def test_unusual_places(self):
        name = 'a "b" $HOME `c` 50% \\d é'
        home = Home(self, name)
        home.works(home.package("a"))
        home.check("a")
        home.works(home.package("a"), "remove")
        self.assertEqual(home.files(), [])
        # The same place as vBlub itself takes
        data = home.folder / "data"
        home.works(home.package("a"), env={"XDG_DATA_HOME": str(data)})
        self.assertTrue((data / "vblub-app" / "current" / "vblub").is_file())
        self.assertEqual(home.files(), [home.links[0]])
        home.works(home.package("a"), "remove", env={"XDG_DATA_HOME": str(data)})
        home.works(home.package("a"), env={"XDG_DATA_HOME": "relative"})
        home.check("a")
        other = Home(self, "a\nb")
        other.refuses("cannot be in a menu", other.package("a"))
        other.refuses("HOME does not say", other.package("a"), env={"HOME": ""})
        root = "import os, runpy, sys; os.geteuid = lambda: 0; del sys.argv[0]; "
        root = ["-c", root + "runpy.run_path(sys.argv[0], run_name='__main__')"]
        home.refuses("without sudo", home.package("b"), before=root)

    def test_a_lock_that_goes_away_is_made_again(self):
        for step in ["make", "open", "lock", "look"]:
            home = Home(self)
            package = home.package("a")
            # The folder is there already, but nothing is installed.
            home.app.mkdir(parents=True)
            with self.subTest(step):
                home.works(package, before=["-c", UNLOCK, step, str(home.path)])
                home.check("a")
                self.assertTrue((home.app / "lock").exists())
        # What does not go away is no reason to try for ever.
        home = Home(self)
        home.data.mkdir(parents=True)
        home.app.symlink_to("nowhere")
        home.refuses("File exists", home.package("a"))

    def test_only_one_at_a_time(self):
        home = Home(self)
        packages = [home.package(name) for name in "abcdefgh"]
        for _ in range(5):
            with ThreadPoolExecutor(8) as pool:
                results = list(pool.map(home.run, packages))
            for code, text in results:
                self.assertTrue(code == 0 or "another install.py is at work" in text, text)
            self.assertIn(0, [code for code, _ in results])
            home.check(home.build())
            self.assertLessEqual(len(home.versions()), 2)
        with ThreadPoolExecutor(8) as pool:
            words = [["remove"], ["install"]] * 4
            results = list(pool.map(lambda all: home.run(all[0], *all[1]), zip(packages, words)))
        for code, text in results:
            self.assertTrue(code == 0 or "another install.py is at work" in text, text)
        home.works(packages[0], "remove")
        self.assertEqual(home.files(), [])


if __name__ == "__main__":
    unittest.main()
