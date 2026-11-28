package interlude

import (
	"encoding/binary"
	"fmt"
)

func MoveFrame(destination, origin [3]int32) []byte {
	frame := newFrame(0x01, 24)
	putPosition(frame[3:], destination)
	putPosition(frame[15:], origin)
	return frame
}

func SelectTargetFrame(id uint32, origin [3]int32) ([]byte, error) {
	if id == 0 {
		return nil, fmt.Errorf("выбор цели требует ненулевого ID")
	}
	frame := newFrame(0x04, 17)
	binary.LittleEndian.PutUint32(frame[3:], id)
	putPosition(frame[7:], origin)
	// Последний байт равен нулю для обычного выбора.
	return frame, nil
}

func newFrame(opcode byte, bodyLength int) []byte {
	frame := make([]byte, bodyLength+3)
	binary.LittleEndian.PutUint16(frame, uint16(len(frame)))
	frame[2] = opcode
	return frame
}

func putPosition(output []byte, coordinates [3]int32) {
	for index, coordinate := range coordinates {
		binary.LittleEndian.PutUint32(output[index*4:], uint32(coordinate))
	}
}
