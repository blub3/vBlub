#!/usr/bin/env python3
"""Saves and restores a running Leopard through `vblub --control`.

This needs an installed Leopard, takes long, and is not part of `cargo test`:

    cargo build --release -p vblub
    crates/vblub/tests/leopard_saved.py --disk leopard.img --nvram leopard.nvram \\
        --firmware roms/openbios-ppc --work /some/folder

The disk and the settings memory are never used themselves, only clones
(`cp -c`) in a new folder below --work. It takes the lock for guest runs.

Part 1 starts single-user mode, whose shell talks through the serial port and is
typed to with the USB keyboard:
  - saves while the guest copies files, and ends the process
  - continues in a new process: same picture, no damaged copy
  - continues the same state again, from a clone of the disk
  - reads the guest's time before and after a pause and a restore
  - writes a file, shuts down, and has the file system checked by the host
Part 2 starts normally, saves during the start, and stores pictures to look at.

With --rehearse, OpenBIOS alone takes the place of Leopard, to test this script.
The results are printed, and stored in results.json in the folder.
"""

import argparse
import datetime
import json
import os
import pathlib
import queue
import re
import shutil
import struct
import subprocess
import sys
import threading
import time
import zlib

LOCK = "/tmp/vblub-guest.lock"
SHIFT = 0xE1

# USB numbers of the keys of an American keyboard, without and with shift
KEYS = {}
for n, (plain, shifted) in enumerate(
    zip("abcdefghijklmnopqrstuvwxyz1234567890", "ABCDEFGHIJKLMNOPQRSTUVWXYZ!@#$%^&*()")
):
    KEYS[plain], KEYS[shifted] = (4 + n, False), (4 + n, True)
KEYS["\r"], KEYS[" "] = (0x28, False), (0x2C, False)
for n, (plain, shifted) in enumerate(zip("-=[]\\", "_+{}|")):
    KEYS[plain], KEYS[shifted] = (0x2D + n, False), (0x2D + n, True)
for n, (plain, shifted) in enumerate(zip(";'`,./", ':"~<>?')):
    KEYS[plain], KEYS[shifted] = (0x33 + n, False), (0x33 + n, True)


class Failure(Exception):
    pass


def check(condition, message):
    if not condition:
        raise Failure(message)


def say(text):
    print(f"{datetime.datetime.now():%H:%M:%S} {text}", flush=True)


class Vblub:
    """One process, controlled as a manager would do it"""

    all = []

    def __init__(self, arguments, log):
        command = [str(argument) for argument in arguments]
        say("starts " + " ".join(command[1:]))
        self.log = open(log, "ab")
        self.started = time.monotonic()
        self.process = subprocess.Popen(
            command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=self.log
        )
        Vblub.all.append(self)
        self.messages = queue.Queue()
        self.events = []
        self.output = ""
        self.next_id = 1
        threading.Thread(target=self.read, daemon=True).start()
        self.state = self.wait_event("ready", 300)["state"]
        self.seconds_to_ready = time.monotonic() - self.started

    def read(self):
        for line in self.process.stdout:
            self.messages.put(json.loads(line))
        self.messages.put(None)

    def receive(self, deadline):
        """The next message, or None if none came in time"""
        try:
            message = self.messages.get(timeout=max(0, deadline - time.monotonic()))
        except queue.Empty:
            return None
        if message is None:
            raise Failure(f"vblub ended with {self.process.wait(60)}")
        event = message.get("event")
        if event == "serial":
            self.output += message["text"]
            self.log.write(message["text"].encode())
            self.log.flush()
        elif event in ("failed", "error"):
            raise Failure(f"vblub reports: {message['message']}")
        elif event:
            self.events.append(message)
        return message

    def wait(self, is_enough, seconds, what):
        deadline = time.monotonic() + seconds
        while not is_enough():
            if self.receive(deadline) is None:
                raise Failure(f"no {what} within {seconds} s; last output: {self.output[-500:]!r}")

    def wait_event(self, name, seconds):
        def find():
            return next((event for event in self.events if event["event"] == name), None)

        self.wait(find, seconds, f'event "{name}"')
        event = find()
        self.events.remove(event)
        return event

    def let_run(self, seconds):
        deadline = time.monotonic() + seconds
        while self.receive(deadline) is not None:
            pass

    def ask(self, request, seconds=600, **fields):
        number, self.next_id = self.next_id, self.next_id + 1
        line = json.dumps({"id": number, "request": request, **fields})
        self.process.stdin.write(line.encode() + b"\n")
        self.process.stdin.flush()
        deadline = time.monotonic() + seconds
        while True:
            message = self.receive(deadline)
            check(message is not None, f"no answer to {request} within {seconds} s")
            if message.get("id") == number:
                return message

    def do(self, request, seconds=600, **fields):
        answer = self.ask(request, seconds, **fields)
        check(answer["answer"] != "error", f"{request}: {answer.get('message')}")
        return answer

    def picture(self, path):
        """Stores the screen as PNG. Returns its pixels, or None if it is off."""
        temporary = path.with_suffix(".ppm")
        answer = self.ask("take-picture", path=str(temporary))
        if answer["answer"] == "error":
            check(answer["kind"] == "not-now", f"take-picture: {answer['message']}")
            return None
        width, height = answer["width"], answer["height"]
        data = temporary.read_bytes()
        temporary.unlink()
        pixels = data[-3 * width * height :]
        write_png(path, width, height, pixels)
        return width, height, pixels

    def save(self, path):
        start = time.monotonic()
        self.do("save", path=str(path))
        seconds = time.monotonic() - start
        return {"seconds": round(seconds, 2), "megabytes": round(path.stat().st_size / 1e6, 1)}

    def quit(self, discard=False):
        self.do("quit", discard=discard)
        check(self.process.wait(60) == 0, "vblub ended with an error")
        self.log.close()

    def stop(self):
        if self.process.poll() is None:
            self.process.kill()
            self.process.wait()


