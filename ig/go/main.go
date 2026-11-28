package main

import (
	"fmt"
	"io"
	"os"
	"strconv"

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
	if os.Args[1] == "check-l2ex-step" {
		if err := checkStep(os.Args[2:]); err != nil {
			fmt.Fprintln(os.Stderr, err)
			os.Exit(1)
		}
		return
	}
	if len(os.Args) != 3 {
		fmt.Fprintln(os.Stderr, "ERR-IG-001: укажите replay <запись>, replay-l2ex <кадры>, launch <файл настроек> или ls-preflight <l2.exe>")
		os.Exit(2)
	}
	var err error
	switch os.Args[1] {
	case "replay":
		err = replay(os.Args[2], world.Replay)
	case "replay-l2ex":
		err = replay(os.Args[2], world.ReplayL2ex)
	case "launch":
		err = launchClient(os.Args[2])
	case "ls-preflight":
		err = runLSPreflight(os.Args[2])
	default:
		err = fmt.Errorf("ERR-IG-001: неизвестная команда")
	}
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}

func checkStep(arguments []string) error {
	if len(arguments) != 4 {
		return fmt.Errorf("ERR-IG-001: укажите check-l2ex-step <кадры> <x> <y> <z>")
	}
	var destination [3]int32
	for index, value := range arguments[1:] {
		coordinate, err := strconv.ParseInt(value, 10, 32)
		if err != nil {
			return fmt.Errorf("ERR-IG-001: координата %q должна быть целым 32-битным числом", value)
		}
		destination[index] = int32(coordinate)
	}
	return replay(arguments[0], func(input io.Reader, output io.Writer) error {
		return world.CheckL2exStep(input, output, destination)
	})
}

func replay(path string, read func(io.Reader, io.Writer) error) error {
	file, err := os.Open(path)
	if err != nil {
		return fmt.Errorf("ERR-IG-005: не удалось открыть запись: %w", err)
	}
	defer file.Close()
	return read(file, os.Stdout)
}
