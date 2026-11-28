package main

import (
	"fmt"
	"os"

	"example.com/lineage2/ig/world"
)

func main() {
	if len(os.Args) == 1 {
		if err := showLauncher(); err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
		return
	}
	if len(os.Args) != 3 {
		fmt.Fprintln(os.Stderr, "ERR-IG-001: укажите replay <запись> или launch <файл настроек>")
		os.Exit(2)
	}
	var err error
	switch os.Args[1] {
	case "replay":
		err = replay(os.Args[2])
	case "launch":
		err = launchClient(os.Args[2])
	default:
		err = fmt.Errorf("ERR-IG-001: неизвестная команда")
	}
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}

func replay(path string) error {
	file, err := os.Open(path)
	if err != nil {
		return fmt.Errorf("ERR-IG-005: не удалось открыть запись: %w", err)
	}
	defer file.Close()
	return world.Replay(file, os.Stdout)
}
