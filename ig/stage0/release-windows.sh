#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 1 || ! $1 =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    echo 'Usage: bash ig/stage0/release-windows.sh vMAJOR.MINOR.PATCH' >&2
    exit 2
fi

version=$1
source_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
repo=$(git -C "$source_dir" rev-parse --show-toplevel)
destination="$repo/builds/stage0-windows/$version"
archive="stage0-windows11-$version.zip"
if [[ -e "$destination/$archive" || -e "$destination/SHA256SUMS" ]]; then
    echo "Release already exists: $destination" >&2
    exit 2
fi

host_revision=$(git -C "$source_dir" rev-parse HEAD)
preflight_revision=$(git -C "$source_dir" rev-parse HEAD)

staging=$(mktemp -d)
trap 'rm -rf -- "$staging"' EXIT
mkdir -- "$staging/sources" "$staging/bundle"

# Извлекаем исходники
git -C "$repo" archive "$host_revision" ig/stage0 | tar -xf - -C "$staging/sources"
git -C "$repo" archive "$preflight_revision" ig/go | tar -xf - -C "$staging/sources"
host_sources="$staging/sources/ig/stage0"
bundle="$staging/bundle"

# 1. Сборка x64 для стенда (import/runtime)
bash "$host_sources/build-go.sh" "$bundle/go"
bash "$host_sources/build-rust.sh" "$bundle/rust"

# 2. Сборка LS-Preflight.exe (x64)
(
    cd -- "$staging/sources/ig/go"
    GOOS=windows GOARCH=amd64 CGO_ENABLED=0 \
        go build -trimpath -o "$bundle/LS-Preflight.exe" .
)

# 3. Сборка x86 для внедрения в l2.exe
mkdir -p "$bundle/x86-injection/go" "$bundle/x86-injection/rust"

# Go x86
(
    cd -- "$host_sources/go"
    GOOS=windows GOARCH=386 CGO_ENABLED=1 CC=i686-w64-mingw32-gcc \
        go build -trimpath -buildmode=c-shared -o "$bundle/x86-injection/go/stage0_adapter_x86.dll" .
    GOOS=windows GOARCH=386 CGO_ENABLED=0 \
        go build -trimpath -o "$bundle/x86-injection/go/stage0-ig_x86.exe" ./ig
    if [[ -f "$bundle/x86-injection/go/stage0_adapter_x86.h" ]]; then
        mv "$bundle/x86-injection/go/stage0_adapter_x86.h" "$bundle/x86-injection/go/adapter.h"
    fi
    rm -f "$bundle/x86-injection/go/stage0_adapter_x86.dll.a"
)

# Rust x86
(
    cd -- "$host_sources/rust"
    rustc --edition 2024 --target i686-pc-windows-gnu --crate-type cdylib \
        -C opt-level=3 -C panic=abort -C linker=i686-w64-mingw32-gcc \
        adapter.rs -o "$bundle/x86-injection/rust/stage0_adapter_x86.dll"
    rm -f "$bundle/x86-injection/rust/libstage0_adapter_x86.dll.a"
    rustc --edition 2024 --target i686-pc-windows-gnu \
        -C opt-level=3 -C linker=i686-w64-mingw32-gcc \
        ig.rs -o "$bundle/x86-injection/rust/stage0-ig_x86.exe"
)

# 4. Сборка инжектора (x86)
cat > "$staging/injector.c" <<'EOF'
#include <windows.h>
#include <tlhelp32.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef struct { DWORD pid; HWND hwnd; } EnumData;

BOOL CALLBACK EnumWindowsProc(HWND hwnd, LPARAM lParam) {
    EnumData* data = (EnumData*)lParam;
    DWORD pid;
    GetWindowThreadProcessId(hwnd, &pid);
    if (pid == data->pid && IsWindowVisible(hwnd)) {
        char title[256];
        GetWindowTextA(hwnd, title, sizeof(title));
        if (strlen(title) > 0) {
            data->hwnd = hwnd;
            return FALSE;
        }
    }
    return TRUE;
}

