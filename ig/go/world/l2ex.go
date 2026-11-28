package world

import (
	"fmt"
	"io"

	"example.com/lineage2/ig/interlude"
)

func ReplayL2ex(input io.Reader, output io.Writer) error {
	state := scene{objects: make(map[uint32]object)}
	var ownID, confirmedTarget uint32
	for number := 1; ; number++ {
		event, err := interlude.Read(input)
		if err == io.EOF {
			break
		}
		if err != nil {
			return fmt.Errorf("ERR-IG-005: кадр %d: %w", number, err)
		}
		location := position{event.X, event.Y, event.Z}
		switch event.Kind {
		case interlude.Self:
			ownID = event.ID
			state.self = &location
			delete(state.objects, ownID)
		case interlude.Player, interlude.NPC, interlude.Item:
			if event.ID == ownID {
				continue
			}
			kind := "actor"
			if event.Kind == interlude.Item {
				kind = "item"
			}
			state.objects[event.ID] = object{kind, location}
		case interlude.Remove:
			delete(state.objects, event.ID)
			if event.ID == confirmedTarget {
				confirmedTarget = 0
			}
			if event.ID == ownID {
				ownID = 0
				state.self = nil
			}
		case interlude.Target:
			confirmedTarget = event.ID
		}
	}
	if ownID == 0 {
		return fmt.Errorf("ERR-IG-005: в записи нет актуальной позиции своего персонажа")
	}
	_, err := fmt.Fprintf(output, "candidate id=%d\nconfirmed id=%d\n", state.nearest(), confirmedTarget)
	return err
}
