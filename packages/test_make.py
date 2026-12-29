#!/usr/bin/env python3
"""Tests of make.py that build nothing.

    packages/test_make.py
"""

import os
import plistlib
import sys
import tempfile
import unittest
from pathlib import Path, PurePosixPath, PureWindowsPath
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.dont_write_bytecode = True
import make  # noqa: E402


class Names(unittest.TestCase):
    def is_refused(self, system, folder, data):
        try:
            make.check_names(system, "program", b"\0before " + data + b" after\0", [(folder, "/crates")])
        except SystemExit as error:
            self.assertIn(str(folder), str(error))
            return True
        return False

    def test_folders_are_found_in_programs(self):
        vendor = PurePosixPath("/build/Somebody/vendor")
        file = "/build/Somebody/vendor/crate/src/lib.rs"
        # In UTF-16, it can start at any byte.
        for data in [file.encode(), file.encode("utf-16-le"), b"x" + file.encode("utf-16-le")]:
            self.assertTrue(self.is_refused("Linux", vendor, data))
        self.assertFalse(self.is_refused("Linux", vendor, b"/crates/crate/src/lib.rs"))
        self.assertFalse(self.is_refused("Linux", vendor, b"/build/Somebody/other"))

    def test_windows_writes_folders_in_many_ways(self):
        vendor = PureWindowsPath(r"D:\Build\Zoë\vendor")
        for file in [f"{vendor}\\crate\\lib.rs", f"{vendor}/crate/lib.rs", f"{vendor.as_posix()}\\crate"]:
            for text in [file, file.replace("D:", "d:"), file.replace("Build\\", "build/")]:
                for data in [text.encode(), text.encode("utf-16-le")]:
                    self.assertTrue(self.is_refused("Windows", vendor, data), text)
        self.assertFalse(self.is_refused("Windows", vendor, rb"/crates\crate\lib.rs"))

    def test_folders_with_crates_count_wherever_they_are(self):
        with tempfile.TemporaryDirectory() as folder:
            real = Path(folder).resolve() / "real"
            real.mkdir()
            link = real.with_name("link")
            link.symlink_to(real)
            packages = [
                {"source": "registry", "manifest_path": str(link / "one-1.0" / "Cargo.toml")},
                {"source": "registry", "manifest_path": str(link / "two-1.0" / "Cargo.toml")},
                {"source": None, "manifest_path": str(make.ROOT / "crates" / "app" / "Cargo.toml")},
            ]
            with mock.patch.object(make, "metadata", lambda target: {"packages": packages}):
                crates = make.crate_folders("any")
            self.assertEqual(crates, [link])
            with mock.patch.dict(os.environ, {"CARGO_HOME": str(real / "cargo")}):
                private = make.private_folders(crates)
        for expected in [(link, "/crates"), (real, "/crates"), (real / "cargo", "/cargo"), (Path.home(), "/home")]:
            self.assertIn(expected, private)
        # The last one counts, and this one can be in any of the others.
        self.assertEqual(private[-1], (make.ROOT, "/vblub"))


class Info(unittest.TestCase):
    def test_macos_gets_only_the_numbers_of_a_beta(self):
        for version in ["1.0.0-beta.1", "1.0.0"]:
            info = plistlib.loads(make.info(version))
            self.assertEqual(info["CFBundleShortVersionString"], "1.0.0")
            self.assertEqual(info["CFBundleVersion"], "1.0.0")


if __name__ == "__main__":
    unittest.main()
