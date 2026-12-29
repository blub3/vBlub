#!/usr/bin/env python3
"""Tests of usb-helper.sh, on Linux. Nothing here is root, and nothing of this computer changes.

    packages/test_usb_helper.py

Each test runs twice: with the script as it is, in a made-up computer of bubblewrap where this user
counts as root; and with other paths in the script, for computers where that does not work.
"""

import hashlib
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
SCRIPT = (HERE / "usb-helper.sh").read_text()
NAME = "io.github.blub3.vblub"
RULE = (HERE / f"{NAME}.policy").read_text()
FOLDER = "usr/lib/vblub"
RULES = "usr/share/polkit-1/actions"
INSTALLED = {f"{FOLDER}/vblub-usb", f"{FOLDER}/usb-helper.sh", f"{RULES}/{NAME}.policy"}
POLKITD = Path("/usr/lib/polkit-1/polkitd")
LIBRARIES = [path for path in ["/usr/lib/x86_64-linux-gnu", "/usr/lib64", "/usr/lib/polkit-1"] if Path(path).is_dir()]

# In place of a command that changes something. The step with the number in /step kills the script
# before it happens, as a power failure would.
STEP = """#!/bin/sh
PATH=/usr/bin
at=$(($(cat {step}) - 1))
echo $at > {step}
[ $at != 0 ] || {{ kill -KILL $PPID; exit; }}
exec {command} "$@"
"""

BUS = """<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig><type>system</type><listen>unix:path=/run/bus</listen><auth>EXTERNAL</auth>
<policy context="default"><allow user="*"/><allow own="*"/><allow send_destination="*"/><allow receive_sender="*"/>
</policy></busconfig>
"""
# polkit itself, on a bus of its own
ASK = f"""
export PATH=/usr/bin DBUS_SYSTEM_BUS_ADDRESS=unix:path=/run/bus
dbus-daemon --config-file=/bus.conf --nofork &
until [ -S /run/bus ]; do sleep 0.05; done
{POLKITD} --no-debug > /dev/null 2>&1 &
for _ in $(seq 600); do pkaction > /dev/null 2>&1 && break; sleep 0.05; done
pkaction --verbose --action-id {NAME}.usb
pkcheck --action-id {NAME}.usb --process $$ 2>&1
echo "pkcheck: $?"
"""


