package main

import (
	"encoding/hex"
	"strings"
	"testing"

	"example.com/l2core/internal/replay"
	"example.com/l2core/internal/world"
)

func TestTrainingReplay(t *testing.T) {
	data, err := hex.DecodeString(strings.TrimSpace(trainingHex))
	if err != nil {
		t.Fatal(err)
	}
	result, err := replay.Run(data, world.Target{ID: 42, MaxHP: 1000})
	if err != nil || result.Events != 2 || result.HealRequests != 1 || result.Target.ID != 0 {
		t.Fatalf("проигрывание: %+v, ошибка %v", result, err)
	}
	result, err = replay.Run(data[:len(data)-1], world.Target{ID: 42, MaxHP: 1000})
	if err == nil || result.Target.ID != 42 || result.Target.HP != 250 {
		t.Fatal("оборванная запись должна сохранить только подтверждённое изменение HP")
	}
}
