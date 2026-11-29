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

# Используем HEAD, чтобы собрать текущие изменения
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
    # Переименовываем заголовок, который Go кладет рядом с DLL
    if [[ -f "$bundle/x86-injection/go/stage0_adapter_x86.h" ]]; then
        mv "$bundle/x86-injection/go/stage0_adapter_x86.h" "$bundle/x86-injection/go/adapter.h"
    fi
    # Удаляем файл импорта, если он создался
    rm -f "$bundle/x86-injection/go/stage0_adapter_x86.dll.a"
)

# Rust x86
(
    cd -- "$host_sources/rust"
    rustc --edition 2024 --target i686-pc-windows-gnu --crate-type cdylib \
        -C opt-level=3 -C panic=abort -C linker=i686-w64-mingw32-gcc \
        adapter.rs -o "$bundle/x86-injection/rust/stage0_adapter_x86.dll"
    # Удаляем импорт-библиотеку MinGW, которая не нужна в релизе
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

    // Ждём появления окна
    EnumData data = { pid, NULL };
    for (int i = 0; i < 50 && !data.hwnd; ++i) {
        EnumWindows(EnumWindowsProc, (LPARAM)&data);
        if (!data.hwnd) Sleep(100);
    }
    if (!data.hwnd) { printf("Window not found\n"); return 1; }

    // Вычисляем адрес Stage0Init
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

# 5. Генерация скрипта запуска для инжектора
cat > "$bundle/x86-injection/run-inject.ps1" <<'EOF'
param(
    [Parameter(Mandatory=$true)][int]$Pid,
    [ValidateSet("go", "rust")][string]$Lang = "go"
)
$ErrorActionPreference = 'Stop'
$injector = Join-Path $PSScriptRoot "stage0-injector.exe"
$dllPath = Join-Path $PSScriptRoot "$Lang\stage0_adapter_x86.dll"
$igPath = Join-Path $PSScriptRoot "$Lang\stage0-ig_x86.exe"

if (-not (Test-Path $dllPath)) { throw "DLL not found: $dllPath" }

Write-Host "Injecting $dllPath into PID $Pid..."
& $injector $Pid $dllPath
if ($LASTEXITCODE -ne 0) { throw "Injection failed" }

Write-Host "Starting IG..."
& $igPath $Pid 100 auto
EOF

# 6. Копирование общих файлов
cp -- "$host_sources/run-matrix.ps1" "$bundle/run-matrix.ps1"
cp -- "$host_sources/README.md" "$bundle/README.md"
{
    printf 'version=%s\nhost_revision=%s\npreflight_revision=%s\n' \
        "$version" "$host_revision" "$preflight_revision"
    go version
    rustc --version
    "${STAGE0_CC:-x86_64-w64-mingw32-gcc}" -dumpfullversion
} > "$bundle/BUILD-INFO.txt"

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
                if machine != 0x014c:  # IMAGE_FILE_MACHINE_I386
                    sys.exit(f"Expected x86 PE file: {name}")
            else:
                if machine != 0x8664:  # IMAGE_FILE_MACHINE_AMD64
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