class Computer:
    """A made-up one, with an unpacked package in the folder "package" """

    def __init__(self, test, is_box):
        folder = tempfile.TemporaryDirectory()
        test.addCleanup(folder.cleanup)
        self.test, self.is_box = test, is_box
        self.root = Path(folder.name).resolve() / "root"
        for path in ["usr/bin", "usr/lib", RULES, "tmp", "run", "etc/polkit-1/rules.d", "usr/share/polkit-1/rules.d"]:
            (self.root / path).mkdir(parents=True)
        for path in [self.root, *(path for path in self.root.rglob("*"))]:
            path.chmod(0o755)
        if not is_box:
            (self.root / "usr/bin/pkexec").touch(0o755)
        (self.root / RULES / "other.policy").write_text("other")
        self.package = self.root / "package"
        self.package.mkdir()
        self.pack("one")

    def script(self, text=SCRIPT):
        if self.is_box:
            return text
        for old, new in [
            ("folder=/usr", f"folder={self.root}/usr"),
            ("rules=/usr", f"rules={self.root}/usr"),
            ("-x /usr/bin/pkexec", f"-x {self.root}/usr/bin/pkexec"),
            ('"$path" != /', f'"$path" != {self.root}'),
            ("0\\ d????", f"{os.getuid()}\\ d????"),
            ('"$(id -u)" = 0', "0 = 0"),
            ('chown 0:0 "$next"', "true"),
        ]:
            self.test.assertEqual(text.count(old), 1, old)
            text = text.replace(old, new)
        return text

    def pack(self, helper, script=SCRIPT):
        files = {"vblub-usb": helper, "usb-helper.sh": self.script(script), f"{NAME}.policy": RULE}
        lines = ["# vBlub 0.1.0", f"{'0' * 64}  READ ME.txt"]
        for name, text in files.items():
            (self.package / name).write_text(text)
            lines.append(f"{hashlib.sha256(text.encode()).hexdigest()}  {name}")
        (self.package / "files.txt").write_text("\n".join(lines) + "\n")
        self.files = files

    def run(self, *command, user=0):
        if self.is_box:
            binds = [word for path in ["/usr/bin", *LIBRARIES] for word in ["--ro-bind", path, path]]
            links = [word for name in ["bin", "lib", "lib64"] for word in ["--symlink", f"usr/{name}", f"/{name}"]]
            box = ["bwrap", "--die-with-parent", "--unshare-user", "--uid", str(user), "--gid", str(user)]
            box += ["--unshare-pid", "--unshare-net", "--bind", str(self.root), "/", *binds, *links]
            command = [*box, "--proc", "/proc", "--dev", "/dev", "--clearenv", *command]
        streams = {"stdin": subprocess.DEVNULL, "stdout": subprocess.PIPE, "stderr": subprocess.STDOUT}
        result = subprocess.run(command, **streams, text=True, timeout=120, check=False)
        return result.returncode, result.stdout

    def path(self, name):
        return f"/{name}" if self.is_box else str(self.root / name)

    def start(self, name, *words):
        return self.run("/bin/sh", self.path(name), *words)

    def install(self):
        return self.start("package/usb-helper.sh", "install")

    def works(self, name, *words):
        code, text = self.start(name, *words)
        self.test.assertEqual(code, 0, text)
        return text

    def refuses(self, reason):
        """It says why, and changes nothing."""
        before = self.state()
        code, text = self.install()
        self.test.assertEqual(code, 1, text)
        self.test.assertRegex(text, reason)
        self.test.assertEqual(self.state(), before)

    def state(self):
        """All files and folders below usr, except for those of this computer"""
        found = {}
        for top in [self.root / "usr/lib", self.root / "usr/share"]:
            for path in sorted(top.rglob("*")):
                name = str(path.relative_to(self.root))
                if any(f"/{name}".startswith(library) for library in LIBRARIES):
                    continue
                text = path.read_text() if path.is_file() else None
                found[name] = (path.lstat().st_mode & 0o7777, text, path.is_symlink())
        return found

    def check(self, helper):
        """A finished installation, and nothing else"""
        state = self.state()
        self.test.assertEqual({name for name in state if "vblub" in name}, INSTALLED | {FOLDER})
        for name in INSTALLED:
            mode, text, _ = state[name]
            self.test.assertEqual(mode, 0o644 if name.endswith("policy") else 0o755)
            self.test.assertEqual(text, helper if name.endswith("vblub-usb") else self.files[Path(name).name])
        self.test.assertEqual(state[FOLDER][0], 0o755)

    def check_empty(self):
        self.test.assertEqual([name for name in self.state() if "vblub" in name], [])
        self.test.assertEqual((self.root / RULES / "other.policy").read_text(), "other")


def has_box():
    if not shutil.which("bwrap") or not all(Path(path).is_dir() for path in LIBRARIES[:2]):
        return False
    test = unittest.TestCase()
    try:
        return Computer(test, True).run("/bin/true")[0] == 0
    finally:
        test.doCleanups()


