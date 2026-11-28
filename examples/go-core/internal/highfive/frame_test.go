package highfive

import (
	"errors"
	"io"
	"testing"
)

func TestNextRejectsInvalidFrames(t *testing.T) {
	for _, frame := range [][]byte{
		{2, 0},
		{4, 0, 8, 1},
		{3, 0, 0xff},
		{11, 0, 0x18, 42, 0, 0, 0, 255, 255, 255, 255},
	} {
		if _, n, err := Next(frame); err == nil || n != 0 {
			t.Fatalf("неверное сообщение принято: %x", frame)
		}
	}
	for _, frame := range [][]byte{{19}, {19, 0, 0x18, 42}} {
		if _, n, err := Next(frame); !errors.Is(err, io.ErrUnexpectedEOF) || n != 0 {
			t.Fatalf("потерян неполный заголовок или тело: %x", frame)
		}
	}
}
