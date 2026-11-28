package main

import (
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
)

func launchClient(settingsPath string) error {
	if runtime.GOOS != "windows" {
		return fmt.Errorf("ERR-IG-002: запуск клиента доступен на Windows")
	}
	settings, err := os.ReadFile(settingsPath)
	if err != nil {
		return fmt.Errorf("ERR-IG-003: не удалось прочитать настройки: %w", err)
	}
	clientPath := strings.TrimSuffix(strings.TrimSuffix(string(settings), "\n"), "\r")
	if !filepath.IsAbs(clientPath) || strings.ContainsAny(clientPath, "\r\n\x00") ||
		!strings.EqualFold(filepath.Ext(clientPath), ".exe") {
		return fmt.Errorf("ERR-IG-003: укажите абсолютный путь к файлу .exe одной строкой")
	}
	info, err := os.Stat(clientPath)
	if err != nil || !info.Mode().IsRegular() {
		return fmt.Errorf("ERR-IG-003: исполняемый файл клиента недоступен")
	}
	pid, window, err := launchExecutable(clientPath)
	if err != nil {
		return err
	}
	fmt.Printf("client_window_found pid=%d hwnd=0x%x\n", pid, window)
	return nil
}

func launchExecutable(clientPath string) (int, uintptr, error) {
	command := exec.Command(clientPath)
	command.Dir = filepath.Dir(clientPath)
	if err := command.Start(); err != nil {
		return 0, 0, fmt.Errorf("ERR-IG-004: Windows не запустила процесс клиента: %w", err)
	}
	pid := command.Process.Pid
	window, err := waitForWindow(pid)
	releaseError := command.Process.Release()
	if err != nil {
		return pid, 0, err
	}
	if releaseError != nil {
		return pid, window, fmt.Errorf("ERR-IG-004: не удалось освободить дескриптор процесса: %w", releaseError)
	}
	return pid, window, nil
}
