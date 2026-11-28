package oog

import (
	"encoding/binary"
	"fmt"
	"io"
)

var le = binary.LittleEndian

func readFrame(input io.Reader) ([]byte, error) {
	var header [2]byte
	if _, err := io.ReadFull(input, header[:]); err != nil {
		return nil, err
	}
	size := int(le.Uint16(header[:]))
	if size < 3 {
		return nil, fmt.Errorf("некорректная длина кадра %d", size)
	}
	body := make([]byte, size-2)
	if _, err := io.ReadFull(input, body); err != nil {
		return nil, err
	}
	return body, nil
}

func writeFrame(output io.Writer, body []byte) error {
	if len(body) == 0 || len(body) > 65533 {
		return fmt.Errorf("недопустимый размер тела кадра")
	}
	frame := make([]byte, len(body)+2)
	le.PutUint16(frame, uint16(len(frame)))
	copy(frame[2:], body)
	n, err := output.Write(frame)
	if err == nil && n != len(frame) {
		return io.ErrShortWrite
	}
	return err
}

func appendWords(body []byte, words ...uint32) []byte {
	for _, word := range words {
		body = le.AppendUint32(body, word)
	}
	return body
}
