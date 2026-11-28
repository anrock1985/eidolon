//go:build !windows

package main

import "fmt"

func waitForWindow(int) (uintptr, error) {
	return 0, fmt.Errorf("ERR-IG-002: запуск клиента доступен на Windows")
}