class WithOtherPaths(unittest.TestCase):
    IS_BOX = False

    def computer(self):
        return Computer(self, self.IS_BOX)

    def test_it_is_installed_replaced_and_removed(self):
        computer = self.computer()
        text = computer.works("package/usb-helper.sh", "install")
        for name in INSTALLED:
            self.assertIn(f"    {computer.path(name)}\n", text)
        computer.check("one")
        inode = (computer.root / FOLDER / "vblub-usb").stat().st_ino
        computer.pack("two")
        computer.works("package/usb-helper.sh", "install")
        computer.check("two")
        # A new file in its place: one that runs keeps the old one.
        self.assertNotEqual((computer.root / FOLDER / "vblub-usb").stat().st_ino, inode)
        # The package is not needed for removing.
        shutil.rmtree(computer.package)
        code, text = computer.start(f"{FOLDER}/usb-helper.sh", "install")
        self.assertEqual((code, "this one only removes" in text), (1, True), text)
        computer.check("two")
        self.assertIn("is removed", computer.works(f"{FOLDER}/usb-helper.sh", "remove"))
        computer.check_empty()

    def test_only_what_the_list_says_is_installed(self):
        def helper(computer):
            return computer.package / "vblub-usb"

        def replace(make):
            def damage(computer):
                helper(computer).unlink()
                make(computer)
            return damage

        damages = [
            ("vblub-usb is damaged", lambda computer: helper(computer).write_text("other")),
            ("vblub-usb is damaged", lambda computer: helper(computer).write_bytes(b"\0" * (17 << 20))),
            ("policy is damaged", lambda computer: (computer.package / f"{NAME}.policy").write_text(RULE + "\n")),
            ("vblub-usb cannot be read", replace(lambda _: None)),
            ("vblub-usb cannot be read", replace(lambda computer: helper(computer).symlink_to("usb-helper.sh"))),
            ("vblub-usb cannot be read", replace(lambda computer: helper(computer).mkdir())),
            # Nobody ever writes into it.
            ("vblub-usb is damaged", replace(lambda computer: os.mkfifo(helper(computer)))),
            ("files.txt cannot be read", lambda computer: (computer.package / "files.txt").unlink()),
            ("does not name", lambda computer: (computer.package / "files.txt").write_text("# vBlub 0.1.0\n")),
        ]
        for is_first in [True, False]:
            for reason, damage in damages:
                with self.subTest(reason=reason, is_first=is_first):
                    computer = self.computer()
                    if not is_first:
                        computer.works("package/usb-helper.sh", "install")
                        computer.pack("two")
                    damage(computer)
                    computer.refuses(reason)

    def test_a_place_that_others_can_change_is_refused(self):
        for name in [FOLDER, "usr/lib", "usr/share", RULES, "usr"]:
            with self.subTest(name=name):
                computer = self.computer()
                (computer.root / name).mkdir(exist_ok=True)
                (computer.root / name).chmod(0o775)
                computer.refuses("is no folder that only root can change")
                (computer.root / name).chmod(0o757)
                computer.refuses("is no folder that only root can change")
        computer = self.computer()
        (computer.root / "tmp/elsewhere").mkdir()
        (computer.root / FOLDER).symlink_to("../../tmp/elsewhere")
        computer.refuses("is a link")
        self.assertEqual(list((computer.root / "tmp/elsewhere").iterdir()), [])

    def test_links_at_the_place_are_replaced_and_not_followed(self):
        computer = self.computer()
        (computer.root / FOLDER).mkdir(mode=0o755)
        other = computer.root / "tmp/other"
        other.write_text("other")
        for name in INSTALLED:
            (computer.root / name).symlink_to(os.path.relpath(other, (computer.root / name).parent))
        computer.works("package/usb-helper.sh", "install")
        computer.check("one")
        self.assertEqual(other.read_text(), "other")

    def test_removing_leaves_what_is_from_others(self):
        computer = self.computer()
        self.assertIn("is not installed", computer.works("package/usb-helper.sh", "remove"))
        computer.works("package/usb-helper.sh", "install")
        own = computer.root / FOLDER / "own"
        own.write_text("own")
        text = computer.works(f"{FOLDER}/usb-helper.sh", "remove")
        self.assertIn("Left alone, because it has files that are not from vBlub", text)
        self.assertEqual([name for name in computer.state() if "vblub" in name], [FOLDER, f"{FOLDER}/own"])

    def test_words_are_checked(self):
        computer = self.computer()
        for words in [[], ["other"], ["install", "more"], ["stop"]]:
            code, text = computer.start("package/usb-helper.sh", *words)
            self.assertEqual((code, text), (1, "usb-helper.sh: say install or remove\n"))
        computer.check_empty()

    def test_it_can_end_at_every_step(self):
        """The old helper or the new one is there, whole, and both ways out of it work."""
        for is_first in [True, False]:
            for step in range(1, 100):
                computer = self.computer()
                if not is_first:
                    computer.works("package/usb-helper.sh", "install")
                steps = computer.root / "steps"
                steps.mkdir()
                (computer.root / "step").write_text(str(step))
                for name in ["mkdir", "mktemp", "chown", "chmod", "sync", "mv", "rm", "rmdir"]:
                    text = STEP.format(step=computer.path("step"), command=f"/usr/bin/{name}")
                    (steps / name).write_text(text)
                    (steps / name).chmod(0o755)
                computer.pack("two", SCRIPT.replace("PATH=/usr/sbin", f"PATH={computer.path('steps')}:/usr/sbin", 1))
                code, text = computer.install()
                if code == 0:
                    break
                self.assertIn(code, [-9, 137], text)
                helper = computer.state().get(f"{FOLDER}/vblub-usb")
                possible = [None, "two"] if is_first else ["one", "two"]
                self.assertIn(helper and helper[1], possible)
                computer.pack("three")
                computer.works("package/usb-helper.sh", *(["remove"] if step % 2 else ["install"]))
                if step % 2 == 0:
                    # What was left goes away with the rest.
                    computer.works("package/usb-helper.sh", "remove")
                computer.check_empty()
            self.assertGreater(step, 12)
            computer.check("two")

    def test_an_older_helper_does_not_replace_a_newer_one(self):
        computer = self.computer()

        def script(number):
            text = re.sub(r"(?m)^version=\d+$", f"version={number}", SCRIPT)
            self.assertEqual(text.count(f"\nversion={number}\n"), 1)
            return text

        computer.pack("nine", script(9))
        computer.works("package/usb-helper.sh", "install")
        # With more digits, too: these are numbers and no words.
        computer.pack("ten", script(10))
        computer.works("package/usb-helper.sh", "install")
        computer.check("ten")
        computer.pack("nine", script(9))
        computer.refuses(r"number 10\) than the one of this package \(number 9\)")
        # The same number again, for example to repair something
        computer.pack("ten again", script(10))
        computer.works("package/usb-helper.sh", "install")
        computer.check("ten again")
        # The way that it says
        computer.works(f"{FOLDER}/usb-helper.sh", "remove")
        computer.pack("nine", script(9))
        computer.works("package/usb-helper.sh", "install")
        computer.check("nine")
        # One that says no number is older.
        (computer.root / FOLDER / "usb-helper.sh").write_text("version=x\n")
        computer.works("package/usb-helper.sh", "install")
        computer.check("nine")

    def change_while_it_runs(self, shell, more=""):
        """Another program changes usb-helper.sh while it installs. Whether that ran as root"""
        computer = self.computer()
        steps = computer.root / "steps"
        steps.mkdir()
        script = more + SCRIPT.replace("PATH=/usr/sbin", f"PATH={computer.path('steps')}:/usr/sbin", 1)
        computer.pack("one", script)
        path = computer.path("package/usb-helper.sh")
        # Right after the last order that does something
        last = b'main "$@"'
        end = (computer.package / "usb-helper.sh").read_bytes().rindex(last) + len(last) + 1
        # It is here in place of the other program, which would only have to be fast enough.
        (steps / "sync").write_text(f"""#!/bin/sh
PATH=/usr/bin
echo 'echo changed > {computer.path("tmp/changed")}' | dd of={path} bs=1 seek={end} conv=notrunc status=none
exec /usr/bin/sync "$@"
""")
        (steps / "sync").chmod(0o755)
        code, text = computer.run(shell, path, "install")
        self.assertEqual(code, 0, text)
        return (computer.root / "tmp/changed").exists()

    def test_the_shell_has_read_the_whole_script_before_it_starts_anything(self):
        # On Fedora and Arch, /bin/sh is bash.
        for shell in ["/usr/bin/bash", "/usr/bin/dash"]:
            if not Path(shell).exists():
                continue
            # What comes later may be in another block of the file.
            for lines in [0, 40, 200]:
                with self.subTest(shell=shell, lines=lines):
                    is_changed = self.change_while_it_runs(shell, ("#" * 79 + "\n") * lines)
                    self.assertFalse(is_changed, "what came later ran as root")


