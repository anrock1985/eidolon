package oog

import (
	"context"
	"fmt"
	"math"
	"net"
	"strings"
	"time"

	"example.com/lineage2/ig/interlude"
)

type Profile struct {
	LoginAddress string
	ServerID     byte
	Revision     uint32
	Timeout      time.Duration
}

type Scenario struct {
	Name     string
	Template interlude.CharacterTemplate
	Step     [3]int32
}

type Event struct {
	Stage      string    `json:"stage"`
	At         time.Time `json:"at"`
	Position   *[3]int32 `json:"position,omitempty"`
	ObjectID   uint32    `json:"object_id,omitempty"`
	ObjectKind string    `json:"object_kind,omitempty"`
	Target     uint32    `json:"target,omitempty"`
}

type worldObject struct {
	kind        string
	coordinates [3]int32
}

type session struct {
	wire     gameWire
	emit     func(Event)
	selfID   uint32
	position [3]int32
	objects  map[uint32]worldObject
}

func Run(ctx context.Context, profile Profile, account, password string, scenario Scenario, emit func(Event)) error {
	if _, _, err := net.SplitHostPort(profile.LoginAddress); err != nil || profile.ServerID == 0 || profile.Revision == 0 ||
		profile.Timeout <= 0 || !validCredentials(account, 14) || !validCredentials(password, 16) ||
		scenario.Name == "" || scenario.Step == ([3]int32{}) || scenario.Template.Sex > 1 {
		return fmt.Errorf("ERR-OOG-001: проверьте профиль, реквизиты, параметры персонажа и ненулевой шаг")
	}
	creation, err := interlude.CreateCharacterFrame(scenario.Name, scenario.Template)
	if err != nil {
		return fmt.Errorf("ERR-OOG-001: %w", err)
	}
	stage := "login"
	notify := func(event Event) {
		event.At = time.Now().UTC()
		if emit != nil {
			emit(event)
		}
	}
	advance := func(next string) {
		stage = next
		notify(Event{Stage: stage})
	}
	advance(stage)
	ticket, err := login(ctx, profile, account, password)
	if err != nil {
		return fmt.Errorf("ERR-OOG-002: %s: %w", stage, err)
	}
	advance("game")
	connection, err := dial(ctx, ticket.gameAddress, profile.Timeout)
	if err != nil {
		return fmt.Errorf("ERR-OOG-003: %s: %w", stage, err)
	}
	defer connection.Close()
	cancel := context.AfterFunc(ctx, func() { connection.Close() })
	defer cancel()
	current := session{wire: gameWire{stream: connection}, emit: notify, objects: make(map[uint32]worldObject)}
	run := func() error {
		if err := current.startGame(profile.Revision, account, ticket); err != nil {
			return err
		}
		advance("create")
		if err := current.create(creation[2:], scenario.Name); err != nil {
			return err
		}
		advance("enter_world")
		if err := current.enter(); err != nil {
			return err
		}
		advance("move")
		if err := current.step(scenario.Step); err != nil {
			return err
		}
		advance("select_target")
		return current.target()
	}
	if err := run(); err != nil {
		return fmt.Errorf("ERR-OOG-003: %s: %w", stage, err)
	}
	advance("complete")
	return nil
}

func validCredentials(value string, limit int) bool {
	if len(value) == 0 || len(value) > limit {
		return false
	}
	for _, character := range value {
		if character < 33 || character > 126 {
			return false
		}
	}
	return true
}

func (s *session) startGame(revision uint32, account string, ticket loginResult) error {
	if err := s.wire.write(interlude.ProtocolVersionFrame(revision)[2:]); err != nil {
		return err
	}
	version, err := s.wire.read()
	if err != nil {
		return err
	}
	if len(version) < 10 || version[0] != 0 || version[1] != 1 {
		return fmt.Errorf("сервер не подтвердил ревизию %d", revision)
	}
	s.wire.enable(version[2:10])
	auth := appendWords(appendWide([]byte{0x08}, account),
		ticket.playKeys[1], ticket.playKeys[0], ticket.loginKeys[0], ticket.loginKeys[1])
	if err := s.wire.write(auth); err != nil {
		return err
	}
	return nil
}

func (s *session) create(command []byte, name string) error {
	body, err := s.until(0x13)
	if err != nil {
		return err
	}
	before, err := characters(body)
	if err != nil {
		return err
	}
	for _, existing := range before {
		if strings.EqualFold(existing.name, name) {
			return fmt.Errorf("персонаж с указанным именем уже есть на аккаунте")
		}
	}
	if err := s.wire.write(command); err != nil {
		return err
	}
	if _, err := s.until(0x19); err != nil {
		return err
	}
	body, err = s.until(0x13)
	if err != nil {
		return err
	}
	after, err := characters(body)
	if err != nil {
		return err
	}
	for slot, created := range after {
		if strings.EqualFold(created.name, name) && created.id != 0 {
			s.selfID = created.id
			return s.wire.write(interlude.SelectCharacterFrame(uint32(slot))[2:])
		}
	}
	return fmt.Errorf("сервер подтвердил создание, но персонаж не появился в списке")
}

