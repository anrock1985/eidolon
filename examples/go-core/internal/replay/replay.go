package replay

import (
	"fmt"

	"example.com/l2core/internal/highfive"
	"example.com/l2core/internal/world"
)

type Result struct {
	Events       int
	HealRequests int
	Target       world.Target
}

// Run полностью проигрывает запись для одной сессии. Исходный буфер доступен только для чтения.
func Run(data []byte, target world.Target) (Result, error) {
	result := Result{Target: target}
	for offset := 0; offset < len(data); {
		event, size, err := highfive.Next(data[offset:])
		if err != nil {
			return result, fmt.Errorf("смещение %d: %w", offset, err)
		}
		if result.Target.Apply(event) {
			result.HealRequests++
		}
		result.Events++
		offset += size
	}
	return result, nil
}
