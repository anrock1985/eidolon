"""Собирает релиз этапа 1 Eidolon для Windows x64."""

import argparse
import hashlib
import json
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import zipfile
from datetime import datetime, timezone
from pathlib import Path


MODULE = Path(__file__).resolve().parent
ROOT = MODULE.parent.parent
TARGET = "x86_64-pc-windows-gnu"
LINKER = "x86_64-w64-mingw32-gcc"
FIXTURES = ("existing", "create", "adapter", "wire-existing", "wire-create")
STAGE = ROOT / "plans" / "ig-packet-interface"
GHOSTLINE_AGENT = "ghostline-agent.exe"
RELEASE_NAME = re.compile(r"eidolon-([0-9]+)\.([0-9]+)\.([0-9]+)\.zip")


def build_executable():
    result = subprocess.run(
        ["cargo", "build", "--release", "--locked", "--offline", "--target", TARGET, "--message-format=json"],
        cwd=MODULE, stdout=subprocess.PIPE, text=True, check=True,
    )
    messages = [json.loads(line) for line in result.stdout.splitlines()]
    executable, = [Path(row["executable"]) for row in messages
                   if row.get("executable") and row["target"]["name"] == "lineage2-ig"]
    check_windows_executable(executable)
    return executable


def check_windows_executable(executable):
    with executable.open("rb") as binary:
        if binary.read(2) != b"MZ":
            raise ValueError(f"Отсутствует заголовок DOS в {executable.name}")
        binary.seek(0x3C)
        offset = binary.read(4)
        if len(offset) != 4:
            raise ValueError(f"Усечён заголовок DOS в {executable.name}")
        binary.seek(struct.unpack("<I", offset)[0])
        if binary.read(6) != b"PE\0\0\x64\x86":
            raise ValueError(f"Неверная архитектура {executable.name}")


def check_native_runs(directory):
    subprocess.run(["cargo", "test", "--locked", "--offline", "--quiet"], cwd=MODULE, check=True)
    for fixture in FIXTURES:
        log = directory / "logs" / fixture / "debug.log"
        log.parent.mkdir(parents=True)
        subprocess.run(
            ["cargo", "run", "--quiet", "--locked", "--offline", "--", "stage1-replay",
             ROOT / "ig" / "fixtures" / f"stage1-{fixture}.csv", log],
            cwd=MODULE, check=True,
        )
        if "result=success stage=Complete" not in log.read_text(encoding="utf-8").splitlines()[-1]:
            raise ValueError(f"В журнале {fixture} отсутствует подтверждение завершения")


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def version_from_cargo():
    metadata = subprocess.check_output(
        ["cargo", "metadata", "--locked", "--offline", "--no-deps", "--format-version", "1"], cwd=MODULE,
    )
    package, = json.loads(metadata)["packages"]
    version = package["version"]
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
        raise ValueError("Версия в Cargo.toml должна иметь формат A.B.C")
    return version


def git_output(*arguments):
    return subprocess.check_output(["git", "-C", ROOT, *arguments], text=True).strip()


def copy_ghostline(source, destination):
    metadata = dict(
        line.split("=", 1)
        for line in (source / "BUILD-INFO.txt").read_text(encoding="utf-8").splitlines()
        if "=" in line
    )
    version = metadata.get("version", "")
    if metadata.get("name") != "ghostline" or not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
        raise ValueError("BUILD-INFO.txt не описывает версионный комплект Ghostline")
    if tuple(map(int, version.split("."))) < (0, 1, 239):
        raise ValueError("Для обязательного дампа игровых пакетов требуется Ghostline 0.1.239 или новее")
    manifest = (source / "SHA256SUMS.txt").read_bytes()
    if sha256(manifest) != metadata.get("manifest_sha256"):
        raise ValueError("Не совпадает SHA-256 манифеста Ghostline")

    expected = {}
    for line in manifest.decode("utf-8").splitlines():
        match = re.fullmatch(r"([0-9a-fA-F]{64}) [ *](.+)", line)
        if not match or match[2] in expected:
            raise ValueError("Некорректная или дублирующаяся запись SHA256SUMS.txt Ghostline")
        expected[match[2]] = match[1].lower()

    data = (source / GHOSTLINE_AGENT).read_bytes()
    if sha256(data) != expected.get(GHOSTLINE_AGENT):
        raise ValueError(f"Не совпадает SHA-256 файла Ghostline: {GHOSTLINE_AGENT}")
    agent = destination / GHOSTLINE_AGENT
    agent.write_bytes(data)
    check_windows_executable(agent)
    return version, sha256(manifest)


def write_readme(kit, version, ghostline_version, timestamp):
    (kit / "README.md").write_text(
        f"""# Eidolon {version} — проверочный релиз этапа 1

Комплект для Windows x64. Дата сборки: {timestamp}. Ghostline: {ghostline_version}.

Релиз подготовлен, чтобы из одного архива проверить офлайн-сценарий и живой
запуск клиента с входом существующим персонажем. Откройте `eidolon.exe`
двойным щелчком и выберите проверку в меню. Подробные шаги и признаки успеха —
в [INSTRUCTIONS.md](INSTRUCTIONS.md).

| Файл | Назначение |
|---|---|
| `eidolon.exe` | Единственная точка запуска: меню, целостность, офлайн-сценарии и живой вход |
| `stage1-*.csv` | Синтетические записи для офлайн-проверки |
| `ghostline-agent.exe` | Служебный агент; Eidolon запускает и настраивает его через внешний интерфейс |
| `OFFLINE.md` | Подробности автономного прогона и расшифровка журналов |
| `BUILD-INFO.txt`, `SHA256SUMS.txt` | Ревизия, версии, состав и контрольные суммы |

Проверены нативные тесты, пять офлайн-прогонов, архитектура EXE и файлы архива.
Запуск на Windows проверяет получатель. Игра и реквизиты в комплект не входят.
Создание персонажа проверяется в офлайн-повторе. Для живого входа доступны
выбор цели, проверка подхода и маршрут к трём целям с сообщением в чат.
Для маршрута рядом с `eidolon.exe` нужен каталог `geodata` с файлами
`XX_YY.l2j`; в этот ZIP он не входит и передаётся отдельно вместе с версией
клиента.
""",
        encoding="utf-8",
    )


