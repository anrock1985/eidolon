"""Собирает автономную проверку Eidolon для Windows 11 x64 на машине разработчика."""

import hashlib
import json
import shutil
import struct
import subprocess
import tempfile
import zipfile
from datetime import date
from pathlib import Path


MODULE = Path(__file__).resolve().parent
ROOT = MODULE.parent.parent
TARGET = "x86_64-pc-windows-gnu"
FIXTURES = ("existing", "create", "adapter", "wire-existing", "wire-create")


def build_executable(*arguments):
    result = subprocess.run(
        ["cargo", *arguments, "--release", "--locked", "--offline", "--target", TARGET, "--message-format=json"],
        cwd=MODULE, stdout=subprocess.PIPE, text=True, check=True,
    )
    messages = [json.loads(line) for line in result.stdout.splitlines()]
    executable, = [Path(row["executable"]) for row in messages
                   if row.get("executable") and row["target"]["name"] == "lineage2-ig"]
    with executable.open("rb") as binary:
        if binary.read(2) != b"MZ":
            raise ValueError(f"Отсутствует заголовок DOS в {executable.name}")
        binary.seek(0x3C)
        binary.seek(struct.unpack("<I", binary.read(4))[0])
        if binary.read(6) != b"PE\0\0\x64\x86":
            raise ValueError(f"Неверная архитектура {executable.name}")
    return executable


def check_native_runs(directory):
    subprocess.run(["cargo", "test", "--locked", "--offline", "--quiet"], cwd=MODULE, check=True)
    for fixture in FIXTURES:
        log = directory / f"{fixture}.log"
        subprocess.run(
            ["cargo", "run", "--quiet", "--locked", "--offline", "--", "stage1-replay",
             ROOT / "ig" / "fixtures" / f"stage1-{fixture}.csv", log],
            cwd=MODULE, check=True,
        )
        if "result=success stage=Complete" not in log.read_text(encoding="utf-8").splitlines()[-1]:
            raise ValueError(f"В журнале {fixture} отсутствует подтверждение завершения")


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def build_kit():
    metadata = subprocess.check_output(
        ["cargo", "metadata", "--locked", "--offline", "--no-deps", "--format-version", "1"], cwd=MODULE,
    )
    package, = json.loads(metadata)["packages"]
    version = package["version"]
    destination = ROOT / "builds" / f"ig-stage1-replay-{version}"
    if destination.exists():
        raise SystemExit(f"Комплект версии {version} уже существует: {destination}")
    destination.parent.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=destination.parent) as temp:
        work = Path(temp)
        kit = work / "kit"
        kit.mkdir()
        check_native_runs(work)
        shutil.copyfile(build_executable("build"), kit / "lineage2-ig.exe")
        shutil.copyfile(build_executable("test", "--no-run"), kit / "session-tests.exe")
        for fixture in FIXTURES:
            path = ROOT / "ig" / "fixtures" / f"stage1-{fixture}.csv"
            shutil.copyfile(path, kit / path.name)
        launcher = MODULE / "run-stage1-replay.cmd"
        (kit / launcher.name).write_bytes(launcher.read_text(encoding="ascii").replace("\n", "\r\n").encode("ascii"))
        guide = (ROOT / "docs/guide/37-offline-kit.md").read_text(encoding="utf-8")
        title, instructions = guide.split("\n", 1)
        (kit / "README.md").write_text(f"{title}\n\nВерсия **{version}**, дата сборки **{date.today()}**.\n{instructions}", encoding="utf-8")
        shutil.copyfile(MODULE / "INVARIANTS.md", kit / "INVARIANTS.md")
        contents = {path.name: sha256(path.read_bytes()) for path in sorted(kit.iterdir())}
        manifest = kit / "SHA256SUMS.txt"
        manifest.write_text("".join(f"{digest}  {name}\n" for name, digest in contents.items()), encoding="utf-8")
        archive = kit / f"eidolon-session-replay-{version}-win-x64.zip"
        with zipfile.ZipFile(archive, "x", compression=zipfile.ZIP_DEFLATED) as output:
            for name in [*contents, manifest.name]:
                output.write(kit / name, name)
        with zipfile.ZipFile(archive) as check:
            if set(check.namelist()) != set(contents) | {manifest.name} or check.testzip():
                raise ValueError("Повреждён ZIP или изменён состав")
            for name, expected in contents.items():
                if sha256(check.read(name)) != expected:
                    raise ValueError(f"Неверная контрольная сумма {name}")
        kit.rename(destination)
        print(destination / archive.name)


if __name__ == "__main__":
    build_kit()
