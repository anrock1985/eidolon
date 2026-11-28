// Package highfive читает открытое представление двух входящих сообщений из учебной записи.
package highfive

import (
	"encoding/binary"
	"errors"
	"fmt"
	"io"

	"example.com/l2core/internal/world"
)

// Next возвращает одно событие и число занятых им байтов.
// При неполном сообщении вызывающий код сохраняет остаток до следующего чтения.
func Next(data []byte) (world.Event, int, error) {
	if len(data) < 2 {
		return world.Event{}, 0, io.ErrUnexpectedEOF
	}
	size := int(binary.LittleEndian.Uint16(data))
	if size < 3 {
		return world.Event{}, 0, errors.New("длина сообщения меньше заголовка и типа")
	}
	if len(data) < size {
		return world.Event{}, 0, io.ErrUnexpectedEOF
	}

	body := data[2:size]
	var e world.Event
	switch body[0] {
	case 0x18:
		if len(body) < 9 {
			return e, 0, errors.New("неполный заголовок StatusUpdate")
		}
		fields := body[9:]
		count := binary.LittleEndian.Uint32(body[5:9])
		if len(fields)%8 != 0 || uint32(len(fields)/8) != count {
			return e, 0, errors.New("число атрибутов StatusUpdate расходится с длиной")
		}
		for len(fields) > 0 {
			if binary.LittleEndian.Uint32(fields) == 9 {
				e.HP = binary.LittleEndian.Uint32(fields[4:])
				e.HasHP = true
			}
			fields = fields[8:]
		}
	case 0x08:
		if len(body) != 9 {
			return e, 0, errors.New("неверная длина DeleteObject")
		}
		e.Removed = true
	default:
		return e, 0, fmt.Errorf("неподдерживаемый тип 0x%02x", body[0])
	}
	e.ObjectID = binary.LittleEndian.Uint32(body[1:5])
	return e, size, nil
}