int main(int argc, char** argv) {
    if (argc != 3) {
        printf("Usage: %s <PID> <DLL_PATH>\n", argv[0]);
        return 1;
    }
    DWORD pid = strtoul(argv[1], NULL, 10);
    const char* dllPath = argv[2];
    char absPath[MAX_PATH];
    GetFullPathNameA(dllPath, MAX_PATH, absPath, NULL);

    HANDLE hProc = OpenProcess(PROCESS_ALL_ACCESS, FALSE, pid);
    if (!hProc) { printf("OpenProcess failed: %lu\n", GetLastError()); return 1; }

    size_t dllPathLen = strlen(absPath) + 1;
    LPVOID remoteDllPath = VirtualAllocEx(hProc, NULL, dllPathLen, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
    if (!remoteDllPath) { printf("VirtualAllocEx failed: %lu\n", GetLastError()); return 1; }
    if (!WriteProcessMemory(hProc, remoteDllPath, absPath, dllPathLen, NULL)) {
        printf("WriteProcessMemory failed: %lu\n", GetLastError()); return 1;
    }

    HMODULE hKernel32 = GetModuleHandleA("kernel32.dll");
    LPTHREAD_START_ROUTINE loadLibrary = (LPTHREAD_START_ROUTINE)GetProcAddress(hKernel32, "LoadLibraryA");
    HANDLE hThread = CreateRemoteThread(hProc, NULL, 0, loadLibrary, remoteDllPath, 0, NULL);
    if (!hThread) { printf("CreateRemoteThread (LoadLibrary) failed: %lu\n", GetLastError()); return 1; }
    WaitForSingleObject(hThread, INFINITE);
    CloseHandle(hThread);

    EnumData data = { pid, NULL };
    for (int i = 0; i < 50 && !data.hwnd; ++i) {
        EnumWindows(EnumWindowsProc, (LPARAM)&data);
        if (!data.hwnd) Sleep(100);
    }
    if (!data.hwnd) { printf("Window not found\n"); return 1; }

    HMODULE localMod = LoadLibraryA(absPath);
    if (!localMod) { printf("Local LoadLibrary failed\n"); return 1; }
    FARPROC localInit = GetProcAddress(localMod, "Stage0Init");
    if (!localInit) { printf("Stage0Init not found locally\n"); return 1; }
    DWORD initRva = (DWORD)localInit - (DWORD)localMod;

    DWORD remoteBase = 0;
    HANDLE hSnap = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, pid);
    if (hSnap != INVALID_HANDLE_VALUE) {
        MODULEENTRY32 me32;
        me32.dwSize = sizeof(MODULEENTRY32);
        if (Module32First(hSnap, &me32)) {
            do {
                if (_stricmp(me32.szModule, "stage0_adapter_x86.dll") == 0) {
                    remoteBase = (DWORD)me32.modBaseAddr;
                    break;
                }
            } while (Module32Next(hSnap, &me32));
        }
        CloseHandle(hSnap);
    }
    if (!remoteBase) { printf("Remote DLL module not found\n"); return 1; }

    DWORD remoteInit = remoteBase + initRva;
    HANDLE hThread2 = CreateRemoteThread(hProc, NULL, 0, (LPTHREAD_START_ROUTINE)remoteInit, (LPVOID)(uintptr_t)data.hwnd, 0, NULL);
    if (!hThread2) { printf("CreateRemoteThread (Stage0Init) failed: %lu\n", GetLastError()); return 1; }
    WaitForSingleObject(hThread2, INFINITE);
    CloseHandle(hThread2);

    printf("Injection successful\n");
    return 0;
}
EOF

i686-w64-mingw32-gcc -O2 -s "$staging/injector.c" -o "$bundle/x86-injection/stage0-injector.exe"

# 5. Генерация скрипта запуска для инжектора с логированием
cat > "$bundle/x86-injection/run-inject.ps1" <<'EOF'
param(
    [Parameter(Mandatory=$true)][int]$TargetPid,
    [ValidateSet("go", "rust")][string]$Lang = "go"
)
$ErrorActionPreference = 'Stop'
$injector = Join-Path $PSScriptRoot "stage0-injector.exe"
$dllPath = Join-Path $PSScriptRoot "$Lang\stage0_adapter_x86.dll"
$igPath = Join-Path $PSScriptRoot "$Lang\stage0-ig_x86.exe"

if (-not (Test-Path $dllPath)) { throw "DLL not found: $dllPath" }

$runId = [DateTime]::UtcNow.ToString('yyyyMMddTHHmmssfffZ') + '-' + [Guid]::NewGuid().ToString('N').Substring(0, 8)
$logDir = Join-Path $PSScriptRoot "runs\$runId"
New-Item -ItemType Directory -Path $logDir -Force | Out-Null
$debugLog = Join-Path $logDir "debug.log"

