"""Packaging regressions use generated placeholders only, without a compiler or camera."""
import hashlib
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
import zipfile

import studio_package as package
from studio_licences import LICENCES, WINDOWS, digest


class Packaging(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.root = Path(work.name)
        self.folder = self.root / "Studio"
        self.folder.mkdir()
        self.binary = self.folder / "studio"
        self.binary.write_bytes(b"local preview")
        self.zip = self.root / "preview.zip"

    def test_source_identity_includes_native_test_fragments(self):
        files = package.fingerprint()
        native = "crates/studio-video/native/camera-tests.inc"
        self.assertEqual(files[native], digest(package.ROOT / native))

    def test_repeatable_zip_and_executable_mode(self):
        package.pack(self.folder, self.binary, self.zip)
        self.binary.touch()
        self.binary.chmod(0o700)
        again = self.root / "again.zip"
        package.pack(self.folder, self.binary, again)
        self.assertEqual(digest(self.zip), digest(again))
        with zipfile.ZipFile(self.zip) as archive:
            self.assertEqual(archive.namelist(), ["Studio/studio"])
            self.assertEqual(archive.getinfo("Studio/studio").external_attr >> 16, 0o100755)
            self.assertEqual(archive.read("Studio/studio"), self.binary.read_bytes())

    def test_only_named_operator_guides_are_included_and_links_resolve(self):
        import re
        guides = package.operator_guides(self.folder)
        self.assertEqual(set(guides), {"LIVE-CONTROLS.md", "AUDIO-DESK.md",
                                       "SECONDARY.md", "REPAIR.md"})
        directory = self.folder / "Guides"
        self.assertEqual(set(p.name for p in directory.iterdir()), set(guides))
        for name, checksum in guides.items():
            self.assertEqual(digest(package.ROOT / name), checksum)
            text = (directory / name).read_text()
            for link in re.findall(r"\]\(([^)]+\.md)\)", text):
                self.assertIn(link, guides)

    def test_existing_preview_is_preserved(self):
        self.zip.write_bytes(b"previous build")
        with self.assertRaises(FileExistsError):
            package.package(WINDOWS, self.zip, False)
        self.assertEqual(self.zip.read_bytes(), b"previous build")

    def test_unexpected_links_and_dotfiles_are_refused(self):
        for name in ["link", ".private"]:
            with self.subTest(name=name):
                path = self.folder / name
                if name == "link":
                    path.symlink_to(self.binary)
                else:
                    path.write_bytes(b"private")
                with self.assertRaises(ValueError):
                    package.pack(self.folder, self.binary, self.root / (name + ".zip"))
                path.unlink()

    def test_changed_identity_version_or_missing_permission_blocks_upgrade(self):
        new = package.info()
        old = dict(new, CFBundleVersion="16", CFBundleShortVersionString="0.14.0")
        package.compare_upgrade(old, new)
        for key, value in [("CFBundleIdentifier", "different"), ("CFBundleVersion", "16"),
                           ("CFBundleShortVersionString", "0.13.0"), ("NSCameraUsageDescription", ""),
                           ("NSMicrophoneUsageDescription", "")]:
            with self.subTest(key=key), self.assertRaises(ValueError):
                package.compare_upgrade(old, dict(new, **{key: value}))

    def test_windows_toolchain_dll_is_refused(self):
        report = "pei-x86-64\nDLL Name: UIAutomationCore.dll\nDLL Name: kernel32.dll\n"
        with patch.object(package, "output", return_value=report):
            self.assertEqual(package.imports(WINDOWS, self.binary), ["kernel32.dll", "uiautomationcore.dll"])
        with patch.object(package, "output", return_value=report + "DLL Name: libstdc++-6.dll\n"):
            with self.assertRaises(ValueError):
                package.imports(WINDOWS, self.binary)

    def test_pinned_supplements(self):
        items = json.loads((LICENCES / "supplements.json").read_text())
        for key, item in items.items():
            with self.subTest(package=key):
                text = (LICENCES / item["file"]).read_bytes()
                self.assertEqual(hashlib.sha256(text).hexdigest(), item["sha256"])
                self.assertTrue(item["source"].startswith("https://"))


if __name__ == "__main__":
    unittest.main()