def write_png(path, width, height, pixels):
    def chunk(name, data):
        data = name + data
        return struct.pack(">I", len(data) - 4) + data + struct.pack(">I", zlib.crc32(data))

    rows = b"".join(b"\0" + pixels[3 * width * y :][: 3 * width] for y in range(height))
    header = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    path.write_bytes(
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", header)
        + chunk(b"IDAT", zlib.compress(rows, 1))
        + chunk(b"IEND", b"")
    )


class Leopard:
    """Its shell in single-user mode"""

    prompt = "root# "
    boot_arguments = "-s -v debug=0x8 serial=1"
    options = []
    seconds_to_start = 3600
    has_clock = True
    copies = 12
    # Each copy is read again after it was written. The numbers must be equal.
    busy = (
        "i=0; while [ $i -lt %d ]; do cp /mach_kernel /var/tmp/t$i; "
        "echo copy=`cksum </var/tmp/t$i`=; i=$((i+1)); done; rm /var/tmp/t*; echo busy=$((6*7))="
        % copies
    )
    copy_pattern = r"copy=(\d+ \d+)="
    busy_end = "busy=42="

    def __init__(self, vblub):
        self.vblub = vblub

    def type(self, text):
        """Waits for the echo of each character, so that none gets lost."""
        for character in text:
            key, shift = KEYS[character]
            before = len(self.vblub.output)
            if shift:
                self.vblub.do("key", usage=SHIFT, pressed=True)
            self.vblub.do("key", usage=key, pressed=True)
            self.vblub.do("key", usage=key, pressed=False)
            if shift:
                self.vblub.do("key", usage=SHIFT, pressed=False)
            expected = "\n" if character == "\r" else character
            self.vblub.wait(
                lambda: expected in self.vblub.output[before:], 120, f"echo of {character!r}"
            )

    def run(self, command, seconds=1800):
        """Runs a command and returns what it prints."""
        self.type(command)
        before = len(self.vblub.output)
        self.type("\r")
        self.vblub.wait(
            lambda: self.prompt in self.vblub.output[before:], seconds, f"end of {command!r}"
        )
        return self.vblub.output[before:].rsplit(self.prompt, 1)[0]

    def prepare(self):
        self.run("mount -uw /", 3600)

    def seconds_since_1970(self):
        found = re.search(r"\d{9,}", self.run("date +%s"))
        check(found, "date printed no number")
        return int(found.group())

    def write_file(self):
        self.run("echo survived >/var/tmp/after-restore; sync; sync")
        check("survived" in self.run("cat /var/tmp/after-restore"), "the new file is not there")

    def shut_down(self):
        self.type("shutdown -h now\r")
        self.vblub.wait_event("powered-off", 1800)