@unittest.skipUnless(has_box(), "bubblewrap does not work here")
class InABox(WithOtherPaths):
    """The script as it is, as root of a made-up computer"""

    IS_BOX = True

    def test_only_root_can_do_it(self):
        computer = self.computer()
        code, text = computer.run("/bin/sh", "/package/usb-helper.sh", "install", user=1000)
        self.assertEqual((code, "only an administrator can do this" in text), (1, True), text)
        computer.check_empty()

    @unittest.skipUnless(POLKITD.is_file() and shutil.which("pkcheck"), "no polkit here")
    def test_polkit_understands_the_rule(self):
        computer = self.computer()
        computer.works("package/usb-helper.sh", "install")
        (computer.root / RULES / "other.policy").unlink()
        for name, text in [
            ("bus.conf", BUS),
            ("ask", ASK),
            ("etc/passwd", "root:x:0:0::/:/bin/sh\npolkitd:x:1000:1000::/:/bin/sh\n"),
            ("etc/group", "root:x:0:\npolkitd:x:1000:\n"),
        ]:
            (computer.root / name).write_text(text)
        _, text = computer.run("/bin/sh", "/ask", user=1000)
        for line in [
            "message: +vBlub wants to give a USB device of this computer to a machine",
            "implicit any: +no",
            "implicit inactive: +no",
            "implicit active: +auth_admin",
            "annotation: +org.freedesktop.policykit.exec.path -> /usr/lib/vblub/vblub-usb",
            # Whoever sits at no screen is not even asked for a password.
            "Not authorized",
            "pkcheck: 1",
        ]:
            self.assertRegex(text, rf"(?m)^ *{line}\.?$")


if __name__ == "__main__":
    if os.geteuid() == 0:
        sys.exit("Start this as an ordinary user.")
    unittest.main()
