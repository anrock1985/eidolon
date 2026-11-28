//go:build !windows

package main

import "fmt"

func showPanel() error {
	return fmt.Errorf("ERR-OOG-001: укажите путь к JSON-профилю для консольного прогона")
}
