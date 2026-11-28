package interlude

import (
	"bytes"
	"encoding/hex"
	"testing"
)

func TestCharacterCommands(t *testing.T) {
	template := CharacterTemplate{
		Race: 1, Sex: 2, ClassID: 3,
		Stats:     [6]uint32{4, 5, 6, 7, 8, 9},
		HairStyle: 10, HairColor: 11, Face: 12,
	}
	creation, err := CreateCharacterFrame("А", template)
	if err != nil {
		t.Fatal(err)
	}
	cases := []struct {
		frame []byte
		want  string
	}{
		{ProtocolVersionFrame(746), "070000ea020000"},
		{creation, "37000b100400000100000002000000030000000400000005000000060000000700000008000000090000000a0000000b0000000c000000"},
		{SelectCharacterFrame(2), "15000d020000000000000000000000000000000000"},
		{EnterWorldFrame(), "030003"},
	}
	for _, test := range cases {
		if got := hex.EncodeToString(test.frame); got != test.want {
			t.Errorf("пакет = %s, ожидается %s", got, test.want)
		}
	}
	if _, err := CreateCharacterFrame("a\x00b", template); err == nil {
		t.Error("имя с нулевым символом должно быть отклонено")
	}
}

func TestCharacterAnswers(t *testing.T) {
	cases := []struct {
		frame string
		want  Observation
	}{
		{"07001901000000", Observation{Kind: CharacterCreated}},
		{"07001a04000000", Observation{Kind: CharacterCreateFailed, Reason: 4}},
		{"0b0015100400002a000000", Observation{Kind: CharacterSelected, ID: 42}},
	}
	for _, test := range cases {
		input, err := hex.DecodeString(test.frame)
		if err != nil {
			t.Fatal(err)
		}
		got, err := Read(bytes.NewReader(input))
		if err != nil || got != test.want {
			t.Errorf("кадр %s: получено %+v, ошибка %v", test.frame, got, err)
		}
	}
	bad := []byte{5, 0, 0x15, 0x10, 0x04}
	if _, err := Read(bytes.NewReader(bad)); err == nil {
		t.Error("незавершённое имя в подтверждении должно быть отклонено")
	}
}
