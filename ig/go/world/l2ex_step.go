package world

import (
	"fmt"
	"io"

	"example.com/lineage2/ig/interlude"
)

// CheckL2exStep воспроизводит игровой обмен по заранее записанным ответам.
func CheckL2exStep(input io.Reader, output io.Writer, destination [3]int32) error {
	state := scene{objects: make(map[uint32]object)}
	var ownID, targetID uint32
	want := position{destination[0], destination[1], destination[2]}
	for number := 1; ; number++ {
		event, err := interlude.Read(input)
		if err != nil {
			return fmt.Errorf("ERR-IG-005: проверка шага не завершена, кадр %d: %w", number, err)
		}
		location := position{event.X, event.Y, event.Z}
		switch event.Kind {
		case interlude.Self:
			if ownID == 0 {
				if location == want {
					return fmt.Errorf("ERR-IG-005: точка шага совпадает с начальной позицией")
				}
				ownID = event.ID
				state.self = &location
				delete(state.objects, ownID)
				frame := interlude.MoveFrame(destination, [3]int32{location.x, location.y, location.z})
				if _, err := fmt.Fprintf(output, "move %x\n", frame); err != nil {
					return err
				}
				continue
			}
			if event.ID != ownID {
				return fmt.Errorf("ERR-IG-005: изменился ID своего персонажа")
			}
			state.self = &location
			if location != want || targetID != 0 {
				continue
			}
			targetID = state.nearest()
			if targetID == 0 {
				return fmt.Errorf("ERR-IG-005: после шага нет цели в окружении")
			}
			frame, err := interlude.SelectTargetFrame(targetID, destination)
			if err != nil {
				return err
			}
			if _, err := fmt.Fprintf(output, "select %x\n", frame); err != nil {
				return err
			}
		case interlude.Player, interlude.NPC:
			if event.ID != ownID {
				state.objects[event.ID] = object{"actor", location}
			}
		case interlude.Remove:
			delete(state.objects, event.ID)
			if event.ID == ownID || event.ID == targetID {
				return fmt.Errorf("ERR-IG-005: персонаж или выбранная цель исчезли до подтверждения")
			}
		case interlude.Target:
			if targetID == event.ID {
				_, err := fmt.Fprintf(output, "confirmed id=%d\n", targetID)
				return err
			}
		}
	}
}
