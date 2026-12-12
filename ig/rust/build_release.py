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
from contextlib import contextmanager
from datetime import datetime, timezone
from pathlib import Path


MODULE = Path(__file__).resolve().parent
ROOT = MODULE.parent.parent
TARGET = "x86_64-pc-windows-gnu"
LINKER = "x86_64-w64-mingw32-gcc"
FIXTURES = ("existing", "create", "adapter", "wire-existing", "wire-create")
STAGE = ROOT / "docs" / "plans" / "01-01-ig-packet-interface"
ADAPTER_BUILDS = ROOT.parent / "ghostline" / "builds"
ADAPTER_FILES = (
    "ghostline-agent.exe",
    "ghostline-launcher.exe",
    "ghostline.ini",
    "error-catalog.md",
)
RELEASE_NAME = re.compile(r"eidolon-([0-9]+)\.([0-9]+)\.([0-9]+)\.zip")
ADAPTER_NAME = re.compile(r"ghostline-([0-9]+)\.([0-9]+)\.([0-9]+)\.zip")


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


def check_pe_architecture(data, name):
    if data[:2] != b"MZ":
        raise ValueError(f"Отсутствует заголовок DOS в {name}")
    if len(data) < 0x40:
        raise ValueError(f"Усечён заголовок DOS в {name}")
    offset = struct.unpack("<I", data[0x3C:0x40])[0]
    if data[offset:offset + 6] != b"PE\0\0\x64\x86":
        raise ValueError(f"Неверная архитектура {name}")


def check_windows_executable(executable):
    check_pe_architecture(executable.read_bytes(), executable.name)


