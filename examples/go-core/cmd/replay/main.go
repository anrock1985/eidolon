package main

import (
	_ "embed"
	"encoding/hex"
	"flag"
	"fmt"
	"os"
	"strings"
	"sync"

	"example.com/l2core/internal/replay"
	"example.com/l2core/internal/world"
)

//go:embed training-h5.hex
var trainingHex string

func main() {
	sessions := flag.Int("sessions", 1, "число параллельных сессий")
	flag.Parse()
	if *sessions < 1 {
		fmt.Fprintln(os.Stderr, "число сессий должно быть положительным")
		os.Exit(2)
	}
	data, err := hex.DecodeString(strings.TrimSpace(trainingHex))
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}

	results := make([]replay.Result, *sessions)
	errs := make([]error, *sessions)
	var group sync.WaitGroup
	for i := range results {
		group.Add(1)
		go func(index int) {
			defer group.Done()
			results[index], errs[index] = replay.Run(data, world.Target{ID: 42, MaxHP: 1000})
		}(i)
	}
	group.Wait()

	var events, requests, cleared int
	for i, result := range results {
		if errs[i] != nil {
			fmt.Fprintf(os.Stderr, "сессия %d: %v\n", i+1, errs[i])
			os.Exit(1)
		}
		events += result.Events
		requests += result.HealRequests
		if result.Target.ID == 0 {
			cleared++
		}
	}
	fmt.Printf("Сессии: %d. События: %d. Намерения лечения: %d. Снятые цели: %d.\n", *sessions, events, requests, cleared)
}