func (s *session) enter() error {
	selected, err := s.until(0x15)
	if err != nil {
		return err
	}
	_, fields, err := wideString(selected[1:])
	if err != nil || len(fields) < 4 || le.Uint32(fields) != s.selfID {
		return fmt.Errorf("сервер не подтвердил выбор созданного персонажа")
	}
	if err := s.wire.write(interlude.EnterWorldFrame()[2:]); err != nil {
		return err
	}
	info, err := s.until(0x04)
	if err != nil {
		return err
	}
	if len(info) < 21 || le.Uint32(info[17:]) != s.selfID {
		return fmt.Errorf("сервер не подтвердил вход созданного персонажа")
	}
	return nil
}

func (s *session) step(offset [3]int32) error {
	var next [3]int32
	for i, coordinate := range s.position {
		target := int64(coordinate) + int64(offset[i])
		if target < math.MinInt32 || target > math.MaxInt32 {
			return fmt.Errorf("точка шага вне диапазона координат")
		}
		next[i] = int32(target)
	}
	move := interlude.MoveFrame(next, s.position)
	// В профиле aCis исходящий пакет несёт дополнительный тип движения.
	if err := s.wire.write(appendWords(move[2:], 1)); err != nil {
		return err
	}
	for {
		body, err := s.receive()
		if err != nil {
			return err
		}
		switch body[0] {
		case 0x47, 0x61:
			if len(body) >= 17 && le.Uint32(body[1:]) == s.selfID && s.position == next {
				return nil
			}
		case 0x04:
			if len(body) >= 21 && le.Uint32(body[17:]) == s.selfID && s.position == next {
				return nil
			}
		}
	}
}

func (s *session) target() error {
	var nearest uint32
	var best float64
	for id, object := range s.objects {
		if object.kind == "item" || id == s.selfID {
			continue
		}
		var distance float64
		for i, axis := range s.position {
			difference := float64(axis) - float64(object.coordinates[i])
			distance += difference * difference
		}
		if nearest == 0 || distance < best || (distance == best && id < nearest) {
			nearest, best = id, distance
		}
	}
	frame, err := interlude.SelectTargetFrame(nearest, s.position)
	if err != nil {
		return err
	}
	if err := s.wire.write(frame[2:]); err != nil {
		return err
	}
	for {
		body, err := s.receive()
		if err != nil {
			return err
		}
		if body[0] == 0xa6 && len(body) >= 7 && le.Uint32(body[1:]) == nearest {
			s.emit(Event{Stage: "target_confirmed", Target: nearest})
			return nil
		}
		if body[0] == 0x12 && len(body) >= 5 && le.Uint32(body[1:]) == nearest {
			return fmt.Errorf("выбранная цель исчезла до подтверждения")
		}
	}
}

func (s *session) until(want byte) ([]byte, error) {
	for {
		body, err := s.receive()
		if err != nil {
			return nil, err
		}
		if body[0] == want {
			return body, nil
		}
	}
}

func (s *session) receive() ([]byte, error) {
	body, err := s.wire.read()
	if err != nil {
		return nil, err
	}
	switch body[0] {
	case 0x1a:
		if len(body) < 5 {
			return nil, fmt.Errorf("неполный ответ об отказе создания")
		}
		return nil, fmt.Errorf("сервер отклонил создание персонажа, причина %d", le.Uint32(body[1:]))
	case 0x25:
		return nil, fmt.Errorf("сервер отклонил игровое действие")
	}
	if err := s.observe(body); err != nil {
		return nil, err
	}
	return body, nil
}

func (s *session) observe(body []byte) error {
	var idOffset, positionOffset int
	var kind string
	switch body[0] {
	case 0x04:
		idOffset, positionOffset, kind = 17, 1, "self"
	case 0x03:
		idOffset, positionOffset, kind = 17, 1, "player"
	case 0x16:
		idOffset, positionOffset, kind = 1, 13, "npc"
	case 0x0b:
		idOffset, positionOffset, kind = 1, 9, "item"
	case 0x0c:
		idOffset, positionOffset, kind = 5, 13, "item"
	case 0x47, 0x61:
		idOffset, positionOffset = 1, 5
	case 0x12:
		if len(body) < 5 {
			return fmt.Errorf("неполное сообщение об исчезновении объекта")
		}
		id := le.Uint32(body[1:])
		delete(s.objects, id)
		if id == s.selfID {
			return fmt.Errorf("персонаж исчез из наблюдаемой сессии")
		}
		s.emit(Event{Stage: "remove", ObjectID: id})
		return nil
	default:
		return nil
	}
	if len(body) < idOffset+4 || len(body) < positionOffset+12 {
		return fmt.Errorf("неполное наблюдение 0x%02x", body[0])
	}
	id := le.Uint32(body[idOffset:])
	location := [3]int32{
		int32(le.Uint32(body[positionOffset:])),
		int32(le.Uint32(body[positionOffset+4:])),
		int32(le.Uint32(body[positionOffset+8:])),
	}
	if id == s.selfID && id != 0 {
		s.position = location
		kind = "self"
	} else {
		if kind == "self" || id == 0 {
			return fmt.Errorf("некорректный ID наблюдаемого персонажа")
		}
		if kind == "" {
			object, known := s.objects[id]
			if !known {
				return nil
			}
			kind = object.kind
		}
		s.objects[id] = worldObject{kind, location}
	}
	s.emit(Event{Stage: "observation", ObjectID: id, ObjectKind: kind, Position: &location})
	return nil
}
