package oog

import (
	"fmt"
	"io"
	"unicode/utf16"
)

type gameWire struct {
	stream             io.ReadWriter
	incoming, outgoing [16]byte
	ready              bool
}

func (wire *gameWire) enable(key []byte) {
	copy(wire.incoming[:8], key)
	copy(wire.incoming[8:], []byte{0xc8, 0x27, 0x93, 0x01, 0xa1, 0x6c, 0x31, 0x97})
	wire.outgoing = wire.incoming
	wire.ready = true
}

func (wire *gameWire) read() ([]byte, error) {
	body, err := readFrame(wire.stream)
	if err != nil {
		return nil, err
	}
	if wire.ready {
		gameTransform(body, &wire.incoming, true)
	}
	return body, nil
}

func (wire *gameWire) write(body []byte) error {
	if wire.ready {
		body = append([]byte(nil), body...)
		gameTransform(body, &wire.outgoing, false)
	}
	return writeFrame(wire.stream, body)
}

func gameTransform(body []byte, key *[16]byte, decrypt bool) {
	var previous byte
	for i, value := range body {
		body[i] = value ^ key[i%16] ^ previous
		if decrypt {
			previous = value
		} else {
			previous = body[i]
		}
	}
	le.PutUint32(key[8:], le.Uint32(key[8:])+uint32(len(body)))
}

func wideString(body []byte) (string, []byte, error) {
	var units []uint16
	for len(body) >= 2 {
		unit := le.Uint16(body)
		body = body[2:]
		if unit == 0 {
			return string(utf16.Decode(units)), body, nil
		}
		units = append(units, unit)
	}
	return "", nil, fmt.Errorf("строка не завершена")
}

func appendWide(body []byte, value string) []byte {
	for _, unit := range utf16.Encode([]rune(value)) {
		body = le.AppendUint16(body, unit)
	}
	return le.AppendUint16(body, 0)
}

type character struct {
	name string
	id   uint32
}

func characters(body []byte) ([]character, error) {
	const fixedWidth = 293
	if len(body) < 5 {
		return nil, fmt.Errorf("неполный список персонажей")
	}
	count := le.Uint32(body[1:])
	body = body[5:]
	if uint64(count)*uint64(fixedWidth+8) > uint64(len(body)) {
		return nil, fmt.Errorf("некорректное число персонажей")
	}
	result := make([]character, 0, int(count))
	for range count {
		name, afterName, err := wideString(body)
		if err != nil || len(afterName) < 4 {
			return nil, fmt.Errorf("неполная запись персонажа")
		}
		id := le.Uint32(afterName)
		_, rest, err := wideString(afterName[4:])
		if err != nil || len(rest) < fixedWidth {
			return nil, fmt.Errorf("неполная запись персонажа")
		}
		result = append(result, character{name: name, id: id})
		body = rest[fixedWidth:]
	}
	return result, nil
}
