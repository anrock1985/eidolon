package main

import (
	"crypto/sha256"
	"debug/pe"
	"errors"
	"fmt"
	"io"
	"log"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"time"
)

func runLSPreflight(clientPath string) (result error) {
	if runtime.GOOS != "windows" {
		return errors.New("ERR-IG-002: диагностика клиента доступна на Windows")
	}
	if err := os.MkdirAll("runs", 0700); err != nil {
		return fmt.Errorf("ERR-IG-012: не удалось открыть каталог журналов: %w", err)
	}
	folder, err := os.MkdirTemp("runs", "ls-"+time.Now().UTC().Format("20060102T150405Z")+"-")
	if err != nil {
		return fmt.Errorf("ERR-IG-012: не удалось создать каталог прогона: %w", err)
	}
	report := filepath.Join(folder, "debug.log")
	file, err := os.OpenFile(report, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0600)
	if err != nil {
		return fmt.Errorf("ERR-IG-012: не удалось открыть журнал: %w", err)
	}
	fmt.Printf("Report: %s\n", report)
	logger := log.New(file, "", log.Ldate|log.Ltime|log.Lmicroseconds|log.LUTC)
	defer func() {
		if result != nil {
			logger.Printf("result=failed error=%q", result)
		} else {
			logger.Print("result=window_found integration=unverified")
		}
		if err := file.Close(); err != nil {
			result = errors.Join(result, fmt.Errorf("ERR-IG-012: не удалось закрыть журнал: %w", err))
		}
	}()
	logger.Printf("profile=l2cat-ls preflight_arch=%s", runtime.GOARCH)
	path, err := filepath.Abs(clientPath)
	if err != nil || !strings.EqualFold(filepath.Base(path), "l2.exe") {
		return errors.New("ERR-IG-013: укажите путь к l2.exe клиента LS")
	}
	hash, machine, err := fingerprintExecutable(path)
	if err != nil {
		return fmt.Errorf("ERR-IG-013: не удалось проверить исполняемый файл: %w", err)
	}
	logger.Printf("phase=client_identified file=l2.exe sha256=%s pe_machine=0x%04x", hash, machine)
	start := time.Now()
	pid, window, err := launchExecutable(path)
	logger.Printf("phase=launch_returned pid=%d hwnd=0x%x elapsed_ms=%d", pid, window, time.Since(start).Milliseconds())
	return err
}

func fingerprintExecutable(path string) (string, uint16, error) {
	file, err := os.Open(path)
	if err != nil {
		return "", 0, err
	}
	defer file.Close()
	info, err := file.Stat()
	if err != nil {
		return "", 0, err
	}
	if !info.Mode().IsRegular() {
		return "", 0, errors.New("ожидался обычный файл")
	}
	image, err := pe.NewFile(file)
	if err != nil {
		return "", 0, err
	}
	digest := sha256.New()
	if _, err := io.Copy(digest, file); err != nil {
		return "", 0, err
	}
	return fmt.Sprintf("%x", digest.Sum(nil)), image.Machine, nil
}
