package oog

import (
	"bytes"
	"encoding/csv"
	"encoding/hex"
	"io"
	"os"
	"path/filepath"
	"testing"

	"example.com/lineage2/ig/interlude"
)

// Те же файлы проходит исполнитель Rust. Здесь формат игровых команд проверяет кодек Go.
func TestSharedInterludeWireFixtures(t *testing.T) {
	for _, test := range []struct {
		fixture string
		target  uint32
		creates bool
	}{
		{"stage1-wire-existing.csv", 20, false},
		{"stage1-wire-create.csv", 21, true},
	} {
		t.Run(test.fixture, func(t *testing.T) {
			file, err := os.Open(filepath.Join("..", "..", "fixtures", test.fixture))
			if err != nil {
				t.Fatal(err)
			}
			defer file.Close()
			reader := csv.NewReader(file)
			reader.FieldsPerRecord = -1
			origin := [3]int32{10, -5, 0}
			destination := [3]int32{40, -5, 0}
			selectedSlot := -1
			seen := make(map[byte]int)
			for {
				row, err := reader.Read()
				if err == io.EOF {
					break
				}
				if err != nil {
					t.Fatal(err)
				}
				if len(row) == 7 && row[1] == "in" && row[5] == "game" {
					body := fixtureBody(t, row[6])
					if body[0] == 0x13 {
						roster, err := characters(body)
						if err != nil {
							t.Fatal(err)
						}
						selectedSlot = -1
						for i, character := range roster {
							if character.name == "Scout" && character.id == 42 {
								selectedSlot = i
							}
						}
					}
					continue
				}
				if len(row) != 4 || row[0] != "out" || row[2] != "game" {
					continue
				}
				actual := fixtureBody(t, row[3])
				var want []byte
				switch actual[0] {
				case 0x0b:
					want, err = interlude.CreateCharacterFrame("Scout", interlude.CharacterTemplate{
						ClassID: 1, Stats: [6]uint32{2, 3, 4, 5, 6, 7}, HairStyle: 1,
					})
				case 0x0d:
					if selectedSlot < 0 {
						t.Fatal("персонаж отсутствует в актуальном списке")
					}
					want = interlude.SelectCharacterFrame(uint32(selectedSlot))
				case 0x03:
					want = interlude.EnterWorldFrame()
				case 0x04:
					want, err = interlude.SelectTargetFrame(test.target, origin)
				case 0x01:
					want = appendWords(interlude.MoveFrame(destination, origin), 1)
					le.PutUint16(want, uint16(len(want)))
				default:
					t.Fatalf("неизвестное действие 0x%02x", actual[0])
				}
				if err != nil {
					t.Fatal(err)
				}
				if len(want) != len(actual)+2 || !bytes.Equal(want[2:], actual) {
					t.Fatalf("расхождение с кодеком Go для игровой команды 0x%02x", actual[0])
				}
				seen[actual[0]]++
			}
			for _, opcode := range []byte{0x0d, 0x03, 0x04, 0x01} {
				if seen[opcode] != 1 {
					t.Fatalf("число команд 0x%02x равно %d", opcode, seen[opcode])
				}
			}
			if (seen[0x0b] == 1) != test.creates || seen[0x0b] > 1 {
				t.Fatalf("число команд создания равно %d", seen[0x0b])
			}
		})
	}
}

func fixtureBody(t *testing.T, encoded string) []byte {
	t.Helper()
	frame, err := hex.DecodeString(encoded)
	if err != nil || len(frame) < 3 || int(le.Uint16(frame)) != len(frame) {
		t.Fatal("повреждён открытый игровой кадр в контрольном примере")
	}
	return frame[2:]
}
