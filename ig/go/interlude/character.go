package interlude

import (
	"encoding/binary"
	"fmt"
	"strings"
	"unicode/utf16"
	"unicode/utf8"
)

type CharacterTemplate struct {
	Race, Sex, ClassID uint32
	// Stats содержит INT, STR, CON, MEN, DEX и WIT в порядке обмена L2ex.
	Stats                      [6]uint32
	HairStyle, HairColor, Face uint32
}

func ProtocolVersionFrame(revision uint32) []byte {
	frame := newFrame(0x00, 4)
	binary.LittleEndian.PutUint32(frame[3:], revision)
	return frame
}

func CreateCharacterFrame(name string, template CharacterTemplate) ([]byte, error) {
	if name == "" || !utf8.ValidString(name) || strings.ContainsRune(name, 0) {
		return nil, fmt.Errorf("имя персонажа пустое или содержит некорректный символ")
	}
	units := utf16.Encode([]rune(name))
	fields := [12]uint32{
		template.Race, template.Sex, template.ClassID,
		template.Stats[0], template.Stats[1], template.Stats[2],
		template.Stats[3], template.Stats[4], template.Stats[5],
		template.HairStyle, template.HairColor, template.Face,
	}
	const frameLimit = 65535
	if len(units) > (frameLimit-3-2-len(fields)*4)/2 {
		return nil, fmt.Errorf("имя персонажа не помещается в игровой кадр")
	}
	nameBytes := (len(units) + 1) * 2
	frame := newFrame(0x0b, nameBytes+len(fields)*4)
	body := frame[3:]
	for i, unit := range units {
		binary.LittleEndian.PutUint16(body[i*2:], unit)
	}
	for i, field := range fields {
		binary.LittleEndian.PutUint32(body[nameBytes+i*4:], field)
	}
	return frame, nil
}

func SelectCharacterFrame(slot uint32) []byte {
	frame := newFrame(0x0d, 18)
	binary.LittleEndian.PutUint32(frame[3:], slot)
	return frame
}

func EnterWorldFrame() []byte {
	return newFrame(0x03, 0)
}
