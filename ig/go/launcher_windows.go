//go:build windows

package main

import (
	_ "embed"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"syscall"
)

//go:embed launcher.ps1
var launcherScript string

func showLauncher() error {
	executable, err := os.Executable()
	if err != nil {
		return fmt.Errorf("ERR-IG-007: не удалось определить путь приложения: %w", err)
	}
	powershell := filepath.Join(os.Getenv("SystemRoot"), "System32", "WindowsPowerShell", "v1.0", "powershell.exe")
	command := exec.Command(powershell, "-NoProfile", "-NonInteractive", "-STA", "-Command",
		"& ([scriptblock]::Create($env:LINEAGE2_IG_UI))")
	command.Env = append(os.Environ(), "LINEAGE2_IG_EXE="+executable, "LINEAGE2_IG_UI="+launcherScript)
	// Скрываем консоль PowerShell, сохраняя видимость первого окна WinForms.
	const createNoWindow = 0x08000000
	command.SysProcAttr = &syscall.SysProcAttr{CreationFlags: createNoWindow}
	if output, err := command.CombinedOutput(); err != nil {
		return fmt.Errorf("ERR-IG-007: не удалось открыть окно IG: %w\n%s", err, output)
	}
	return nil
}
