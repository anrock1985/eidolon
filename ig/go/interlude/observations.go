package interlude

import (
	"encoding/binary"
	"fmt"
	"io"
)

type Kind uint8

const (
	Unknown Kind = iota
	Self
	Player
	NPC
	Item
	Remove
	Target
	CharacterCreated
	CharacterCreateFailed
	CharacterSelected
)

type Observation struct {
	Kind    Kind
	ID      uint32
	X, Y, Z int32
	Reason  uint32
}

// Read читает один входящий игровой кадр с открытым телом.
func Read(input io.Reader) (Observation, error) {
	var header [2]byte
	if _, err := io.ReadFull(input, header[:]); err != nil {
		return Observation{}, err
	}
	length := int(binary.LittleEndian.Uint16(header[:]))
	if length < 3 {
		return Observation{}, fmt.Errorf("некорректная длина кадра %d", length)
	}
	payload := make([]byte, length-2)
	if _, err := io.ReadFull(input, payload); err != nil {
		return Observation{}, fmt.Errorf("неполное тело кадра: %w", err)
	}
	switch payload[0] {
	case 0x19, 0x1a:
		if len(payload) < 5 {
			return Observation{}, fmt.Errorf("неполный результат создания персонажа")
		}
		if payload[0] == 0x19 {
			return Observation{Kind: CharacterCreated}, nil
		}
		return Observation{Kind: CharacterCreateFailed, Reason: binary.LittleEndian.Uint32(payload[1:])}, nil
	case 0x15:
		for offset := 1; offset+1 < len(payload); offset += 2 {
			if binary.LittleEndian.Uint16(payload[offset:]) != 0 {
				continue
			}
			if len(payload)-offset < 6 {
				break
			}
			id := binary.LittleEndian.Uint32(payload[offset+2:])
			if id != 0 {
				return Observation{Kind: CharacterSelected, ID: id}, nil
			}
			break
		}
		return Observation{}, fmt.Errorf("неполное или некорректное подтверждение выбора персонажа")
	}
	var kind Kind
	var idOffset, xyzOffset, minimum int
	switch payload[0] {
	case 0x04:
		kind, idOffset, xyzOffset, minimum = Self, 17, 1, 21
	case 0x03:
		kind, idOffset, xyzOffset, minimum = Player, 13, 1, 17
	case 0x16:
		kind, idOffset, xyzOffset, minimum = NPC, 1, 13, 25
	case 0x0b:
		kind, idOffset, xyzOffset, minimum = Item, 1, 9, 29
	case 0x12:
		kind, idOffset, minimum = Remove, 1, 5
	case 0xa6:
		kind, idOffset, minimum = Target, 1, 7
	default:
		return Observation{}, nil
	}
	if len(payload) < minimum {
		return Observation{}, fmt.Errorf("сообщение 0x%02x короче ожидаемого префикса", payload[0])
	}
	event := Observation{Kind: kind, ID: binary.LittleEndian.Uint32(payload[idOffset:])}
	if event.ID == 0 {
		return Observation{}, fmt.Errorf("сообщение 0x%02x содержит нулевой ID", payload[0])
	}
	if xyzOffset != 0 {
		event.X = int32(binary.LittleEndian.Uint32(payload[xyzOffset:]))
		event.Y = int32(binary.LittleEndian.Uint32(payload[xyzOffset+4:]))
		event.Z = int32(binary.LittleEndian.Uint32(payload[xyzOffset+8:]))
	}
	return event, nil
}