def check_native_runs(directory):
    subprocess.run(["cargo", "test", "--locked", "--offline", "--quiet"], cwd=MODULE, check=True)
    for fixture in FIXTURES:
        log = directory / "logs" / fixture / "debug.log"
        log.parent.mkdir(parents=True)
        # Повторы идут с признаком standalone: так бинарник не запрашивает UAC
        # на Windows. Сам релизный EXE ниже собирается без этого признака.
        subprocess.run(
            ["cargo", "run", "--quiet", "--locked", "--offline", "--features", "standalone", "--",
             "stage1-replay", ROOT / "ig" / "fixtures" / f"stage1-{fixture}.csv", log],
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


def read_info(data, label="BUILD-INFO.txt"):
    fields = {}
    for line in data.decode("utf-8").splitlines():
        key, separator, value = line.partition("=")
        if not separator or not key or key in fields:
            raise ValueError(f"Повреждена строка или повторяется ключ в {label}")
        fields[key] = value
    return fields


def release_date(value):
    try:
        parsed = datetime.fromisoformat(value.replace("Z", "+00:00"))
    except ValueError as error:
        raise ValueError(f"Неверная дата выпуска: {value}") from error
    return parsed if parsed.tzinfo else parsed.replace(tzinfo=timezone.utc)


def newest_archive_date(builds):
    """Дата последнего выпуска Eidolon до очистки каталога."""
    if builds.is_symlink() or not builds.is_dir():
        return None
    dates = []
    for path in builds.iterdir():
        if not (RELEASE_NAME.fullmatch(path.name) and path.is_file()):
            continue
        try:
            with zipfile.ZipFile(path) as archive:
                fields = read_info(archive.read(f"{path.stem}/BUILD-INFO.txt"), path.name)
                dates.append(release_date(fields["date"]))
        except (KeyError, zipfile.BadZipFile) as error:
            raise ValueError(f"Повреждён прежний выпуск Eidolon: {path}") from error
    return max(dates, default=None)


def verify_adapter_zip(path, baseline):
    """Проверяет готовый сервис IG этой попытки и возвращает файлы зависимости."""
    path = Path(path).resolve()
    expected = ADAPTER_BUILDS.resolve()
    if not expected.is_dir():
        raise ValueError(f"Нет каталога с выпуском сервиса IG: {expected}")
    if path.parent != expected or not path.is_file():
        raise ValueError(f"ZIP сервиса IG должен лежать в {expected}: {path}")
    match = ADAPTER_NAME.fullmatch(path.name)
    if not match:
        raise ValueError(f"Неверное имя ZIP сервиса IG: {path.name}")
    candidates = sorted(item for item in expected.iterdir()
                        if ADAPTER_NAME.fullmatch(item.name) and item.is_file())
    if candidates != [path]:
        raise ValueError("В каталоге выпусков должен быть ровно один новый ZIP сервиса IG")
    version = ".".join(match.groups())
    archive_digest = sha256(path.read_bytes())
    with zipfile.ZipFile(path) as archive:
        if archive.testzip():
            raise ValueError("Повреждён ZIP сервиса IG")
        root = path.stem
        names = set()
        for member in archive.infolist():
            if member.filename == f"{root}/":
                continue
            if not member.filename.startswith(f"{root}/"):
                raise ValueError("ZIP сервиса IG содержит файлы вне корня версии")
            name = member.filename[len(root) + 1:]
            if not name or "/" in name or "\\" in name or ":" in name:
                raise ValueError("В ZIP сервиса IG ожидаются файлы верхнего уровня")
            names.add(name)
        fields = read_info(archive.read(f"{root}/BUILD-INFO.txt"), "BUILD-INFO сервиса IG")
        for key in ("name", "version", "date", "git_rev", "manifest", "manifest_sha256", "files"):
            if not fields.get(key):
                raise ValueError(f"В BUILD-INFO сервиса IG нет поля {key}")
        if fields["name"] != "ghostline" or fields["version"] != version:
            raise ValueError("Версия или имя сервиса IG не совпадает с именем ZIP")
        if sorted(fields["files"].split(",")) != sorted(names):
            raise ValueError("Состав ZIP сервиса IG расходится с BUILD-INFO")
        manifest = archive.read(f"{root}/{fields['manifest']}")
        if sha256(manifest) != fields["manifest_sha256"]:
            raise ValueError("Не совпадает SHA-256 манифеста сервиса IG")
        checksums = {}
        for line in manifest.decode("utf-8").splitlines():
            entry = re.fullmatch(r"([0-9a-fA-F]{64}) [ *](.+)", line)
            if not entry or entry.group(2) in checksums:
                raise ValueError("Повреждена строка манифеста сервиса IG")
            checksums[entry.group(2)] = entry.group(1).lower()
        if set(checksums) != names - {"BUILD-INFO.txt", fields["manifest"]}:
            raise ValueError("Манифест сервиса IG не соответствует составу архива")
        for name, digest in checksums.items():
            if sha256(archive.read(f"{root}/{name}")) != digest:
                raise ValueError(f"Не совпадает SHA-256 файла сервиса IG: {name}")
        missing = [name for name in ADAPTER_FILES if name not in names]
        if missing:
            raise ValueError(f"В ZIP сервиса IG нет файлов: {missing}")
        if baseline is not None and release_date(fields["date"]) <= baseline:
            raise ValueError("ZIP сервиса IG не новее предыдущего выпуска Eidolon")
        contents = {name: archive.read(f"{root}/{name}") for name in ADAPTER_FILES}
    check_pe_architecture(contents["ghostline-agent.exe"], "ghostline-agent.exe")
    return {
        "version": version,
        "sha256": archive_digest,
        "date": fields["date"],
        "git_rev": fields["git_rev"],
        "files": contents,
    }


def write_readme(kit, version, timestamp, dependency):
    (kit / "README.md").write_text(
        f"""# Eidolon {version} — проверка этапа 1 через API IG

Комплект для Windows 11 x64 собран {timestamp}. Он содержит Eidolon,
готовый сервис IG {dependency["version"]} и пять синтетических записей.

Исходный ZIP сервиса IG: SHA-256 `{dependency["sha256"]}`.

Распакуйте ZIP, дважды щёлкните по `eidolon.exe` и выберите проверку в меню.
Порядок действий и признаки успеха приведены в [INSTRUCTIONS.md](INSTRUCTIONS.md).

| Компонент | Назначение |
|---|---|
| `eidolon.exe` | Меню проверок, живой вход, маршрут и журналы |
| Агент | Eidolon запускает его для работы с API IG |
| Лаунчер и настройки | Вспомогательные файлы сервиса IG |
| `error-catalog.md` | Коды `ERR-GL-*` и действия |
| `stage1-*.csv` | Пять контрольных записей |
| `OFFLINE.md` | Описание записей и разбор ошибок |
| `BUILD-INFO.txt`, `SHA256SUMS.txt` | Версии, состав и контрольные суммы |

Живые сценарии требуют Windows, установленного клиента LS [x10] и профиля
`Pawn`. Сборщик проверяет нативные тесты, пять прогонов, архитектуру EXE,
состав ZIP и сервис IG из этой же попытки. Запуск на Windows требует
отдельного подтверждения.
""",
        encoding="utf-8",
    )


def pack_release(kit, archive, build_info):
    files = sorted(path.relative_to(kit).as_posix() for path in kit.rglob("*") if path.is_file())
    expected_files = {"eidolon.exe", "README.md", "INSTRUCTIONS.md", "OFFLINE.md"}
    expected_files.update(ADAPTER_FILES)
    expected_files.update(f"stage1-{fixture}.csv" for fixture in FIXTURES)
    if set(files) != expected_files:
        raise ValueError("Нарушен состав связанного выпуска Eidolon")
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", build_info.get("ghostline_version", "")):
        raise ValueError("В сведениях выпуска нет версии сервиса IG")
    if not re.fullmatch(r"[0-9a-f]{64}", build_info.get("ghostline_sha256", "")):
        raise ValueError("В сведениях выпуска нет SHA-256 сервиса IG")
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


@contextmanager
def release_directory(version):
    builds = ROOT / "builds"
    # Блокировка должна пережить очистку и защищать весь прогон до публикации ZIP.
    lock = ROOT / ".eidolon-release.lock"
    try:
        lock.mkdir()
    except FileExistsError as error:
        raise FileExistsError(f"Каталог сборки уже занят: {lock}") from error

    try:
        if builds.is_symlink() or builds.is_mount():
            raise ValueError(f"Для сборки нужен обычный каталог: {builds}")
        if builds.exists():
            release_version = tuple(map(int, version.split(".")))
            for path in builds.iterdir():
                match = RELEASE_NAME.fullmatch(path.name)
                if match and path.is_file() and tuple(map(int, match.groups())) >= release_version:
                    raise FileExistsError(f"Уже опубликован релиз той же или более новой версии: {path}")

            print(f"Очистка каталога релизов: {builds}", flush=True)
            shutil.rmtree(builds)
        builds.mkdir()
        yield builds
    finally:
        lock.rmdir()


def build_release(adapter_zip):
    linker_key = "CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER"
    linker = os.environ.setdefault(linker_key, LINKER)
    windres = os.environ.setdefault("EIDOLON_WINDRES", "x86_64-w64-mingw32-windres")
    for tool in ("cargo", "git", linker, windres):
        if not shutil.which(tool):
            raise ValueError(f"Не найдена программа: {tool}")
    version = version_from_cargo()
    builds = ROOT / "builds"
    baseline = newest_archive_date(builds)
    dependency = verify_adapter_zip(adapter_zip, baseline)
    with release_directory(version) as builds, tempfile.TemporaryDirectory(dir=builds) as temp:
        destination = builds / f"eidolon-{version}.zip"
        work = Path(temp)
        kit = work / "kit"
        kit.mkdir()
        timestamp = datetime.now(timezone.utc).isoformat(timespec="seconds")
        build_info = {
            "name": "eidolon",
            "purpose": "Проверка этапа 1 через API IG",
            "version": version,
            "date": timestamp,
            "git_rev": git_output("rev-parse", "HEAD"),
            "git_dirty": int(bool(git_output("status", "--porcelain"))),
            "rust_target": TARGET,
            "ghostline_version": dependency["version"],
            "ghostline_sha256": dependency["sha256"],
            "ghostline_date": dependency["date"],
            "ghostline_git_rev": dependency["git_rev"],
            "windows_acceptance": "pending",
        }
        print("Нативные тесты и пять офлайн-прогонов", flush=True)
        check_native_runs(work)
        print(f"Сборка eidolon.exe ({TARGET})", flush=True)
        shutil.copyfile(build_executable(), kit / "eidolon.exe")
        for fixture in FIXTURES:
            path = ROOT / "ig" / "fixtures" / f"stage1-{fixture}.csv"
            shutil.copyfile(path, kit / path.name)
        for name, data in dependency["files"].items():
            (kit / name).write_bytes(data)
        shutil.copyfile(STAGE / "release-operator.md", kit / "INSTRUCTIONS.md")
        shutil.copyfile(STAGE / "offline-kit.md", kit / "OFFLINE.md")
        write_readme(kit, version, timestamp, dependency)
        print("Упаковка и проверка файлов ZIP", flush=True)
        archive = work / destination.name
        pack_release(kit, archive, build_info)
        os.link(archive, destination)
        return destination


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--ghostline-zip", type=Path, required=True,
        help="Путь к ZIP сервиса IG в каталоге выпусков текущей попытки",
    )
    args = parser.parse_args()
    try:
        print(f"Архив для переноса: {build_release(args.ghostline_zip)}")
    except (OSError, ValueError, subprocess.CalledProcessError, zipfile.BadZipFile) as error:
        print(f"Релиз не собран: {error}", file=sys.stderr)
        sys.exit(1)