function Write-DebugLine([string]$Line) {
    Add-Content -LiteralPath $debugLog -Value $Line -Encoding UTF8
}

Write-DebugLine "run=$runId target_pid=$TargetPid lang=$Lang"

Write-Host "Injecting $dllPath into PID $TargetPid..."
$injectResult = & $injector $TargetPid $dllPath 2>&1 | Out-String
$injectExitCode = $LASTEXITCODE
Write-DebugLine "injector_exit=$injectExitCode"
Write-DebugLine "injector_output:"
Write-DebugLine $injectResult

if ($injectExitCode -ne 0) {
    Write-Warning "Injection failed. See log: $debugLog"
    exit 1
}

Write-Host "Starting IG..."
$igResult = & $igPath $TargetPid 100 auto 2>&1 | Out-String
$igExitCode = $LASTEXITCODE
Write-DebugLine "ig_exit=$igExitCode"
Write-DebugLine "ig_output:"
Write-DebugLine $igResult

if ($igExitCode -ne 0) {
    Write-Warning "IG failed. See log: $debugLog"
    exit 1
}

Write-Host "Passed. Report: $debugLog"
EOF

# 6. Копирование общих файлов, генерация README и BUILD-INFO
cp -- "$host_sources/run-matrix.ps1" "$bundle/run-matrix.ps1"

{
    printf 'version=%s\nhost_revision=%s\npreflight_revision=%s\n' \
        "$version" "$host_revision" "$preflight_revision"
    go version
    rustc --version
    "${STAGE0_CC:-x86_64-w64-mingw32-gcc}" -dumpfullversion
} > "$bundle/BUILD-INFO.txt"

cat > "$bundle/README.md" <<'EOF'
# Стенд этапа 0 (Windows x64 / x86)

Этот архив содержит скомпилированные бинарники для проверки этапа 0. Он разделен на две независимые части:
1. **Стендовый режим (x64)** — тестирование на собственном C-хосте.
2. **Режим внедрения (x86)** — тестирование на реальном `l2.exe`.

## Важно перед запуском

Скрипты `.ps1` могут быть заблокированы политикой Windows. Запускайте их из PowerShell с флагом `-ExecutionPolicy Bypass`:
```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File <имя_скрипта.ps1>
```

---

## Часть 1: Стендовый режим (x64)

В папках `go\import`, `go\runtime`, `rust\import`, `rust\runtime` находятся готовые тестовые хосты.

### Шаг 1.1: Одиночный прогон
Откройте PowerShell в корне архива и запустите один автоматический тест (Go, загрузка при старте):
```powershell
.\go\import\run.ps1 -Samples 100
```
*Что должно быть:* скрипт завершится без ошибок, в консоли появится `Report: ...debug.log`.

### Шаг 1.2: Тест с ручным событием окна
Запустите тест с флагом `-Watch`:
```powershell
.\go\import\run.ps1 -Samples 100 -Watch
```
*Что делать:* Дождитесь приглашения в консоли. Откройте тестовое окно, проверьте надпись **Marker 731**, затем сверните и восстановите окно.
*Что должно быть:* В консоли появятся события `window_state`, после чего тест завершится успешно.

### Шаг 1.3: Матрица (полный прогон)
Для проверки всех четырех вариантов (Go/Rust, import/runtime) в правильной последовательности:
```powershell
.\run-matrix.ps1 -Samples 100
```
*Что должно быть:* 16 запусков, в конце `Failed runs: 0`.
*Где логи:* Каждый запуск создает папку `runs\<ID>` внутри папки варианта (например, `go\import\runs\...`). Внутри лежит `debug.log` с результатами.

---

## Часть 2: Режим внедрения в l2.exe (x86)

В папке `x86-injection` находятся DLL и IG, собранные под 32-битную архитектуру.

### Шаг 2.1: Запуск игры
Запустите ваш локальный `l2.exe` обычным способом и дождитесь появления окна.

### Шаг 2.2: Получение PID
Узнайте PID процесса игры:
```powershell
tasklist | findstr l2.exe
```
*(Предположим, PID = 12345).*

### Шаг 2.3: Внедрение
Перейдите в папку `x86-injection` и запустите скрипт внедрения:
```powershell
cd .\x86-injection\
.\run-inject.ps1 -TargetPid 12345 -Lang go
```
Для проверки Rust-реализации выполните то же самое с `-Lang rust`.

