package world

import (
	"bufio"
	"fmt"
	"io"
	"strconv"
	"strings"
)

type position struct {
	x, y, z int32
}

type object struct {
	kind string
	position
}

type scene struct {
	self    *position
	objects map[uint32]object
	pending uint32
}

func Replay(input io.Reader, output io.Writer) error {
	state := scene{objects: make(map[uint32]object)}
	scanner := bufio.NewScanner(input)
	for number := 1; scanner.Scan(); number++ {
		if err := state.apply(strings.Split(strings.TrimSuffix(scanner.Text(), "\r"), ","), output); err != nil {
			return fmt.Errorf("ERR-IG-005: строка %d: %w", number, err)
		}
	}
	if err := scanner.Err(); err != nil {
		return fmt.Errorf("ERR-IG-005: чтение записи: %w", err)
	}
	if state.pending != 0 {
		return fmt.Errorf("ERR-IG-005: выбор цели остался без подтверждения")
	}
	return nil
}

func (state *scene) apply(fields []string, output io.Writer) error {
	switch {
	case fields[0] == "self" && len(fields) == 4:
		where, err := parsePosition(fields[1:])
		if err != nil {
			return err
		}
		state.self = &where
	case fields[0] == "upsert" && len(fields) == 6:
		id, err := parseID(fields[1])
		if err != nil {
			return err
		}
		kind := fields[2]
		if kind != "player" && kind != "npc" && kind != "item" {
			return fmt.Errorf("неизвестный тип объекта")
		}
		where, err := parsePosition(fields[3:])
		if err != nil {
			return err
		}
		state.objects[id] = object{kind, where}
	case fields[0] == "remove" && len(fields) == 2:
		id, err := parseID(fields[1])
		if err != nil {
			return err
		}
		delete(state.objects, id)
		if state.pending == id {
			state.pending = 0
		}
	case fields[0] == "disconnect" && len(fields) == 1:
		state.self = nil
		clear(state.objects)
		state.pending = 0
	case fields[0] == "choose" && len(fields) == 1:
		state.pending = state.nearest()
		_, err := fmt.Fprintf(output, "candidate id=%d\n", state.pending)
		return err
	case fields[0] == "confirm" && len(fields) == 2:
		id, err := parseID(fields[1])
		if err != nil {
			return err
		}
		if state.pending != id {
			return fmt.Errorf("подтверждение не совпадает с ожидаемой целью")
		}
		state.pending = 0
		_, err = fmt.Fprintf(output, "confirmed id=%d\n", id)
		return err
	default:
		return fmt.Errorf("неизвестная запись или число полей")
	}
	return nil
}

func (state *scene) nearest() uint32 {
	if state.self == nil {
		return 0
	}
	var bestID uint32
	var bestDistance float64
	for id, known := range state.objects {
		if known.kind == "item" {
			continue
		}
		dx := float64(state.self.x) - float64(known.x)
		dy := float64(state.self.y) - float64(known.y)
		dz := float64(state.self.z) - float64(known.z)
		distance := dx*dx + dy*dy + dz*dz
		if bestID == 0 || distance < bestDistance || (distance == bestDistance && id < bestID) {
			bestID, bestDistance = id, distance
		}
	}
	return bestID
}

func parseID(field string) (uint32, error) {
	id, err := strconv.ParseUint(field, 10, 32)
	if err != nil || id == 0 {
		return 0, fmt.Errorf("ожидается ненулевой идентификатор объекта")
	}
	return uint32(id), nil
}

func parsePosition(fields []string) (position, error) {
	var coordinates [3]int32
	for i, field := range fields {
		value, err := strconv.ParseInt(field, 10, 32)
		if err != nil {
			return position{}, fmt.Errorf("некорректная координата")
		}
		coordinates[i] = int32(value)
	}
	return position{coordinates[0], coordinates[1], coordinates[2]}, nil
}
