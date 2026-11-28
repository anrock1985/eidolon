// Package world хранит игровое состояние одной сессии.
package world

type Event struct {
	ObjectID uint32
	HP       uint32
	HasHP    bool
	Removed  bool
}

// Target хранит только выбранную наблюдаемую цель. Одна сессия владеет одним экземпляром.
type Target struct {
	ID    uint32
	MaxHP uint32
	HP    uint32
	HasHP bool
}

// Apply сообщает о первом наблюдении низкого HP или переходе ниже порога.
// Результат — намерение сценария, а не подтверждённое действие в игре.
func (t *Target) Apply(e Event) (needsHeal bool) {
	if t.ID == 0 || e.ObjectID != t.ID {
		return false
	}
	if e.Removed {
		*t = Target{}
		return false
	}
	if !e.HasHP {
		return false
	}

	wasLow := t.HasHP && t.belowThreshold()
	t.HP, t.HasHP = e.HP, true
	return !wasLow && t.belowThreshold()
}

func (t Target) belowThreshold() bool {
	return t.MaxHP > 0 && t.HP > 0 && uint64(t.HP)*5 < uint64(t.MaxHP)*2
}