def pack_release(kit, archive, build_info):
    files = sorted(path.relative_to(kit).as_posix() for path in kit.rglob("*") if path.is_file())
    contents = {name: sha256((kit / name).read_bytes()) for name in files}
    manifest = "".join(f"{digest}  {name}\n" for name, digest in contents.items()).encode("utf-8")
    (kit / "SHA256SUMS.txt").write_bytes(manifest)

    files = sorted([*files, "BUILD-INFO.txt", "SHA256SUMS.txt"])
    build_info.update(manifest="SHA256SUMS.txt", manifest_sha256=sha256(manifest), files=",".join(files))
    (kit / "BUILD-INFO.txt").write_text(
        "".join(f"{key}={value}\n" for key, value in build_info.items()), encoding="utf-8"
    )
    archive_members = {f"{archive.stem}/{name}": name for name in files}
    with zipfile.ZipFile(archive, "x", compression=zipfile.ZIP_DEFLATED) as output:
        for member, name in archive_members.items():
            output.write(kit / name, member)
    with zipfile.ZipFile(archive) as check:
        if sorted(check.namelist()) != sorted(archive_members) or check.testzip():
            raise ValueError("Повреждён ZIP или изменён состав")
        for member, name in archive_members.items():
            expected = contents[name] if name in contents else sha256((kit / name).read_bytes())
            if sha256(check.read(member)) != expected:
                raise ValueError(f"Неверная контрольная сумма файла в ZIP: {name}")


def publish_release(archive, destination, version):
    builds = destination.parent
    lock = builds / ".eidolon-release.lock"
    try:
        lock.mkdir()
    except FileExistsError as error:
        raise FileExistsError(f"Каталог публикации уже занят: {lock}") from error

    try:
        release_version = tuple(map(int, version.split(".")))
        older_releases = []
        for path in builds.iterdir():
            match = RELEASE_NAME.fullmatch(path.name)
            if not match or path.is_symlink() or not path.is_file():
                continue
            if tuple(map(int, match.groups())) >= release_version:
                raise FileExistsError(f"Уже опубликован релиз той же или более новой версии: {path}")
            older_releases.append(path)

        displaced = []
        try:
            for path in older_releases:
                backup = lock / path.name
                path.rename(backup)
                displaced.append((path, backup))
            os.link(archive, destination)
        except OSError:
            for path, backup in reversed(displaced):
                backup.rename(path)
            raise

        for _, backup in displaced:
            backup.unlink()
    finally:
        # При прерванном восстановлении не удаляем оставшиеся резервные файлы.
        if not any(lock.iterdir()):
            lock.rmdir()


def build_release(ghostline):
    linker_key = "CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER"
    linker = os.environ.setdefault(linker_key, LINKER)
    for tool in ("cargo", "git", linker):
        if not shutil.which(tool):
            raise ValueError(f"Не найдена программа: {tool}")
    version = version_from_cargo()
    destination = ROOT / "builds" / f"eidolon-{version}.zip"
    if destination.exists() or destination.is_symlink():
        raise FileExistsError(f"Релиз версии {version} уже существует: {destination}")
    destination.parent.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=destination.parent) as temp:
        work = Path(temp)
        kit = work / "kit"
        kit.mkdir()
        print("Проверка комплекта Ghostline", flush=True)
        ghostline_version, ghostline_manifest = copy_ghostline(ghostline, kit)
        timestamp = datetime.now(timezone.utc).isoformat(timespec="seconds")
        build_info = {
            "name": "eidolon",
            "purpose": "Проверочный релиз этапа 1",
            "version": version,
            "date": timestamp,
            "git_rev": git_output("rev-parse", "HEAD"),
            "git_dirty": int(bool(git_output("status", "--porcelain"))),
            "rust_target": TARGET,
            "ghostline_version": ghostline_version,
            "ghostline_manifest_sha256": ghostline_manifest,
            "windows_acceptance": "pending",
        }
        print("Нативные тесты и пять офлайн-прогонов", flush=True)
        check_native_runs(work)
        print(f"Сборка eidolon.exe ({TARGET})", flush=True)
        shutil.copyfile(build_executable(), kit / "eidolon.exe")
        for fixture in FIXTURES:
            path = ROOT / "ig" / "fixtures" / f"stage1-{fixture}.csv"
            shutil.copyfile(path, kit / path.name)
        shutil.copyfile(STAGE / "release-operator.md", kit / "INSTRUCTIONS.md")
        shutil.copyfile(STAGE / "offline-kit.md", kit / "OFFLINE.md")
        write_readme(kit, version, ghostline_version, timestamp)
        print("Упаковка и проверка файлов ZIP", flush=True)
        archive = work / destination.name
        pack_release(kit, archive, build_info)
        publish_release(archive, destination, version)
        return destination


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--ghostline", type=Path, required=True, help="каталог распакованного комплекта Ghostline")
    arguments = parser.parse_args()
    try:
        print(f"Архив для переноса: {build_release(arguments.ghostline.resolve())}")
    except (OSError, ValueError, subprocess.CalledProcessError, zipfile.BadZipFile) as error:
        print(f"Релиз не собран: {error}", file=sys.stderr)
        sys.exit(1)
