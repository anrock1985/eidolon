#!/usr/bin/env python3
"""Полный локальный связанный выпуск Eidolon и сервиса IG для Windows на macOS.

Запуск без параметров выполняет одну попытку выпуска по решению пользователя
(REQUIREMENT-INFRA-RELEASE-03): проверяет подготовку обоих проектов, увеличивает
патч версии, собирает и проверяет сервис IG, затем Eidolon, вписывает результат
в текущую итерацию и карточки, синхронизирует документацию и печатает отчёт.

Скрипт не создаёт коммиты и не изменяет удалённый Git. Сборщики сами очищают
только каталог builds своего проекта. --check выполняет только проверку.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import zipfile
from dataclasses import dataclass
from datetime import datetime
from pathlib import Path
from typing import Sequence


ROOT = Path(__file__).resolve().parent
EIDOLON_RUST = ROOT / "ig"
ACTIVE_PLAN = Path("docs/plans/02-01-ig-interlude/README.md")
RELEASE_VERIFY = ROOT / ".agents" / "skills" / "l2bot-release" / "scripts" / "verify_release.py"
DOCS_CHECK = ROOT / ".agents" / "skills" / "l2bot-docs" / "scripts" / "check_docs.py"
VERSION_RE = re.compile(r"[0-9]+\.[0-9]+\.[0-9]+")
ZIP_VERSION_RE = re.compile(r"^(.+)-([0-9]+\.[0-9]+\.[0-9]+)\.zip$")
LOCK_SUFFIX = ".release.lock"


class ReleaseError(RuntimeError):
    """Нарушение условия выпуска или сбой обязательного шага."""


@dataclass
class Journal:
    path: Path | None = None

    def __post_init__(self) -> None:
        if self.path is not None:
            self.path.parent.mkdir(parents=True, exist_ok=True)
            self.path.write_text("", encoding="utf-8")

    def line(self, text: str = "") -> None:
        print(text, flush=True)
        if self.path is not None:
            with self.path.open("a", encoding="utf-8") as stream:
                stream.write(text + "\n")

    def block(self, text: str) -> None:
        for line in text.splitlines():
            self.line(line)


def parse_version(value: str) -> tuple[int, int, int]:
    if not VERSION_RE.fullmatch(value):
        raise ReleaseError(f"Версия должна иметь формат A.B.C: {value}")
    major, minor, patch = (int(part) for part in value.split("."))
    return major, minor, patch


def version_text(value: tuple[int, int, int]) -> str:
    return ".".join(str(part) for part in value)


def bump_patch(value: tuple[int, int, int]) -> tuple[int, int, int]:
    return value[0], value[1], value[2] + 1


def run_capture(command: Sequence[str], cwd: Path) -> str:
    result = subprocess.run(command, cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    if result.returncode:
        message = result.stderr.strip() or result.stdout.strip()
        raise ReleaseError(f"Команда завершилась с кодом {result.returncode}: {' '.join(command)}\n{message}")
    return result.stdout.strip()


def run(command: Sequence[str], cwd: Path, journal: Journal, title: str | None = None) -> None:
    if title:
        journal.line()
        journal.line(f"== {title} ==")
    journal.line(f"$ {' '.join(str(part) for part in command)}")
    process = subprocess.Popen(
        [str(part) for part in command],
        cwd=cwd,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        bufsize=1,
    )
    assert process.stdout is not None
    for line in process.stdout:
        journal.line(line.rstrip("\n"))
    code = process.wait()
    if code:
        raise ReleaseError(f"Команда завершилась с кодом {code}: {' '.join(str(part) for part in command)}")
    journal.line()


def sha256_file(path: Path) -> str:
    checksum = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            checksum.update(chunk)
    return checksum.hexdigest()


def git_snapshot(root: Path) -> dict[str, object]:
    top = Path(run_capture(["git", "rev-parse", "--show-toplevel"], root)).resolve()
    if top != root.resolve():
        raise ReleaseError(f"Ожидался корень Git {root}, получен {top}")
    revision = run_capture(["git", "rev-parse", "HEAD"], root)
    status = subprocess.run(
        ["git", "status", "--porcelain"], cwd=root, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, check=True
    ).stdout
    files = subprocess.run(
        ["git", "ls-files", "-co", "--exclude-standard", "-z"],
        cwd=root,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        check=True,
    ).stdout
    checksum = hashlib.sha256()
    count = 0
    for raw in sorted(item for item in files.split(b"\0") if item):
        relative = raw.decode("utf-8", errors="surrogateescape")
        path = root / relative
        checksum.update(relative.encode("utf-8", errors="surrogateescape") + b"\0")
        if path.is_symlink():
            checksum.update(b"L" + os.readlink(path).encode("utf-8", errors="surrogateescape") + b"\0")
            continue
        if not path.is_file():
            continue
        mode = path.stat().st_mode
        checksum.update(b"F" + f"{mode & 0o111:o}".encode() + b"\0")
        with path.open("rb") as stream:
            for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                checksum.update(chunk)
        checksum.update(b"\0")
        count += 1
    return {
        "revision": revision,
        "short": revision[:7],
        "dirty": bool(status.strip()),
        "inputs": checksum.hexdigest(),
        "files": count,
    }


def discover_service(argument: str | None) -> Path:
    if argument:
        root = Path(argument).expanduser().resolve()
    else:
        parent = ROOT.parent
        candidates = [
            path.resolve()
            for path in parent.iterdir()
            if path.is_dir()
            and path.resolve() != ROOT
            and (path / "scripts" / "build_release.py").is_file()
            and (path / "build-release.sh").is_file()
            and (path / "Cargo.toml").is_file()
        ]
        if len(candidates) != 1:
            raise ReleaseError(
                "Не удалось однозначно найти соседний проект сервиса IG. "
                "Укажите его каталог параметром --service-dir."
            )
        root = candidates[0]
    for required in (
        root / "Cargo.toml",
        root / "Cargo.lock",
        root / "build-release.sh",
        root / "scripts" / "build_release.py",
        root / "docs" / "sync" / "pair.py",
    ):
        if not required.is_file():
            raise ReleaseError(f"В каталоге сервиса IG нет обязательного файла: {required}")
    return root


def check_tools(journal: Journal) -> None:
    cc32 = os.environ.get("CC32", "i686-w64-mingw32-gcc")
    cc64 = os.environ.get("CC64", "x86_64-w64-mingw32-gcc")
    linker = os.environ.get("CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER", cc64)
    windres = os.environ.get("EIDOLON_WINDRES", "x86_64-w64-mingw32-windres")
    required = ("cargo", "git", "python3", cc32, cc64, linker, windres)
    missing = [tool for tool in required if shutil.which(tool) is None]
    if missing:
        raise ReleaseError(f"Не найдены обязательные инструменты: {', '.join(missing)}")
    journal.line("Инструменты:")
    for command in (["cargo", "--version"], ["rustc", "--version"], ["git", "--version"], ["python3", "--version"]):
        journal.line(f"  {run_capture(command, ROOT)}")


def check_builds_path(root: Path, label: str) -> None:
    builds = root / "builds"
    if builds.is_symlink():
        raise ReleaseError(f"{label}: builds/ не должен быть символической ссылкой")
    if builds.exists() and not builds.is_dir():
        raise ReleaseError(f"{label}: builds/ должен быть обычным каталогом")
    if builds.exists() and builds.is_mount():
        raise ReleaseError(f"{label}: builds/ не должен быть точкой монтирования")


def check_builds_contents(root: Path, label: str, project_name: str) -> None:
    builds = root / "builds"
    if not builds.is_dir():
        return
    foreign = []
    for path in sorted(builds.iterdir()):
        match = ZIP_VERSION_RE.fullmatch(path.name)
        if match is None or match.group(1) != project_name or path.is_symlink() or not path.is_file():
            foreign.append(path.name)
    if foreign:
        raise ReleaseError(
            f"{label}: в builds/ есть посторонние или ценные данные ({', '.join(foreign)}). "
            "Перенесите их за пределы builds/: сборщик очищает каталог целиком."
        )


def check_locks(root: Path, label: str) -> None:
    locks = sorted(path for path in root.iterdir() if path.name.endswith(LOCK_SUFFIX))
    if locks:
        raise ReleaseError(
            f"{label}: найден каталог блокировки сборщика ({', '.join(path.name for path in locks)}). "
            "Дождитесь завершения другой сборки или убедитесь, что она остановлена."
        )


def metadata(manifest_dir: Path) -> tuple[set[str], list[dict[str, object]]]:
    output = run_capture(
        ["cargo", "metadata", "--locked", "--offline", "--no-deps", "--format-version", "1"],
        manifest_dir,
    )
    data = json.loads(output)
    members = set(data.get("workspace_members", []))
    packages = data.get("packages", [])
    workspace = [package for package in packages if not members or package.get("id") in members]
    if not workspace:
        raise ReleaseError(f"Не удалось определить пакеты workspace: {manifest_dir}")
    return members, workspace


def workspace_info(manifest_dir: Path) -> tuple[str, set[str], set[str]]:
    _, packages = metadata(manifest_dir)
    versions = {str(package.get("version", "")) for package in packages}
    if len(versions) != 1:
        raise ReleaseError(f"В workspace {manifest_dir} должны совпадать версии всех пакетов: {sorted(versions)}")
    version = versions.pop()
    parse_version(version)
    names = {str(package["name"]) for package in packages}
    return version, names, {str(package["id"]) for package in packages}


def build_zip_version(project_name: str, builds: Path) -> tuple[int, int, int] | None:
    if not builds.is_dir() or builds.is_symlink():
        return None
    versions = []
    for path in builds.iterdir():
        if not path.is_file():
            continue
        match = ZIP_VERSION_RE.fullmatch(path.name)
        if match and match.group(1) == project_name:
            versions.append(parse_version(match.group(2)))
    return max(versions) if versions else None


def choose_version(
    label: str,
    current: str,
    builds: Path,
    project_name: str,
    explicit: str | None,
    recorded: Sequence[str] = (),
) -> str:
    current_tuple = parse_version(current)
    known = [parse_version(value) for value in recorded]
    latest = build_zip_version(project_name, builds)
    if latest is not None:
        known.append(latest)
    latest = max(known) if known else None
    if explicit:
        target = explicit
        parse_version(target)
        target_tuple = parse_version(target)
    elif latest is None or current_tuple > latest:
        target_tuple = current_tuple
        target = current
    else:
        target_tuple = bump_patch(latest)
        target = version_text(target_tuple)
    if latest is not None and target_tuple <= latest:
        raise ReleaseError(
            f"{label}: версия {target} уже выпущена или не новее последней ({version_text(latest)}). "
            "Укажите следующий номер."
        )
    return target


def recorded_versions(root: Path) -> tuple[list[str], list[str]]:
    """Учитываем выпуски завершённых планов даже после очистки builds/."""
    completed = (root / "docs" / "plans" / "done").glob("*/README.md")
    plans = [root / ACTIVE_PLAN, *sorted(completed)]
    text = "\n".join(plan.read_text(encoding="utf-8") for plan in plans)
    eidolon = re.findall(r"Результат(?:ы)?\s+`?([0-9]+\.[0-9]+\.[0-9]+)`?", text)
    service = re.findall(r"API IG\s+`?([0-9]+\.[0-9]+\.[0-9]+)`?", text)
    service.extend(re.findall(r"сервиса IG\s+`?([0-9]+\.[0-9]+\.[0-9]+)`?", text))
    return eidolon, service


def plan_iteration(root: Path) -> str:
    path = root / ACTIVE_PLAN
    text = path.read_text(encoding="utf-8")
    marker = "## Текущая итерация"
    if marker not in text:
        raise ReleaseError("В README плана нет раздела «Текущая итерация»")
    start = text.index(marker) + len(marker)
    end = text.find("\n## ", start)
    section = text[start:end if end != -1 else len(text)]
    match = re.search(r"\*\*(PLAN-[0-9]+-[A-Z][0-9]+)\s*·", section)
    if not match:
        raise ReleaseError("В разделе «Текущая итерация» не найден ID итерации вида PLAN-0000-I00")
    return match.group(1)


def validate_public_summary(summary: str) -> None:
    if not DOCS_CHECK.is_file():
        return
    specification = importlib.util.spec_from_file_location("_release_check_docs", DOCS_CHECK)
    if specification is None or specification.loader is None:
        return
    module = importlib.util.module_from_spec(specification)
    specification.loader.exec_module(module)
    boundary = getattr(module, "EIDOLON_BOUNDARY", None)
    if boundary is not None and boundary.search(summary):
        raise ReleaseError(
            "Краткое описание содержит обозначения, недопустимые в публичных материалах Eidolon. "
            "Переформулируйте --summary или --summary-file."
        )


def write_atomic(path: Path, text: str) -> None:
    with tempfile.NamedTemporaryFile("w", encoding="utf-8", dir=path.parent, delete=False, newline="") as stream:
        stream.write(text)
        temporary = Path(stream.name)
    try:
        temporary.chmod(path.stat().st_mode & 0o777)
        temporary.replace(path)
    finally:
        temporary.unlink(missing_ok=True)


def edit_toml_version(path: Path, section: str, old: str, new: str) -> None:
    lines = path.read_text(encoding="utf-8").splitlines(keepends=True)
    active = False
    changed = 0
    output = []
    for line in lines:
        stripped = line.strip()
        if stripped.startswith("["):
            active = stripped == f"[{section}]"
        elif active:
            match = re.fullmatch(r'version = "([^"]+)"(\r?\n)?', line)
            if match:
                if match.group(1) != old:
                    raise ReleaseError(f"{path}: версия в [{section}] равна {match.group(1)}, ожидалось {old}")
                ending = match.group(2) or ""
                line = f'version = "{new}"{ending}'
                changed += 1
        output.append(line)
    if changed != 1:
        raise ReleaseError(f"{path}: не найдено единственное поле version в [{section}]")
    write_atomic(path, "".join(output))


def edit_lock_versions(path: Path, package_names: set[str], old: str, new: str) -> None:
    text = path.read_text(encoding="utf-8")
    chunks = re.split(r"(?=^\[\[package\]\]\r?$)", text, flags=re.M)
    changed: set[str] = set()
    result = []
    for chunk in chunks:
        if chunk.startswith("[[package]]"):
            name_match = re.search(r'^name = "([^"]+)"$', chunk, re.M)
            if name_match and name_match.group(1) in package_names:
                name = name_match.group(1)
                version_match = re.search(r'^version = "([^"]+)"$', chunk, re.M)
                if not version_match or version_match.group(1) != old:
                    found = version_match.group(1) if version_match else "нет"
                    raise ReleaseError(f"{path}: у пакета {name} версия {found}, ожидалось {old}")
                chunk = chunk[:version_match.start(1)] + new + chunk[version_match.end(1):]
                changed.add(name)
        result.append(chunk)
    missing = package_names - changed
    if missing:
        raise ReleaseError(f"{path}: не найдены пакеты workspace: {', '.join(sorted(missing))}")
    write_atomic(path, "".join(result))


def bump_workspace(
    label: str,
    root: Path,
    manifest_dir: Path,
    toml: Path,
    section: str,
    old: str,
    new: str,
) -> None:
    _, packages = metadata(manifest_dir)
    names = {str(package["name"]) for package in packages}
    edit_toml_version(toml, section, old, new)
    edit_lock_versions(manifest_dir / "Cargo.lock", names, old, new)
    actual, _, _ = workspace_info(manifest_dir)
    if actual != new:
        raise ReleaseError(f"{label}: после правки версия workspace равна {actual}, ожидалось {new}")


def verify_archive(project_root: Path, archive: Path, journal: Journal) -> dict[str, str]:
    run([sys.executable, "-B", str(RELEASE_VERIFY), str(archive)], project_root, journal, f"Проверка ZIP {archive.name}")
    try:
        with zipfile.ZipFile(archive) as bundle:
            data = bundle.read(f"{archive.stem}/BUILD-INFO.txt")
    except KeyError as error:
        raise ReleaseError(f"В {archive.name} нет BUILD-INFO.txt") from error
    except zipfile.BadZipFile as error:
        raise ReleaseError(f"повреждён ZIP {archive.name}: {error}") from error
    fields: dict[str, str] = {}
    for line in data.decode("utf-8").splitlines():
        key, separator, value = line.partition("=")
        if not separator or not key or key in fields:
            raise ReleaseError(f"Повреждён BUILD-INFO.txt в {archive.name}")
        fields[key] = value
    fields["zip_sha256"] = sha256_file(archive)
    fields["path"] = str(archive)
    snapshot = git_snapshot(project_root)
    for key in ("name", "version", "git_rev"):
        if not fields.get(key):
            raise ReleaseError(f"В BUILD-INFO.txt нет поля {key}: {archive.name}")
    revision = str(snapshot["revision"])
    if not revision.startswith(str(fields["git_rev"])):
        raise ReleaseError(
            f"Ревизия в {archive.name} ({fields['git_rev']}) не совпадает с рабочей копией ({revision[:7]})"
        )
    return fields


def verify_only_archive(root: Path, label: str, archive: Path) -> None:
    entries = sorted((root / "builds").iterdir())
    if entries != [archive] or not archive.is_file() or archive.is_symlink():
        names = ", ".join(path.name for path in entries) or "пусто"
        raise ReleaseError(
            f"{label}: после сборки в builds/ должен остаться только {archive.name}; найдено: {names}"
        )


def eidolon_dependency_option() -> str:
    builder = (EIDOLON_RUST / "build_release.py").read_text(encoding="utf-8")
    match = re.search(r'add_argument\(\s*"(--[a-z0-9-]+zip)"[^)]*required=True', builder, re.S)
    if not match:
        raise ReleaseError("В сборщике Eidolon не найден обязательный параметр ZIP сервиса IG")
    return match.group(1)


def open_exchange_tasks(root: Path) -> list[tuple[str, str]]:
    tasks = []
    for path in sorted((root / "docs" / "exchange").glob("*.md")):
        if path.name in {"README.md", "INDEX.md"}:
            continue
        text = path.read_text(encoding="utf-8")
        status = re.search(r"^Статус: (.+)$", text, re.M)
        if status and status.group(1).strip() != "Закрыта":
            tasks.append((path.stem, status.group(1).strip()))
    return tasks


def preflight(
    service_root: Path,
    service_version: str,
    service_names: set[str],
    journal: Journal,
) -> None:
    journal.line("Проверка инструментов, каталогов и состояния Git")
    check_tools(journal)
    if not RELEASE_VERIFY.is_file() or not DOCS_CHECK.is_file():
        raise ReleaseError("Не найдены штатные проверки документации или ZIP")
    check_builds_path(ROOT, "Eidolon")
    check_builds_contents(ROOT, "Eidolon", ROOT.name)
    check_builds_path(service_root, "Сервис IG")
    check_builds_contents(service_root, "Сервис IG", service_root.name)
    check_locks(ROOT, "Eidolon")
    check_locks(service_root, "Сервис IG")
    for root, label in ((ROOT, "Eidolon"), (service_root, "Сервис IG")):
        snapshot = git_snapshot(root)
        journal.line(
            f"{label}: ревизия {snapshot['short']}, локальные изменения={'да' if snapshot['dirty'] else 'нет'}, "
            f"входов {snapshot['files']}, SHA-256 входов {snapshot['inputs']}"
        )

    journal.line("Проверка общей документации и очереди задач")
    run(
        [sys.executable, "-B", str(DOCS_CHECK), str(ROOT), str(service_root)],
        ROOT,
        journal,
        "Документация Eidolon и сервиса IG",
    )
    run([sys.executable, "-B", "docs/requirements/sync.py", "--check"], ROOT, journal, "Сверка требований Eidolon")
    run([sys.executable, "-B", "docs/sync/pair.py", "--check"], service_root, journal, "Сверка общей очереди")

    journal.line("Проверка сборщика и тестов Eidolon")
    run(["cargo", "fmt", "--all", "--check"], EIDOLON_RUST, journal, "Eidolon: форматирование")
    run(["cargo", "test", "--locked", "--offline"], EIDOLON_RUST, journal, "Eidolon: тесты")
    run(["cargo", "clippy", "--all-targets", "--locked", "--offline"], EIDOLON_RUST, journal, "Eidolon: clippy (хост)")
    run(
        ["cargo", "clippy", "--all-targets", "--locked", "--offline", "--target", "x86_64-pc-windows-gnu"],
        EIDOLON_RUST,
        journal,
        "Eidolon: clippy (Windows x64)",
    )
    run(
        ["cargo", "check", "--locked", "--offline", "--target", "x86_64-pc-windows-gnu"],
        EIDOLON_RUST,
        journal,
        "Eidolon: проверка сборки под Windows x64",
    )
    run(
        [sys.executable, "-B", "-m", "unittest", "discover", "-s", "ig", "-p", "test_build_release.py"],
        ROOT,
        journal,
        "Eidolon: тесты сборщика",
    )

    journal.line("Проверка сборщика и тестов сервиса IG")
    run(["cargo", "fmt", "--all", "--check"], service_root, journal, "Сервис IG: форматирование")
    run(["cargo", "test", "--workspace", "--locked", "--offline"], service_root, journal, "Сервис IG: тесты")
    run(["cargo", "check", "--workspace", "--all-targets", "--locked", "--offline"], service_root, journal, "Сервис IG: проверка сборки (хост)")
    run(["cargo", "clippy", "--all-targets", "--locked", "--offline"], service_root, journal, "Сервис IG: clippy (хост)")
    run(
        ["cargo", "check", "--workspace", "--locked", "--offline", "--target", "i686-pc-windows-gnu"],
        service_root,
        journal,
        "Сервис IG: проверка сборки под Windows x86",
    )
    run(
        ["cargo", "clippy", "--all-targets", "--locked", "--offline", "--target", "i686-pc-windows-gnu"],
        service_root,
        journal,
        "Сервис IG: clippy (Windows x86)",
    )
    x64_packages = sorted(
        name for name in service_names if name.endswith(("-ctl", "-probe", "-agent"))
    )
    if not x64_packages:
        raise ReleaseError("Не удалось определить 64-битные пакеты сервиса IG для проверки clippy")
    package_args = []
    for name in x64_packages:
        package_args.extend(["-p", name])
    run(
        ["cargo", "check", "--locked", "--offline", *package_args, "--target", "x86_64-pc-windows-gnu"],
        service_root,
        journal,
        "Сервис IG: проверка сборки под Windows x64",
    )
    run(
        ["cargo", "clippy", "--all-targets", "--locked", "--offline", *package_args, "--target", "x86_64-pc-windows-gnu"],
        service_root,
        journal,
        "Сервис IG: clippy (Windows x64)",
    )
    run(
        [sys.executable, "-B", "-m", "unittest", "discover", "-s", "scripts", "-p", "test_build_release.py"],
        service_root,
        journal,
        "Сервис IG: тесты сборщика",
    )
    run(["./build-release.sh", "--self-test"], service_root, journal, "Сервис IG: самопроверка сборщика")
    journal.line(f"Подготовка пройдена. Предполагаемые версии: сервис IG {service_version}.")


def update_plan(
    root: Path,
    eidolon_version: str,
    service_version: str,
    eidolon_sha: str,
    service_sha: str,
    date_dot: str,
    summary: str,
    open_ids: list[str],
) -> bool:
    path = root / ACTIVE_PLAN
    text = path.read_text(encoding="utf-8")
    tasks_phrase = (
        "Задачи " + ", ".join(f"`{task}`" for task in open_ids) + " остаются открытыми; риск сохраняется до проверки на Windows."
        if open_ids
        else "Открытых связанных задач нет."
    )
    paragraph = (
        f"**Результат {eidolon_version}.** Сборка по решению пользователя в рамках "
        f"`REQUIREMENT-INFRA-RELEASE-03`: связанный промежуточный выпуск Eidolon "
        f"`{eidolon_version}` / API IG `{service_version}` от {date_dot}. "
        f"`builds/eidolon-{eidolon_version}.zip`, SHA-256 `{eidolon_sha}`; "
        f"исходный архив сервиса IG {service_version}, SHA-256 `{service_sha}`. "
        f"{summary} Автономные проверки, форматирование, статический анализ, "
        f"проверка сборки под Windows-цели и проверка состава обоих ZIP прошли. "
        f"[Порядок проверки на Windows](../../release-operator.md). "
        f"Windows не проверена. {tasks_phrase}"
    )
    marker = "## Текущая итерация"
    if marker not in text:
        raise ReleaseError("В README плана нет раздела «Текущая итерация»")
    section_start = text.index(marker)
    section_end = text.find("\n## ", section_start + len(marker))
    if section_end == -1:
        section_end = len(text)
    section = text[section_start:section_end]
    existing = re.search(rf"^\*\*Результат {re.escape(eidolon_version)}\.\*\*.*?(?=\n\n|\Z)", section, re.M | re.S)
    if existing:
        section = section[:existing.start()] + paragraph + section[existing.end():]
    else:
        start = section.index(marker) + len(marker)
        while start < len(section) and section[start] in "\r\n":
            start += 1
        end = section.find("\n\n", start)
        if end == -1:
            section = section.rstrip() + "\n\n" + paragraph + "\n"
        else:
            section = section[:end] + "\n\n" + paragraph + section[end:]
    write_atomic(path, text[:section_start] + section + text[section_end:])
    return True


CARD_VERSION = re.compile(
    r"^(Версия: .*?промежуточный связанный выпуск Eidolon )"
    r"([0-9]+\.[0-9]+\.[0-9]+)( / API IG )([0-9]+\.[0-9]+\.[0-9]+)( от )"
    r"([0-9]{2}\.[0-9]{2}\.[0-9]{4})(.*)$",
    re.M,
)


def update_cards(
    root: Path,
    eidolon_version: str,
    service_version: str,
    date_dot: str,
    summary: str,
    iteration: str,
) -> list[str]:
    changed = []
    for path in sorted((root / "docs" / "exchange").glob("TASK-EID-*.md")):
        text = path.read_text(encoding="utf-8")
        status = re.search(r"^Статус: (.+)$", text, re.M)
        if not status or status.group(1).strip() != "На проверке":
            continue
        match = CARD_VERSION.search(text)
        if not match:
            continue
        rest = match.group(7)
        if rest.startswith("."):
            rest = rest[1:]
        rest = rest.replace("Сборка по решению пользователя.", "")
        rest = re.sub(r"\s+", " ", rest).strip()
        line = (
            f"{match.group(1)}{eidolon_version}{match.group(3)}{service_version}"
            f"{match.group(5)}{date_dot}."
        )
        if rest:
            line += f" {rest}"
        line += " Сборка по решению пользователя."
        text = text[:match.start()] + line + text[match.end():]
        note = (
            f"{date_dot}, {iteration}. Собран связанный промежуточный выпуск Eidolon "
            f"{eidolon_version} / API IG {service_version} по решению пользователя. "
            f"{summary} Автономные проверки обоих проектов, состава ZIP и сборка прошли; "
            "Windows не проверена. Ожидаемые проверки по карточке сохраняются."
        )
        if note not in text:
            text = text.rstrip() + "\n\n" + note + "\n"
        write_atomic(path, text)
        changed.append(path.stem)
    return changed


def format_report(
    eidolon: dict[str, str],
    service: dict[str, str],
    eidolon_snapshot: dict[str, object],
    service_snapshot: dict[str, object],
    open_tasks: list[tuple[str, str]],
    tasks: list[str],
    log_path: Path | None,
) -> str:
    lines = [
        "Связанный выпуск собран и проверен (без проверки на Windows).",
        f"Eidolon {eidolon['version']}: {eidolon['path']}",
        f"SHA-256 Eidolon: {eidolon['zip_sha256']}",
        f"Сервис IG {service['version']}: {service['path']}",
        f"SHA-256 сервиса IG: {service['zip_sha256']}",
        f"Eidolon: git_rev={eidolon['git_rev']} git_dirty={eidolon.get('git_dirty', '?')}",
        f"Сервис IG: git_rev={service['git_rev']} git_dirty={service.get('git_dirty', '?')}",
        f"Ревизии рабочих копий: Eidolon {eidolon_snapshot['revision']}, сервис IG {service_snapshot['revision']}",
        f"SHA-256 входов: Eidolon {eidolon_snapshot['inputs']}, сервис IG {service_snapshot['inputs']}",
        "Сборка по решению пользователя (REQUIREMENT-INFRA-RELEASE-03).",
        "Windows не проверена. Проверка ZIP подтверждает состав и контрольные суммы, но не запуск EXE.",
    ]
    if open_tasks:
        lines.append(
            "Открытые задачи (не закрывались): "
            + ", ".join(f"{task} [{status}]" for task, status in open_tasks)
            + ". Риск сохраняется до проверки на Windows."
        )
    if tasks:
        lines.append("Обновлены карточки: " + ", ".join(tasks))
    if log_path is not None:
        lines.append(f"Журнал попытки: {log_path}")
    return "\n".join(lines)


def self_test() -> int:
    with tempfile.TemporaryDirectory() as temporary:
        root = Path(temporary)
        builds = root / "builds"
        builds.mkdir()
        (builds / "eidolon-0.2.9.zip").touch()
        check_builds_contents(root, "Eidolon", "eidolon")
        if choose_version("Eidolon", "0.2.9", builds, "eidolon", None) != "0.2.10":
            raise AssertionError("Ожидалось увеличение патча относительно уже выпущенного ZIP")
        if choose_version("Eidolon", "0.2.10", builds, "eidolon", None) != "0.2.10":
            raise AssertionError("Ожидалось сохранение уже подготовленной новой версии")
        if choose_version("Eidolon", "0.2.10", builds, "eidolon", "0.2.11") != "0.2.11":
            raise AssertionError("Ожидалось использование явной версии")
        (builds / "eidolon-0.2.9.zip").unlink()
        if choose_version("Eidolon", "0.2.9", builds, "eidolon", None, ["0.2.9"]) != "0.2.10":
            raise AssertionError("Запись плана не учтена при отсутствии ZIP")
        if choose_version("Eidolon", "0.2.10", builds, "eidolon", None, ["0.2.9"]) != "0.2.10":
            raise AssertionError("Подготовленная версия выше записи должна сохраняться")
        try:
            choose_version("Eidolon", "0.2.9", builds, "eidolon", "0.2.9", ["0.2.9"])
        except ReleaseError:
            pass
        else:
            raise AssertionError("Конфликт с записанной версией не отклонён")

        (builds / "unpacked").mkdir()
        try:
            check_builds_contents(root, "Eidolon", "eidolon")
        except ReleaseError:
            pass
        else:
            raise AssertionError("Посторонние данные в builds/ не обнаружены")
        (builds / "unpacked").rmdir()

        toml = root / "Cargo.toml"
        lock = root / "Cargo.lock"
        toml.write_text('[workspace.package]\nversion = "1.2.3"\n', encoding="utf-8")
        lock.write_text(
            '[[package]]\nname = "sample"\nversion = "1.2.3"\n\n'
            '[[package]]\nname = "other"\nversion = "9.9.9"\n',
            encoding="utf-8",
        )
        edit_toml_version(toml, "workspace.package", "1.2.3", "1.2.4")
        edit_lock_versions(lock, {"sample"}, "1.2.3", "1.2.4")
        if 'version = "1.2.4"' not in toml.read_text(encoding="utf-8"):
            raise AssertionError("Версия Cargo.toml не обновлена")
        if 'name = "other"\nversion = "9.9.9"' not in lock.read_text(encoding="utf-8"):
            raise AssertionError("Посторонний пакет Cargo.lock изменён")

        plan_root = root / "plan"
        plan = plan_root / ACTIVE_PLAN
        completed = plan_root / "docs" / "plans" / "done" / "01-01-ig-packet-interface" / "README.md"
        completed.parent.mkdir(parents=True)
        previous = "**Результат 0.2.8.** API IG `0.1.8`.\n"
        completed.write_text(previous, encoding="utf-8")
        plan.parent.mkdir(parents=True)
        plan.write_text(
            "# План\n\n## Текущая итерация\n\n"
            "**PLAN-0006-I01 · В работе.** Описание.\n\n"
            "**Результат 0.2.9.** Старый выпуск API IG `0.1.9`.\n",
            encoding="utf-8",
        )
        if plan_iteration(plan_root) != "PLAN-0006-I01":
            raise AssertionError("ID текущей итерации не определён")
        if recorded_versions(plan_root) != (["0.2.9", "0.2.8"], ["0.1.9", "0.1.8"]):
            raise AssertionError("Версии прошлых выпусков не найдены")
        update_plan(plan_root, "0.2.10", "0.1.10", "a" * 64, "b" * 64, "20.12.2026", "Изменения.", ["TASK-EID-0001"])
        plan_text = plan.read_text(encoding="utf-8")
        if completed.read_text(encoding="utf-8") != previous:
            raise AssertionError("Изменён завершённый план")
        if "(../../release-operator.md)" not in plan_text:
            raise AssertionError("Не найдена ссылка на инструкцию оператора")
        if plan_text.index("Результат 0.2.10") < plan_text.index("Описание.") or not (
            plan_text.index("Описание.") < plan_text.index("Результат 0.2.10") < plan_text.index("Результат 0.2.9")
        ):
            raise AssertionError("Запись итерации не вставлена в нужное место")

        card = plan_root / "docs" / "exchange" / "TASK-EID-0001.md"
        card.parent.mkdir(parents=True)
        card.write_text(
            "# TASK-EID-0001 — Тема\n\nАвтор: Eidolon\n\nПолучатель: Сервис IG\n\n"
            "Статус: На проверке\n\n"
            "Версия: промежуточный связанный выпуск Eidolon 0.2.9 / API IG 0.1.9 от 19.12.2026. "
            "Старая проверка. Сборка по решению пользователя.\n\n"
            "## Проверка автора\n\nПрошлая запись.\n",
            encoding="utf-8",
        )
        changed = update_cards(plan_root, "0.2.10", "0.1.10", "20.12.2026", "Изменения.", "PLAN-0006-I01")
        card_text = card.read_text(encoding="utf-8")
        if changed != ["TASK-EID-0001"]:
            raise AssertionError("Карточка не обновлена")
        if "Eidolon 0.2.10 / API IG 0.1.10 от 20.12.2026" not in card_text:
            raise AssertionError("Версия в карточке не обновлена")
        if "20.12.2026, PLAN-0006-I01." not in card_text:
            raise AssertionError("Итерация в карточке не записана")
        if card_text.count("Сборка по решению пользователя.") != 1:
            raise AssertionError("Дублирование отметки о решении пользователя")
    print("Самопроверка release.py пройдена.")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="выполнить только проверку готовности без изменений")
    parser.add_argument("--self-test", action="store_true", help="выполнить самопроверку вспомогательных функций")
    parser.add_argument("--service-dir", help="каталог соседнего проекта сервиса IG")
    parser.add_argument("--eidolon-version", help="явная версия Eidolon (иначе следующий патч)")
    parser.add_argument("--service-version", help="явная версия сервиса IG (иначе следующий патч)")
    parser.add_argument("--summary", help="краткое публичное описание изменений для плана и карточек")
    parser.add_argument("--summary-file", type=Path, help="файл с кратким публичным описанием изменений")
    args = parser.parse_args()

    if args.self_test:
        return self_test()

    try:
        summary = (args.summary or "").strip()
        if args.summary_file:
            if summary:
                raise ReleaseError("Укажите только один из параметров --summary и --summary-file")
            summary = args.summary_file.read_text(encoding="utf-8").strip()
        summary = re.sub(r"\s+", " ", summary).strip()
        if not summary:
            summary = "Включены изменения текущей рабочей копии."
        if not summary.endswith((".", "!", "?", ":")):
            summary += "."
        validate_public_summary(summary)

        service_root = discover_service(args.service_dir)
        iteration = plan_iteration(ROOT)
        eidolon_recorded, service_recorded = recorded_versions(ROOT)
        eidolon_old, _, _ = workspace_info(EIDOLON_RUST)
        service_old, service_names, _ = workspace_info(service_root)
        eidolon_new = choose_version(
            "Eidolon", eidolon_old, ROOT / "builds", ROOT.name, args.eidolon_version, eidolon_recorded
        )
        service_new = choose_version(
            "Сервис IG", service_old, service_root / "builds", service_root.name,
            args.service_version, service_recorded,
        )
        open_tasks = open_exchange_tasks(ROOT)
        open_ids = [task for task, _ in open_tasks]

        stamp = datetime.now().strftime("%Y%m%d-%H%M%S")
        log_path = None if args.check else ROOT / "runs" / "releases" / f"release-{eidolon_new}-{service_new}-{stamp}.log"
        journal = Journal(log_path)
        journal.line("Eidolon: полный локальный выпуск" if not args.check else "Eidolon: проверка готовности к выпуску")
        journal.line(f"Итерация: {iteration}")
        journal.line(f"Версии: Eidolon {eidolon_old} -> {eidolon_new}, сервис IG {service_old} -> {service_new}")
        journal.line(
            "Тип: связанный промежуточный выпуск, сборка по решению пользователя "
            "(REQUIREMENT-INFRA-RELEASE-03)."
        )
        if open_ids:
            journal.line("Открытые задачи очереди: " + ", ".join(open_ids))

        eidolon_before = git_snapshot(ROOT)
        service_before = git_snapshot(service_root)
        preflight(service_root, service_new, service_names, journal)
        if git_snapshot(ROOT)["inputs"] != eidolon_before["inputs"]:
            raise ReleaseError("Входы Eidolon изменились во время проверки готовности")
        if git_snapshot(service_root)["inputs"] != service_before["inputs"]:
            raise ReleaseError("Входы сервиса IG изменились во время проверки готовности")
        if args.check:
            if open_ids:
                journal.line(
                    "Блокировки только по задачам: "
                    + ", ".join(open_ids)
                    + ". Запуск скрипта разрешает одну попытку по решению пользователя."
                )
            journal.line("Готов к сборке.")
            return 0

        journal.line()
        journal.line("Изменение версии и сборка сервиса IG")
        bump_workspace(
            "Сервис IG", service_root, service_root, service_root / "Cargo.toml",
            "workspace.package", service_old, service_new,
        )
        run(["./build-release.sh", "--check"], service_root, journal, "Проверка готовности сборщика сервиса IG")
        run(["./build-release.sh"], service_root, journal, "Сборка сервиса IG")
        service_archive = service_root / "builds" / f"{service_root.name}-{service_new}.zip"
        verify_only_archive(service_root, "Сервис IG", service_archive)
        service_fields = verify_archive(service_root, service_archive, journal)
        if service_fields["version"] != service_new:
            raise ReleaseError("Версия ZIP сервиса IG не совпадает с выбранной")
        journal.line(f"Сервис IG проверен: {service_archive} SHA-256 {service_fields['zip_sha256']}")

        if git_snapshot(ROOT)["inputs"] != eidolon_before["inputs"]:
            raise ReleaseError("Входы Eidolon изменились до перехода ко второму проекту")
        journal.line()
        journal.line("Изменение версии и сборка Eidolon")
        bump_workspace(
            "Eidolon", ROOT, EIDOLON_RUST, EIDOLON_RUST / "Cargo.toml",
            "package", eidolon_old, eidolon_new,
        )
        dependency_option = eidolon_dependency_option()
        run(
            [sys.executable, "-B", "ig/build_release.py", dependency_option, str(service_archive)],
            ROOT,
            journal,
            "Сборка Eidolon",
        )
        eidolon_archive = ROOT / "builds" / f"{ROOT.name}-{eidolon_new}.zip"
        verify_only_archive(ROOT, "Eidolon", eidolon_archive)
        eidolon_fields = verify_archive(ROOT, eidolon_archive, journal)
        if eidolon_fields["version"] != eidolon_new:
            raise ReleaseError("Версия ZIP Eidolon не совпадает с выбранной")
        dependency_prefix = service_fields["name"]
        if eidolon_fields.get(f"{dependency_prefix}_version") != service_new:
            raise ReleaseError("В BUILD-INFO.txt Eidolon указана другая версия сервиса IG")
        if eidolon_fields.get(f"{dependency_prefix}_sha256") != service_fields["zip_sha256"]:
            raise ReleaseError("В BUILD-INFO.txt Eidolon указан другой SHA-256 сервиса IG")
        journal.line(f"Eidolon проверен: {eidolon_archive} SHA-256 {eidolon_fields['zip_sha256']}")

        journal.line()
        journal.line("Обновление плана и карточек задач")
        date_dot = datetime.now().strftime("%d.%m.%Y")
        update_plan(
            ROOT, eidolon_new, service_new, eidolon_fields["zip_sha256"],
            service_fields["zip_sha256"], date_dot, summary, open_ids,
        )
        changed_tasks = update_cards(ROOT, eidolon_new, service_new, date_dot, summary, iteration)
        if changed_tasks:
            command = [sys.executable, "-B", "docs/requirements/sync.py", "--sync"]
            for task in changed_tasks:
                command.extend(["--task", task])
            command.extend(["--pair", str(service_root / "docs" / "sync" / "pair.py")])
            run(command, ROOT, journal, "Синхронизация и доставка обновлённых карточек")

        journal.line()
        journal.line("Итоговая проверка документации и очереди")
        run(
            [sys.executable, "-B", str(DOCS_CHECK), str(ROOT), str(service_root)],
            ROOT,
            journal,
            "Документация Eidolon и сервиса IG",
        )
        run([sys.executable, "-B", "docs/requirements/sync.py", "--check"], ROOT, journal, "Сверка требований Eidolon")
        run([sys.executable, "-B", "docs/sync/pair.py", "--check"], service_root, journal, "Сверка общей очереди")

        eidolon_snapshot = git_snapshot(ROOT)
        service_snapshot = git_snapshot(service_root)
        report = format_report(
            eidolon_fields, service_fields, eidolon_snapshot, service_snapshot,
            open_tasks, changed_tasks, log_path,
        )
        journal.line()
        journal.block(report)
        report_path = log_path.with_suffix(".report.md")
        report_path.write_text(report + "\n", encoding="utf-8")
        journal.line(f"Отчёт сохранён: {report_path}")
        return 0
    except (ReleaseError, OSError, ValueError, KeyError, subprocess.CalledProcessError, zipfile.BadZipFile) as error:
        message = str(error)
        print(f"Выпуск не завершён: {message}", file=sys.stderr, flush=True)
        log_path = locals().get("log_path")
        if log_path is not None:
            try:
                with log_path.open("a", encoding="utf-8") as stream:
                    stream.write(f"\nВыпуск не завершён: {message}\n")
            except OSError:
                pass
        return 1


if __name__ == "__main__":
    sys.exit(main())