class OpenBios(Leopard):
    """Stands in for Leopard in rehearsals"""

    prompt = "0 > "
    boot_arguments = None
    options = ["--no-window"]
    seconds_to_start = 300
    has_clock = False
    copies = 12
    busy = "t"
    copy_pattern = r"copy=([0-9a-f]+ 1)="
    busy_end = "busy=2a ="

    def type(self, text):
        # It keeps few characters, so it gets them one by one, too.
        for character in text:
            before = len(self.vblub.output)
            self.vblub.do("serial", text=character)
            expected = "\n" if character == "\r" else character
            self.vblub.wait(
                lambda: expected in self.vblub.output[before:], 30, f"echo of {character!r}"
            )

    def prepare(self):
        self.run("hex")
        # A line can have 80 characters.
        self.run(': one 0 200000 0 do i + loop ." copy=" u. ." 1=" cr ;')
        self.run(': t %x 0 do one loop ." busy=" 6 7 * . ." =" ;' % self.copies)

    def write_file(self):
        check("7" in self.run("3 4 + ."), "OpenBIOS cannot calculate any more")

    def shut_down(self):
        self.vblub.do("power-off")


class Test:
    def __init__(self, options):
        self.options = options
        self.folder = options.work / f"{datetime.datetime.now():%m%d-%H%M%S}"
        self.folder.mkdir(parents=True)
        self.guest = OpenBios if options.rehearse else Leopard
        self.results = {}

    def note(self, name, value):
        self.results[name] = value
        say(f"{name}: {value}")
        text = json.dumps(self.results, indent=2)
        (self.folder / "results.json").write_text(text + "\n")

    def clone(self, source, target):
        subprocess.run(["cp", "-c", source, target], check=True)
        target.chmod(0o600)

    def clone_disk(self, name, source=None):
        """A clone of the machine's files in a new folder"""
        folder = self.folder / name
        folder.mkdir()
        if source:
            for file in ["disk", "disk.saved", "nvram"]:
                self.clone(source / file, folder / file)
        else:
            self.clone(self.options.disk, folder / "disk")
            self.clone(self.options.nvram, folder / "nvram")
        return folder

    def start(self, disk, restore=None, arguments=()):
        options = self.options
        command = [options.vblub, "--control", "--firmware", options.firmware]
        command += ["--memory", options.memory, "--disk", disk / "disk", "--nvram", disk / "nvram"]
        command += ["--save-to", disk / "alone.state", "--screen-folder", self.folder]
        command += ["--sandbox", *arguments]
        if restore:
            command += ["--restore", restore]
        vblub = Vblub(command, self.folder / "log.txt")
        expected = "paused" if restore else "running"
        check(vblub.state == expected, f"the machine is {vblub.state}, not {expected}")
        return vblub

    def compare_pictures(self, one, other, name):
        check(one == other, f"{name}: the picture is different")
        self.note(name, "same picture" if one else "the screen is off in both")

    def finish_busy(self, guest, name):
        """Lets the copying end, and compares all copies."""
        start = time.monotonic()
        guest.vblub.do("resume")
        # The beginning was printed by the first process.
        output = lambda: self.busy_output + guest.vblub.output
        end = lambda: guest.busy_end in output() and output().endswith(guest.prompt)
        guest.vblub.wait(end, 7200, "end of the copying")
        copies = re.findall(guest.copy_pattern, output())
        check(len(copies) == guest.copies, f"{len(copies)} copies instead of {guest.copies}")
        check(len(set(copies)) == 1, f"the copies differ: {copies}")
        seconds = round(time.monotonic() - start)
        self.note(name, f"{len(copies)} equal copies, the rest in {seconds} s")

    def shell(self):
        kind = self.guest
        arguments = list(kind.options)
        if kind.boot_arguments:
            arguments += ["--boot-args", kind.boot_arguments]
        first = self.clone_disk("first")
        vblub = self.start(first, arguments=arguments)
        guest = kind(vblub)
        vblub.wait(lambda: guest.prompt in vblub.output, kind.seconds_to_start, "prompt")
        self.note("seconds to the prompt", round(time.monotonic() - vblub.started))
        guest.prepare()

        guest.type(guest.busy)
        before = len(vblub.output)
        guest.type("\r")
        enough = lambda: len(re.findall(guest.copy_pattern, vblub.output[before:])) >= 3
        vblub.wait(enough, 7200, "third copy")
        # In the middle of the next one
        vblub.let_run(self.options.busy_seconds)
        vblub.do("pause")
        self.busy_output = vblub.output[before:]
        check(guest.busy_end not in self.busy_output, "the copying ended before the pause")
        picture = vblub.picture(self.folder / "1-saved.png")
        state = self.folder / "busy.state"
        self.note("save, busy", vblub.save(state))
        self.note("save again", vblub.save(self.folder / "again.state"))
        same = (self.folder / "again.state").read_bytes() == state.read_bytes()
        check(same, "saving twice gives different states")
        (self.folder / "again.state").unlink()
        frozen = self.clone_disk("frozen", first)
        vblub.quit()

        arguments = list(kind.options)
        vblub = self.start(first, state, arguments)
        self.note("restore: seconds until ready", round(vblub.seconds_to_ready, 2))
        restored = vblub.picture(self.folder / "2-restored.png")
        self.compare_pictures(picture, restored, "restored")
        guest = kind(vblub)
        self.finish_busy(guest, "copying after the restore")
        if kind.has_clock:
            guest = self.clock(guest, first, arguments)
            vblub = guest.vblub
        guest.write_file()
        guest.shut_down()
        vblub.quit()
        self.note("shut down", "clean, after the restore")
        self.check_file_system(first)

        # The disk went on, so the state does not belong to it any more.
        try:
            self.start(first, state, arguments)
        except Failure as failure:
            check("is not as it was" in str(failure), f"refused for another reason: {failure}")
            self.note("old state with the newer disk", "refused")
        else:
            raise Failure("an old state was accepted with the newer disk")

        second = self.clone_disk("second", frozen)
        vblub = self.start(second, state, arguments)
        restored = vblub.picture(self.folder / "3-restored-again.png")
        self.compare_pictures(picture, restored, "restored again")
        guest = kind(vblub)
        self.finish_busy(guest, "copying after the second restore")
        guest.write_file()
        guest.shut_down()
        vblub.quit()
        self.check_file_system(second)

    def clock(self, guest, disk, arguments):
        """How far guest and host are apart. The guest's seconds can be longer
        than the host's while it runs, so only a jump by the whole pause counts."""
        behind = lambda guest: round(time.time() - guest.seconds_since_1970())
        pause = self.options.clock_seconds
        times = {"before": behind(guest), "pause": pause}
        guest.vblub.do("pause")
        time.sleep(pause)
        guest.vblub.do("resume")
        times["after the pause"] = behind(guest)
        guest.vblub.do("pause")
        state = self.folder / "idle.state"
        self.note("save, idle", guest.vblub.save(state))
        guest.vblub.quit()
        time.sleep(pause)
        guest = type(guest)(self.start(disk, state, arguments))
        guest.vblub.do("resume")
        times["after the restore"] = behind(guest)
        self.note("seconds that the guest's time is behind", times)
        return guest

    def check_file_system(self, disk):
        if self.guest is OpenBios:
            return
        image = ["-imagekey", "diskimage-class=CRawDiskImage"]
        attach = ["hdiutil", "attach", "-nomount", "-readonly", *image, disk / "disk"]
        result = subprocess.run(attach, check=True, capture_output=True, text=True)
        lines = [line.split() for line in result.stdout.splitlines()]
        device = lines[0][0]
        try:
            volumes = [line[0] for line in lines if line[1:] == ["Apple_HFS"]]
            check(volumes, f"no volume in {result.stdout}")
            for volume in volumes:
                fsck = ["fsck_hfs", "-fn", volume]
                result = subprocess.run(fsck, capture_output=True, text=True)
                last = (result.stdout + result.stderr).strip().splitlines()[-1].strip()
                self.note(f"file system of {disk.name}", last)
                check(result.returncode == 0, result.stdout + result.stderr)
        finally:
            subprocess.run(["hdiutil", "detach", device], check=True, capture_output=True)

    def desktop(self):
        """Pictures of a normal start that is interrupted"""
        disk = self.clone_disk("desktop")
        vblub = self.start(disk)
        vblub.wait_event("picture-size", 600)
        vblub.let_run(self.options.boot_seconds)
        vblub.do("move-pointer", x=9000, y=9000)
        vblub.do("pause")
        picture = vblub.picture(self.folder / "4-start.png")
        state = self.folder / "desktop.state"
        self.note("save, starting", vblub.save(state))
        vblub.quit()
        vblub = self.start(disk, state)
        self.note("restore, starting: seconds until ready", round(vblub.seconds_to_ready, 2))
        restored = vblub.picture(self.folder / "5-start-restored.png")
        self.compare_pictures(picture, restored, "start restored")
        vblub.do("resume")
        for n in range(self.options.pictures):
            vblub.let_run(self.options.picture_seconds)
            vblub.do("move-pointer", x=9000 + 2000 * (n % 8), y=9000)
            vblub.picture(self.folder / f"6-later-{n:02}.png")
        vblub.do("pause")
        self.note("save, at the end", vblub.save(self.folder / "desktop-end.state"))
        vblub.quit()
        self.note("the last state", "desktop-end.state, with the files in desktop/")


