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

//go:embed panel.ps1
var panelScript string

func showPanel() error {
	executable, err := os.Executable()
	if err != nil {
		return err
	}
	powershell := filepath.Join(os.Getenv("SystemRoot"), "System32", "WindowsPowerShell", "v1.0", "powershell.exe")
	command := exec.Command(powershell, "-NoProfile", "-NonInteractive", "-STA", "-Command",
		"& ([scriptblock]::Create($env:L2_OOG_PANEL))")
	command.Env = append(os.Environ(), "L2_OOG_EXE="+executable, "L2_OOG_PANEL="+panelScript)
	command.SysProcAttr = &syscall.SysProcAttr{CreationFlags: 0x08000000}
	if output, err := command.CombinedOutput(); err != nil {
		return fmt.Errorf("ERR-OOG-004: %w: %s", err, output)
	}
	return nil
}