*Что должно быть:* Скрипт внедрит DLL, запустит IG, выполнит обмен данными и запишет лог.
*Где логи:* Папка `x86-injection\runs\<ID>\debug.log`. Скрипт выведет путь к файлу в консоль.

---

## Что проверить в логах (`debug.log`)

Откройте любой созданный `debug.log`:

1. **Успешный результат:** В самом низу файла должно быть `result=True` (для матрицы) или `ig_exit=0` (для внедрения).
2. **Тестовые отказы (это норма!):** В логе IG должны присутствовать строки:
   - `operation=1 id=20012 value=12` (несовместимая версия)
   - `operation=99 id=20013 value=13` (неизвестная операция)
   Эти ошибки подтверждают, что защита от некорректных пакетов работает.
3. **RTT (время реакции):** Строки `operation=3` содержат `rtt_us=...`. В норме они не должны быть гигантскими.
4. **События окна:** В режиме `-Watch` должны быть записи `ig event=window_state minimized=1` и `minimized=0`.

## Что делать, если что-то упало

Если `run.ps1` выдал ошибку `ERR-STAGE0-031`:
1. Откройте `debug.log`.
2. Проверьте, есть ли в конце `ig phase=passed`.
3. Если есть, значит, это ложное срабатывание старой версии скрипта (исправлено в этой сборке).
4. Если `ig phase=passed` нет, пришлите `debug.log` и логи `host.stdout.log` из той же папки.
EOF

# 7. Упаковка и проверка
python3 - "$bundle" "$staging/$archive" <<'PY'
import hashlib
from pathlib import Path
import sys
import zipfile

bundle, archive = map(Path, sys.argv[1:])
expected = {
    "README.md", "BUILD-INFO.txt", "run-matrix.ps1", "LS-Preflight.exe",
    "x86-injection/stage0-injector.exe", "x86-injection/run-inject.ps1",
    "x86-injection/go/stage0_adapter_x86.dll", "x86-injection/go/stage0-ig_x86.exe",
    "x86-injection/go/adapter.h",
    "x86-injection/rust/stage0_adapter_x86.dll", "x86-injection/rust/stage0-ig_x86.exe"
}
for language in ("go", "rust"):
    for mode in ("import", "runtime"):
        for name in ("stage0.exe", "stage0-ig.exe", "stage0_adapter.dll", "run.ps1", "loader.txt"):
            expected.add(f"{language}/{mode}/{name}")
    for name in ("stage0_adapter.dll", "stage0-ig.exe"):
        assert (bundle / language / "import" / name).read_bytes() == (
            bundle / language / "runtime" / name
        ).read_bytes(), name

actual = {path.relative_to(bundle).as_posix() for path in bundle.rglob("*") if path.is_file()}
if actual != expected:
    sys.exit(f"Unexpected bundle contents: {sorted(actual ^ expected)}")

manifest = []
with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as target:
    for name in sorted(expected):
        payload = (bundle / name).read_bytes()
        if name.endswith((".exe", ".dll")):
            offset = int.from_bytes(payload[60:64], "little")
            if payload[:2] != b"MZ" or payload[offset:offset + 4] != b"PE\0\0":
                sys.exit(f"Expected PE file: {name}")
            machine = int.from_bytes(payload[offset+4:offset+6], "little")
            if name.startswith("x86-injection") or "_x86" in name:
                if machine != 0x014c:
                    sys.exit(f"Expected x86 PE file: {name}")
            else:
                if machine != 0x8664:
                    sys.exit(f"Expected x64 PE file: {name}")
        manifest.append(f"{hashlib.sha256(payload).hexdigest()}  {name}\n")
        target.writestr(name, payload)
    target.writestr("SHA256SUMS", "".join(manifest))

with zipfile.ZipFile(archive) as target:
    if target.testzip() is not None:
        sys.exit("Archive integrity check failed")
    for line in manifest:
        checksum, name = line.rstrip("\n").split("  ", 1)
        if hashlib.sha256(target.read(name)).hexdigest() != checksum:
            sys.exit(f"Archive checksum mismatch: {name}")

checksum = hashlib.sha256(archive.read_bytes()).hexdigest()
archive.with_name("SHA256SUMS").write_text(f"{checksum}  {archive.name}\n", encoding="ascii")
PY

mkdir -p -- "$destination"
mv -- "$staging/$archive" "$staging/SHA256SUMS" "$destination/"
printf '%s\n' "$destination/$archive"