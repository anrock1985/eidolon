package world

import "testing"

func TestTargetTransitions(t *testing.T) {
	target := Target{ID: 42, MaxHP: 1000}
	for _, tc := range []struct {
		id   uint32
		hp   uint32
		want bool
	}{
		{17, 100, false},
		{42, 400, false},
		{42, 399, true},
		{42, 300, false},
		{42, 600, false},
		{42, 200, true},
	} {
		if got := target.Apply(Event{ObjectID: tc.id, HP: tc.hp, HasHP: true}); got != tc.want {
			t.Fatalf("цель %d, HP %d: намерение %t, ожидалось %t", tc.id, tc.hp, got, tc.want)
		}
	}
	target.Apply(Event{ObjectID: 42, Removed: true})
	if target.ID != 0 || target.Apply(Event{ObjectID: 42, HP: 100, HasHP: true}) {
		t.Fatal("устаревшее обновление вернуло исчезнувшую цель")
	}
}
