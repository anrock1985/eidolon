//go:build !windows

package main

import "fmt"

func showLauncher() error {
	return fmt.Errorf("ERR-IG-002: графический запуск клиента доступен на Windows")
}
