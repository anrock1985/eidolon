// Команда measure измеряет длительность серии разборов в памяти.
package main

import (
	"encoding/hex"
	"fmt"
	"os"
	"slices"
	"strings"
	"time"

	"example.com/l2core/internal/replay"
	"example.com/l2core/internal/world"
)

func main() {
	if len(os.Args) != 2 {
		fmt.Fprintln(os.Stderr, "укажите файл HEX")
		os.Exit(2)
	}
	input, err := os.ReadFile(os.Args[1])
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	data, err := hex.DecodeString(strings.TrimSpace(string(input)))
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	const warmup = 2000
	const samples = 20000
	durations := make([]int64, 0, samples)
	for round := 0; round < warmup+samples; round++ {
		start := time.Now()
		var events, heals, cleared int
		for i := 0; i < 36; i++ {
			result, err := replay.Run(data, world.Target{ID: 42, MaxHP: 1000})
			if err != nil {
				fmt.Fprintln(os.Stderr, err)
				os.Exit(1)
			}
			events += result.Events
			heals += result.HealRequests
			if result.Target.ID == 0 {
				cleared++
			}
		}
		elapsed := time.Since(start).Nanoseconds()
		if events != 72 || heals != 36 || cleared != 36 {
			panic("контрольный результат расходится с записью")
		}
		if round >= warmup {
			durations = append(durations, elapsed)
		}
	}
	slices.Sort(durations)
	fmt.Printf("p50=%d p99=%d ns\n", durations[samples/2-1], durations[samples*99/100-1])
}
