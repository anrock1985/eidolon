//! Назначения движения и выбор ведущего по наблюдаемым позициям текущей сессии.
use super::Actor;
use crate::world::{distance_squared, Position};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

pub const STATION_RADIUS: u32 = 80;
pub const SLOT_RADIUS: u32 = 48;
pub const DEFAULT_RADIUS: u32 = 180;
pub const DEFAULT_RECOVERY: u8 = 2;
pub const RING_RADIUS: i32 = 180;
pub const LINE_STEP: i32 = 120;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum March {
    Gather,
    Follow,
    Ring,
    Line,
}

impl March {
    pub(super) fn assignment(self, rank: usize, leader: Actor) -> Option<Formation> {
        if matches!(self, Self::Ring | Self::Line) && rank >= 8 {
            return None;
        }
        Some(Formation {
            leaders: vec![leader],
            regroup: self == Self::Gather,
            offset: self.offset(rank),
            ..Default::default()
        })
    }

    // Направление взгляда не гарантировано. Места фиксированы относительно осей карты.
    fn offset(self, rank: usize) -> Option<[i32; 2]> {
        let diagonal = (f64::from(RING_RADIUS) * std::f64::consts::FRAC_1_SQRT_2).round() as i32;
        match self {
            Self::Gather | Self::Follow => None,
            Self::Ring => Some(
                [
                    [RING_RADIUS, 0],
                    [-RING_RADIUS, 0],
                    [0, RING_RADIUS],
                    [0, -RING_RADIUS],
                    [diagonal, diagonal],
                    [-diagonal, -diagonal],
                    [diagonal, -diagonal],
                    [-diagonal, diagonal],
                ][rank],
            ),
            Self::Line => {
                let stride = LINE_STEP * (1 + rank as i32 / 2);
                Some([
                    if rank.is_multiple_of(2) {
                        stride
                    } else {
                        -stride
                    },
                    0,
                ])
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Formation {
    pub station: Option<Position>,
    pub offset: Option<[i32; 2]>,
    pub loss_seconds: u8,
    pub recovery_seconds: Option<u8>,
    pub regroup: bool,
    pub leaders: Vec<Actor>,
    pub reserve: bool,
    pub radius: u32,
    pub ranges: BTreeMap<u32, (u32, u32)>,
}

impl Formation {
    pub fn outside_station(&self, from: Position) -> bool {
        self.station.is_some_and(|point| {
            distance_squared(from, point) > 600 * 600 || point[2].abs_diff(from[2]) > 120
        })
    }

    pub fn assigned(&self) -> bool {
        self.station.is_some() || !self.leaders.is_empty()
    }

    pub fn clear_targets(&mut self) {
        self.station = None;
        self.offset = None;
        self.leaders.clear();
        self.ranges.clear();
        self.regroup = false;
    }

    pub fn band(&self, id: u32) -> (u32, u32) {
        self.ranges.get(&id).copied().unwrap_or((0, self.radius()))
    }

    pub fn radius(&self) -> u32 {
        if self.radius == 0 {
            DEFAULT_RADIUS
        } else {
            self.radius
        }
    }
}

#[derive(Default)]
pub struct Tracking {
    pub positions: BTreeMap<u32, Position>,
    active: Option<Actor>,
    lost: Option<Instant>,
    restored: Option<(Actor, Instant)>,
}

impl Tracking {
    pub fn reset_priority(&mut self) {
        self.active = None;
        self.lost = None;
        self.restored = None;
    }

    pub fn goals(&mut self, plan: &Formation, now: Instant) -> Option<Vec<Position>> {
        if !plan.reserve || plan.station.is_some() || plan.offset.is_some() {
            self.reset_priority();
        }
        if let Some(point) = plan.station {
            return Some(vec![point]);
        }
        if let Some([dx, dy]) = plan.offset {
            let [leader] = plan.leaders.as_slice() else {
                return None;
            };
            let &[x, y, z] = self.positions.get(&leader.id)?;
            return Some(vec![[x.checked_add(dx)?, y.checked_add(dy)?, z]]);
        }
        if !plan.reserve {
            return plan
                .leaders
                .iter()
                .map(|a| self.positions.get(&a.id).copied())
                .collect();
        }
        if let Some(old) = self.active {
            if !plan.leaders.contains(&old) {
                self.active = None;
                self.restored = None;
                self.lost = None;
            } else if !self.positions.contains_key(&old.id) {
                self.restored = None;
                let lost = *self.lost.get_or_insert(now);
                if now.saturating_duration_since(lost)
                    < Duration::from_secs(plan.loss_seconds.into())
                {
                    return None;
                }
            } else {
                self.lost = None;
            }
        }
        let first = *plan
            .leaders
            .iter()
            .find(|a| self.positions.contains_key(&a.id))?;
        let mut chosen = first;
        if let Some(old) = self
            .active
            .filter(|a| plan.leaders.contains(a) && self.positions.contains_key(&a.id))
        {
            if old != first {
                let (candidate, at) = self.restored.get_or_insert((first, now));
                if *candidate != first {
                    *candidate = first;
                    *at = now;
                }
                if now.saturating_duration_since(*at)
                    < Duration::from_secs(plan.recovery_seconds.unwrap_or(DEFAULT_RECOVERY).into())
                {
                    chosen = old;
                }
            }
        }
        if chosen == first {
            self.restored = None;
        }
        self.lost = None;
        self.active = Some(chosen);
        Some(vec![self.positions[&chosen.id]])
    }

    pub fn bands(&self, plan: &Formation) -> Vec<(u32, u32)> {
        if plan.station.is_some() {
            vec![(0, STATION_RADIUS)]
        } else if plan.offset.is_some() {
            vec![(0, SLOT_RADIUS)]
        } else {
            plan.leaders
                .iter()
                .filter(|a| !plan.reserve || Some(**a) == self.active)
                .map(|a| plan.band(a.id))
                .collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn leader(id: u32) -> Actor {
        Actor {
            id,
            kind: 1,
            incarnation: 7,
        }
    }

    #[test]
    fn reserve_waits_without_moving_and_recovery_must_be_continuous() {
        let mut planner = Tracking::default();
        let plan = Formation {
            leaders: vec![leader(2), leader(3)],
            reserve: true,
            loss_seconds: 2,
            recovery_seconds: Some(5),
            ..Default::default()
        };
        let start = Instant::now();
        let time = |seconds| start + Duration::from_secs(seconds);
        planner.positions.insert(2, [100, 0, 0]);
        planner.positions.insert(3, [300, 0, 0]);
        assert_eq!(planner.goals(&plan, start), Some(vec![[100, 0, 0]]));
        planner.positions.remove(&2);
        assert!(planner.goals(&plan, time(1)).is_none());
        assert!(planner.goals(&plan, time(2)).is_none());
        assert_eq!(planner.goals(&plan, time(3)), Some(vec![[300, 0, 0]]));
        planner.positions.insert(2, [100, 0, 0]);
        assert_eq!(planner.goals(&plan, time(4)), Some(vec![[300, 0, 0]]));
        planner.positions.remove(&2);
        planner.goals(&plan, time(6));
        planner.positions.insert(2, [100, 0, 0]);
        assert_eq!(planner.goals(&plan, time(9)), Some(vec![[300, 0, 0]]));
        assert_eq!(planner.goals(&plan, time(14)), Some(vec![[100, 0, 0]]));
    }

    #[test]
    fn fixed_slot_follows_visible_leader_without_wrapping_coordinates() {
        let mut planner = Tracking::default();
        let plan = Formation {
            leaders: vec![leader(2)],
            offset: Some([120, 0]),
            ..Default::default()
        };
        let now = Instant::now();
        assert!(planner.goals(&plan, now).is_none());
        planner.positions.insert(2, [300, 100, -40]);
        assert_eq!(planner.goals(&plan, now), Some(vec![[420, 100, -40]]));
        planner.positions.insert(2, [i32::MAX, 100, -40]);
        assert!(planner.goals(&plan, now).is_none());
    }

    #[test]
    fn layout_rejects_missing_slots_and_uses_its_own_tolerance() {
        let tracking = Tracking::default();
        for mode in [March::Line, March::Ring] {
            let places: std::collections::BTreeSet<_> = (0..8)
                .map(|rank| {
                    let plan = mode.assignment(rank, leader(1)).unwrap();
                    assert_eq!(tracking.bands(&plan), [(0, 48)]);
                    plan.offset.unwrap()
                })
                .collect();
            assert_eq!(places.len(), 8);
            assert!(mode.assignment(8, leader(1)).is_none());
        }
    }
}