def take_lock():
    """Waits until no other guest runs."""
    command = ["shlock", "-f", LOCK, "-p", str(os.getpid())]
    waits = False
    while subprocess.run(command).returncode != 0:
        if not waits:
            say(f"waits for the end of another guest: {LOCK}")
        waits = True
        time.sleep(1)


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    path = pathlib.Path
    root = path(__file__).resolve().parents[3]
    parser.add_argument("--disk", type=path)
    parser.add_argument("--nvram", type=path)
    parser.add_argument("--firmware", type=path, required=True)
    parser.add_argument("--work", type=path, required=True)
    parser.add_argument("--vblub", type=path, default=root / "target/release/vblub")
    parser.add_argument("--memory", type=int, default=512)
    parser.add_argument("--part", choices=["shell", "desktop", "both"], default="both")
    parser.add_argument("--busy-seconds", type=float, default=2, help="from the third copy to the pause")
    parser.add_argument("--clock-seconds", type=int, default=300, help="length of each pause")
    parser.add_argument("--boot-seconds", type=int, default=120, help="from the start to the pause")
    parser.add_argument("--pictures", type=int, default=20)
    parser.add_argument("--picture-seconds", type=int, default=60)
    parser.add_argument("--rehearse", action="store_true")
    options = parser.parse_args()
    options.work.mkdir(parents=True, exist_ok=True)
    if options.rehearse:
        if options.disk or options.nvram:
            parser.error("--rehearse uses an empty disk of its own")
        # `cp -c` needs files, and vblub writes the settings memory first.
        options.disk = options.work / "rehearsal.img"
        options.nvram = options.work / "rehearsal.nvram"
        options.disk.write_bytes(bytes(1 << 20))
        arguments = [options.vblub, "--control", "--firmware", options.firmware]
        vblub = Vblub([*arguments, "--nvram", options.nvram], options.work / "rehearsal.log")
        vblub.quit(discard=True)
    elif not (options.disk and options.nvram):
        parser.error("--disk and --nvram are missing")
    else:
        take_lock()
    test = Test(options)
    if shutil.disk_usage(test.folder).free < 10e9:
        sys.exit("less than 10 GB are free")
    say(f"files are in {test.folder}")
    try:
        if options.part != "desktop":
            test.shell()
        if options.part != "shell":
            test.desktop()
        test.note("result", "passed")
    except Failure as failure:
        test.note("result", f"FAILED: {failure}")
        for vblub in Vblub.all:
            if vblub.process.poll() is None:
                try:
                    vblub.picture(test.folder / "failure.png")
                except (Failure, OSError):
                    pass
        sys.exit(1)
    finally:
        for vblub in Vblub.all:
            vblub.stop()
        if not options.rehearse:
            path(LOCK).unlink(missing_ok=True)


if __name__ == "__main__":
    main()
