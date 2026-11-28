package world

import (
	"bytes"
	"encoding/hex"
	"strings"
	"testing"
)

func TestReplayL2ex(t *testing.T) {
	const frames = "1700040000000000000000000000000000000001000000" +
		"13000303000000000000000000000014000000" +
		"1b00160a00000040420f00000000000a0000000000000000000000" +
		"1f000b1e000000010000000100000000000000000000000000000001000000" +
		"0900a6140000000000" +
		"07001214000000"
	input, err := hex.DecodeString(frames)
	if err != nil {
		t.Fatal(err)
	}
	var output bytes.Buffer
	if err := ReplayL2ex(bytes.NewReader(input), &output); err != nil {
		t.Fatal(err)
	}
	if got := output.String(); got != "candidate id=10\nconfirmed id=0\n" {
		t.Fatalf("результат: %q", got)
	}
	output.Reset()
	err = ReplayL2ex(bytes.NewReader(input[:len(input)-1]), &output)
	if err == nil || !strings.Contains(err.Error(), "кадр 6") {
		t.Fatalf("ожидается ошибка шестого кадра, получено: %v", err)
	}
}
