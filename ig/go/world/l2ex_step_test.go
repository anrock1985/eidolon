package world

import (
	"bytes"
	"encoding/hex"
	"strings"
	"testing"
)

func TestCheckL2exStep(t *testing.T) {
	const observations = "1700040000000000000000000000000000000001000000" +
		"13000303000000000000000000000014000000" +
		"1b00160a00000040420f00000000000a0000000000000000000000" +
		"1700040900000000000000000000000000000001000000"
	const confirmed = "0900a60a0000000000"
	const expected = "move 1b0001090000000000000000000000000000000000000000000000\n" +
		"select 1400040a00000009000000000000000000000000\n" +
		"confirmed id=10\n"
	var output bytes.Buffer
	data, err := hex.DecodeString(observations + confirmed)
	if err != nil {
		t.Fatal(err)
	}
	if err := CheckL2exStep(bytes.NewReader(data), &output, [3]int32{9, 0, 0}); err != nil {
		t.Fatal(err)
	}
	if output.String() != expected {
		t.Fatalf("результат: %q", output.String())
	}
	output.Reset()
	err = CheckL2exStep(bytes.NewReader(data[:len(data)-9]), &output, [3]int32{9, 0, 0})
	if err == nil || strings.Contains(output.String(), "confirmed") {
		t.Fatalf("ожидается незавершённый сценарий: %v, %q", err, output.String())
	}
}
