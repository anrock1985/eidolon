package oog

import (
	"bytes"
	"io"
	"testing"

	"example.com/lineage2/ig/interlude"
)

func TestGameScenario(t *testing.T) {
	var incoming, outgoing bytes.Buffer
	key := []byte{10, 20, 30, 40, 50, 60, 70, 80}
	server := gameWire{stream: struct {
		io.Reader
		io.Writer
	}{&outgoing, &incoming}}
	mustWrite := func(body []byte) {
		t.Helper()
		if err := server.write(body); err != nil {
			t.Fatal(err)
		}
	}
	mustWrite(append([]byte{0, 1}, key...))
	server.enable(key)
	mustWrite(appendWords([]byte{0x13}, 0))
	mustWrite(appendWords([]byte{0x19}, 1))
	list := appendWords([]byte{0x13}, 1)
	list = appendWords(appendWide(list, "Scout"), 42)
	list = appendWide(list, "test")
	mustWrite(append(list, make([]byte, 293)...))
	mustWrite(appendWords(appendWide([]byte{0x15}, "Scout"), 42))
	mustWrite(appendWords([]byte{0x04}, 0, 0, 0, 0, 42))
	mustWrite(appendWords([]byte{0x03}, 3, 0, 0, 0, 20))
	mustWrite(appendWords([]byte{0x16}, 10, 1000000, 0, 10, 0, 0))
	mustWrite(appendWords([]byte{0x0b}, 30, 1, 9, 0, 0))
	mustWrite(appendWords([]byte{0x47}, 42, 9, 0, 0, 0))
	mustWrite(append(appendWords([]byte{0xa6}, 10), 0, 0))

	var events []Event
	s := session{
		wire: gameWire{stream: struct {
			io.Reader
			io.Writer
		}{&incoming, &outgoing}},
		emit:    func(event Event) { events = append(events, event) },
		objects: make(map[uint32]worldObject),
	}
	create, err := interlude.CreateCharacterFrame("Scout", interlude.CharacterTemplate{})
	if err != nil {
		t.Fatal(err)
	}
	steps := []func() error{
		func() error {
			return s.startGame(746, "test", loginResult{loginKeys: [2]uint32{1, 2}, playKeys: [2]uint32{3, 4}})
		},
		func() error { return s.create(create[2:], "Scout") },
		s.enter,
		func() error { return s.step([3]int32{9, 0, 0}) },
		s.target,
	}
	for i, step := range steps {
		if err := step(); err != nil {
			t.Fatalf("шаг %d: %v", i, err)
		}
	}
	plain, err := readFrame(&outgoing)
	if err != nil || !bytes.Equal(plain, []byte{0, 0xea, 2, 0, 0}) {
		t.Fatalf("объявление ревизии: %x, %v", plain, err)
	}
	for _, want := range []byte{8, 0x0b, 0x0d, 3, 1, 4} {
		body, err := server.read()
		if err != nil || body[0] != want {
			t.Fatalf("ожидалась команда %02x, получено %x, %v", want, body, err)
		}
		if want == 4 && le.Uint32(body[1:]) != 10 {
			t.Fatalf("неожиданная цель: %x", body)
		}
	}
	if len(events) == 0 || events[len(events)-1].Target != 10 || s.position != ([3]int32{9, 0, 0}) {
		t.Fatalf("нет подтверждения шага и цели: %+v", events)
	}
}
