import hashlib
import shutil
import struct
import tempfile
import unittest
import zipfile
from datetime import datetime, timezone
from pathlib import Path
from unittest.mock import patch

import build_release


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def pe_x64():
    return b"MZ" + bytes(0x3A) + struct.pack("<I", 0x40) + b"PE\0\0\x64\x86"


class ReleaseDirectoryTest(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        for name, value in (("ROOT", self.root), ("ADAPTER_BUILDS", self.root / "provider" / "builds")):
            patcher = patch.object(build_release, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)

        self.source = self.root / "input"
        self.source.mkdir()
        self.builds = self.root / "builds"
        self.builds.mkdir()
        self.adapter_builds = self.root / "provider" / "builds"
        self.adapter_builds.mkdir(parents=True)
        self.previous = self.builds / "eidolon-1.0.9.zip"
        self.previous.touch()

    def write_adapter(self, version="0.1.1", date="2026-12-12T13:00:00Z", omit=(), info_version=None):
        root = self.adapter_builds / f"ghostline-{version}"
        root.mkdir()
        contents = {
            "ghostline-agent.exe": pe_x64(),
            "ghostline-launcher.exe": b"launcher",
            "ghostline.ini": b"ini",
            "error-catalog.md": b"errors",
            "README.md": b"readme",
            "INSTRUCTIONS.md": b"instructions",
        }
        for name in omit:
            contents.pop(name)
        for name, data in contents.items():
            (root / name).write_bytes(data)
        manifest = "".join(f"{sha256(data)}  {name}\n" for name, data in sorted(contents.items())).encode()
        (root / "SHA256SUMS.txt").write_bytes(manifest)
        files = sorted([*contents, "BUILD-INFO.txt", "SHA256SUMS.txt"])
        info = {
            "name": "ghostline",
            "version": info_version or version,
            "date": date,
            "git_rev": "abc123",
            "git_dirty": "0",
            "manifest": "SHA256SUMS.txt",
            "manifest_sha256": sha256(manifest),
            "files": ",".join(files),
        }
        (root / "BUILD-INFO.txt").write_text(
            "".join(f"{key}={value}\n" for key, value in info.items()), encoding="utf-8"
        )
        path = self.adapter_builds / f"ghostline-{version}.zip"
        with zipfile.ZipFile(path, "x") as archive:
            archive.write(root, f"{root.name}/")
            for name in files:
                archive.write(root / name, f"{root.name}/{name}")
        shutil.rmtree(root)
        return path

    def test_cleanup_precedes_work_and_failure_leaves_no_old_release(self):
        nested = self.builds / "other" / "nested"
        nested.mkdir(parents=True)
        (nested / "data").touch()
        (self.builds / ".temporary").touch()
        with self.assertRaisesRegex(RuntimeError, "сбой"):
            with build_release.release_directory("1.0.10") as builds:
                self.assertEqual(list(builds.iterdir()), [])
                raise RuntimeError("сбой")
        self.assertEqual(list(self.builds.iterdir()), [])
        with build_release.release_directory("1.0.10") as builds:
            self.assertEqual(builds, self.builds)

    def test_second_build_cannot_clear_first_build(self):
        with build_release.release_directory("1.0.10") as builds:
            active = builds / "active"
            active.touch()
            with self.assertRaises(FileExistsError):
                with build_release.release_directory("1.0.11"):
                    self.fail("Параллельная сборка получила каталог")
            self.assertTrue(active.exists())

    def test_version_is_checked_before_removal(self):
        for version in ("1.0.9", "1.0.8"):
            with self.assertRaises(FileExistsError):
                with build_release.release_directory(version):
                    self.fail("Разрешена замена той же или более новой версии")
        self.assertTrue(self.previous.exists())

    def test_adapter_zip_is_verified_and_returned(self):
        path = self.write_adapter()
        dependency = build_release.verify_adapter_zip(path, None)
        self.assertEqual(dependency["version"], "0.1.1")
        self.assertEqual(dependency["sha256"], sha256(path.read_bytes()))
        self.assertEqual(set(dependency["files"]), set(build_release.ADAPTER_FILES))
        self.assertEqual(dependency["files"]["ghostline-agent.exe"], pe_x64())

    def test_old_adapter_is_rejected(self):
        path = self.write_adapter(date="2026-12-12T12:00:00Z")
        baseline = datetime(2026, 12, 12, 12, 30, tzinfo=timezone.utc)
        with self.assertRaisesRegex(ValueError, "не новее"):
            build_release.verify_adapter_zip(path, baseline)

    def test_ambiguous_adapter_is_rejected(self):
        self.write_adapter("0.1.1")
        second = self.write_adapter("0.1.2")
        with self.assertRaisesRegex(ValueError, "ровно один"):
            build_release.verify_adapter_zip(second, None)

    def test_adapter_outside_builds_is_rejected(self):
        path = self.write_adapter()
        outside = self.root / path.name
        shutil.copyfile(path, outside)
        with self.assertRaisesRegex(ValueError, "должен лежать"):
            build_release.verify_adapter_zip(outside, None)

    def test_adapter_without_agent_is_rejected(self):
        path = self.write_adapter(omit=("ghostline-agent.exe",))
        with self.assertRaisesRegex(ValueError, "нет файлов"):
            build_release.verify_adapter_zip(path, None)

    def test_agent_architecture_is_checked(self):
        build_release.check_pe_architecture(pe_x64(), "ghostline-agent.exe")
        wrong = b"MZ" + bytes(0x3E) + struct.pack("<I", 0x40)
        with self.assertRaisesRegex(ValueError, "Неверная архитектура"):
            build_release.check_pe_architecture(wrong, "ghostline-agent.exe")

    def test_corrupted_adapter_member_is_rejected(self):
        path = self.write_adapter()
        with zipfile.ZipFile(path) as source:
            items = [(info, source.read(info.filename)) for info in source.infolist()]
        with zipfile.ZipFile(path, "w") as target:
            for info, data in items:
                target.writestr(info, b"tampered" if info.filename.endswith("/ghostline.ini") else data)
        with self.assertRaisesRegex(ValueError, "SHA-256 файла сервиса IG"):
            build_release.verify_adapter_zip(path, None)

    def test_adapter_version_must_match_name(self):
        path = self.write_adapter(info_version="9.9.9")
        with self.assertRaisesRegex(ValueError, "не совпадает"):
            build_release.verify_adapter_zip(path, None)

    def test_pack_requires_adapter_composition(self):
        kit = self.root / "kit"
        kit.mkdir()
        for name in ("eidolon.exe", "README.md", "INSTRUCTIONS.md"):
            (kit / name).write_text(name, encoding="utf-8")
        for name in build_release.ADAPTER_FILES:
            (kit / name).write_text(name, encoding="utf-8")
        archive = self.builds / "eidolon-1.0.10.zip"
        metadata = {"name": "eidolon", "ghostline_version": "0.1.1", "ghostline_sha256": "a" * 64}
        for name in ("interlude.geodata.db", "20_18.l2j", "stage1-create.csv"):
            with self.subTest(unexpected=name):
                unexpected = kit / name
                unexpected.touch()
                with self.assertRaisesRegex(ValueError, "Нарушен состав"):
                    build_release.pack_release(kit, archive, metadata)
                self.assertFalse(archive.exists())
                unexpected.unlink()
        for invalid in ({}, {"ghostline_version": "0.1.1"}, {"ghostline_sha256": "a" * 64}):
            with self.assertRaises(ValueError):
                build_release.pack_release(kit, archive, invalid)
        self.assertFalse(archive.exists())
        build_release.pack_release(kit, archive, metadata)
        with zipfile.ZipFile(archive) as result:
            self.assertEqual(len(result.namelist()), 9)
            self.assertFalse(any(name.endswith((".csv", "/OFFLINE.md")) for name in result.namelist()))
            executables = sorted(name for name in result.namelist() if name.endswith(".exe"))
            self.assertEqual(executables, [
                "eidolon-1.0.10/eidolon.exe",
                "eidolon-1.0.10/ghostline-agent.exe",
                "eidolon-1.0.10/ghostline-launcher.exe",
            ])
            self.assertIn(b"ghostline_version=0.1.1", result.read("eidolon-1.0.10/BUILD-INFO.txt"))

    def test_cleanup_does_not_follow_links(self):
        external = self.source / "keep"
        external.touch()
        try:
            (self.builds / "link").symlink_to(self.source, target_is_directory=True)
        except OSError as error:
            self.skipTest(f"Система не разрешила создать ссылку: {error}")
        with build_release.release_directory("1.0.10") as builds:
            self.assertEqual(list(builds.iterdir()), [])
        self.builds.rmdir()
        self.builds.symlink_to(self.source, target_is_directory=True)
        with self.assertRaises(ValueError):
            with build_release.release_directory("1.0.11"):
                self.fail("Разрешена очистка каталога по ссылке")
        self.assertTrue(external.exists())
