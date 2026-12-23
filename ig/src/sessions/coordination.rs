//! Поручения адресуются профилям из подтверждённого состава. Чужие права не наследуются.
use super::movement::Formation;
use super::team::{same_roster, Resource, Selection};
use super::{Actor, Heartbeat, Party, Registry};
use crate::world::Position;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

#[derive(Clone, Copy)]
pub enum Task {
    Assist,
    Heal(u8),
    Mana(u8),
}

impl Task {
    fn resource(self) -> Option<Resource> {
        match self {
            Self::Assist => None,
            Self::Heal(percent) => Some(Resource::HpBelow(percent)),
            Self::Mana(percent) => Some(Resource::MpBelow(percent)),
        }
    }

    pub fn label(self) -> String {
        match self {
            Self::Assist => "Цель основного ассиста или резерва".into(),
            Self::Heal(limit) => format!("Лечение · HP < {limit}%"),
            Self::Mana(limit) => format!("Восстановление · MP < {limit}%"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Assignment {
    pub executor: i64,
    pub source: Option<i64>,
    pub target: Actor,
}

pub type Roster = Vec<(i64, Heartbeat)>;
pub type Stations = Vec<(i64, Heartbeat, Position)>;

pub(super) fn compatible(a: &Heartbeat, b: &Heartbeat) -> bool {
    let (
        Party::Active {
            members: first,
            leader: x,
            ..
        },
        Party::Active {
            members: second,
            leader: y,
            ..
        },
    ) = (&a.party, &b.party)
    else {
        return false;
    };
    (*x == 0 || *y == 0 || x == y)
        && first
            .iter()
            .map(|m| (m.id, &m.name))
            .eq(second.iter().map(|m| (m.id, &m.name)))
}

impl Registry {
    pub fn hold_positions(&self, stations: &Stations, now: Instant) -> bool {
        let Some((id, old, _)) = stations.first() else {
            return false;
        };
        let current = if stations.len() == 1 {
            let Some(sample) = self.0.get(id).and_then(|entry| entry.snapshot(now).1) else {
                return false;
            };
            if !same_roster(old, &sample) {
                return false;
            }
            vec![(*id, sample)]
        } else {
            let before = stations.iter().map(|(id, h, _)| (*id, h.clone())).collect();
            let Some(members) = self.current_members(&before, now) else {
                return false;
            };
            members
        };
        // Сначала проверяем весь список в порядке ID. Ни один участник не стартует отдельно.
        let mut assignments = Vec::new();
        for (profile, sample) in current {
            let watch = &self.0[&profile].watch;
            if sample.dead || watch.context_busy() {
                return false;
            }
            let team = watch.team.lock().unwrap();
            let Some(point) = team.position else {
                return false;
            };
            if !watch.can_act()
                || team.active()
                || !team.movement
                || team.generation != Some(sample.generation)
                || !stations
                    .iter()
                    .any(|(id, _, original)| *id == profile && *original == point)
            {
                return false;
            }
            assignments.push((team, point));
        }
        for (mut team, point) in assignments {
            team.formation.station = Some(point);
        }
        true
    }

    pub fn stop_following(
        &self,
        id: i64,
        before: &Heartbeat,
        plan: &Formation,
        now: Instant,
    ) -> bool {
        let Some(entry) = self.0.get(&id) else {
            return false;
        };
        if !plan.assigned()
            || !entry
                .snapshot(now)
                .1
                .is_some_and(|h| same_roster(before, &h))
        {
            return false;
        }
        let mut team = entry.watch.team.lock().unwrap();
        if team.generation != Some(before.generation) || team.formation != *plan {
            return false;
        }
        team.formation.clear_targets();
        true
    }

    fn current_members(&self, before: &Roster, now: Instant) -> Option<Roster> {
        let mut current = Vec::new();
        let mut leader = 0;
        let world = &self.0.get(&before.first()?.0)?.profile.world;
        for (profile, prior) in before {
            let entry = self.0.get(profile)?;
            let sample = entry.snapshot(now).1?;
            let Party::Active {
                leader: observed, ..
            } = &sample.party
            else {
                return None;
            };
            if entry.profile.world != *world
                || !same_roster(prior, &sample)
                || !compatible(&before[0].1, &sample)
                || (leader != 0 && *observed != 0 && leader != *observed)
            {
                return None;
            }
            leader = leader.max(*observed);
            current.push((*profile, sample));
        }
        current.sort_by_key(|(id, _)| *id);
        if current.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return None;
        }
        Some(current)
    }

    pub fn readiness(&self, before: &Roster, now: Instant) -> Result<String, String> {
        let current = self
            .current_members(before, now)
            .ok_or("ERR-IG-022: состав или лидер изменились. Сверьте группу.")?;
        let Party::Active {
            members,
            distribution,
            ..
        } = &current[0].1.party
        else {
            return Err("ERR-IG-022: нет подтверждённой группы.".into());
        };
        let mut ready = 0;
        let mut lines = Vec::new();
        let mut same_distribution = true;
        for member in members {
            let state = if let Some((id, sample)) = current.iter().find(|(_, h)| h.own == member.id)
            {
                let watch = &self.0[id].watch;
                same_distribution &= matches!(sample.party, Party::Active { distribution: d, .. } if d == *distribution);
                if sample.dead {
                    "погиб"
                } else if watch.paused.load(Ordering::Acquire) {
                    "пауза"
                } else if !watch.can_act()
                    || watch.context_busy()
                    || watch.team.lock().unwrap().active()
                {
                    "занят"
                } else {
                    ready += 1;
                    "готов"
                }
            } else {
                "нет подтверждения своей сессии"
            };
            lines.push(format!("{} — {state}", member.name));
        }
        let loot = if same_distribution {
            distribution.to_string()
        } else {
            "окна расходятся".into()
        };
        Ok(format!(
            "Готовы к команде · {ready} из {}\nРежим добычи · {loot}\n\n{}",
            members.len(),
            lines.join("\n")
        ))
    }

    pub fn assignment(&self, before: &Roster, task: Task, now: Instant) -> Option<Assignment> {
        let mut current = self.current_members(before, now)?;
        // Снимок приоритета берём один раз. Не захватываем два мьютекса в сравнении.
        current.sort_by_cached_key(|(id, _)| {
            let team = self.0[id].watch.team.lock().unwrap();
            (team.roles.contains("backup"), *id)
        });
        let mut sources = Vec::new();
        for (id, h) in &current {
            let watch = &self.0[id].watch;
            if h.dead || !watch.can_act() || watch.context_busy() {
                continue;
            }
            let team = watch.team.lock().unwrap();
            if team.generation != Some(h.generation) || team.active() {
                continue;
            }
            let role = match task {
                Task::Assist => "assist",
                Task::Heal(_) => "heal",
                Task::Mana(_) => "mana",
            };
            if !team.roles.contains(role) {
                continue;
            }
            if let Some(resource) = task.resource() {
                let Some(target) = resource.recipient(h) else {
                    continue;
                };
                if team.target == target {
                    continue;
                }
                if let Some(actor) = team.visible.get(&target).filter(|a| a.kind == 1) {
                    return Some(Assignment {
                        executor: *id,
                        source: None,
                        target: *actor,
                    });
                }
            } else if let Some(actor) = team.visible.get(&team.target) {
                // Автоматический выбор не направляем на участника этой же группы.
                if matches!(&h.party, Party::Active { members, .. } if members.iter().all(|m| m.id != actor.id))
                {
                    sources.push((*id, actor.id, actor.kind));
                }
            }
        }
        for (source, target, kind) in sources {
            for (id, sample) in &current {
                let watch = &self.0[id].watch;
                if *id == source || sample.dead || !watch.can_act() || watch.context_busy() {
                    continue;
                }
                let team = watch.team.lock().unwrap();
                if team.generation != Some(sample.generation)
                    || !team.roles.contains("damage")
                    || team.active()
                    || team.target == target
                {
                    continue;
                }
                if let Some(actor) = team.visible.get(&target).filter(|a| a.kind == kind) {
                    return Some(Assignment {
                        executor: *id,
                        source: Some(source),
                        target: *actor,
                    });
                }
            }
        }
        None
    }

    pub fn request_assignment(
        &self,
        before: &Roster,
        task: Task,
        shown: Assignment,
        now: Instant,
    ) -> bool {
        if self.assignment(before, task, now) != Some(shown) {
            return false;
        }
        let Some((_, actor)) = before.iter().find(|(id, _)| *id == shown.executor) else {
            return false;
        };
        let source = shown.source.and_then(|id| {
            let (_, sample) = before.iter().find(|(profile, _)| *profile == id)?;
            Some((Arc::downgrade(&self.0[&id].watch), sample.clone()))
        });
        self.0[&shown.executor].watch.select_once(Selection {
            actor: shown.target,
            source,
            requested: now,
            before: actor.clone(),
            resource: task.resource(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::Profile;
    use crate::sessions::movement::March;
    use crate::sessions::{GameAction, Member, Vitals};
    use std::time::Duration;

    fn group() -> (Registry, Roster, Instant) {
        let now = Instant::now();
        let mut registry = Registry::default();
        let mut roster = Vec::new();
        let party = Party::Active {
            leader: 1,
            distribution: 0,
            members: (1..=4)
                .map(|id| Member {
                    id,
                    name: format!("P{id}"),
                    level: 10,
                    class_id: None,
                    dead: Some(false),
                    vitals: Vitals {
                        hp: [if id == 3 { 30 } else { 100 }, 100],
                        mp: [5, 100],
                        ..Default::default()
                    },
                })
                .collect(),
        };
        for id in 1..=3u32 {
            let profile = Profile {
                id: id.into(),
                account: id.into(),
                world: "LS".into(),
                character: format!("P{id}"),
                version: 1,
                key: format!("key{id}"),
            };
            let watch = registry.reserve(&profile, Default::default()).unwrap();
            let h = Heartbeat {
                at: now,
                pid: id,
                session: 1,
                generation: 3,
                own: id,
                dead: false,
                class_id: None,
                vitals: Default::default(),
                party: party.clone(),
            };
            watch.report(h.clone());
            roster.push((profile.id, h));
            let mut team = watch.team.lock().unwrap();
            team.generation = Some(3);
            team.roles.extend(["heal", "mana", "assist", "damage"]);
            for object in [1, 2, 3, 4, 99] {
                if object != id {
                    team.visible.insert(
                        object,
                        Actor {
                            id: object,
                            incarnation: id,
                            kind: if object == 99 { 2 } else { 1 },
                        },
                    );
                }
            }
            team.movement = true;
        }
        (registry, roster, now)
    }

    #[test]
    fn backup_is_considered_last_and_a_changed_priority_cancels_the_choice() {
        let (registry, roster, now) = group();
        let primary = &registry.0[&2].watch;
        let backup = &registry.0[&1].watch;
        backup.team.lock().unwrap().roles.insert("backup");
        let task = Task::Heal(60);
        let first = registry.assignment(&roster, task, now).unwrap();
        assert_eq!(first.executor, 2);
        primary.paused.store(true, Ordering::Release);
        assert!(!registry.request_assignment(&roster, task, first, now));
        let next = registry.assignment(&roster, task, now).unwrap();
        assert_eq!(next.executor, 1);
        primary.paused.store(false, Ordering::Release);
        assert!(!registry.request_assignment(&roster, task, next, now));
        primary.team.lock().unwrap().target = 99;
        backup.team.lock().unwrap().target = 99;
        let assist = registry.assignment(&roster, Task::Assist, now).unwrap();
        assert_eq!((assist.source, assist.executor), (Some(2), 3));
    }

    #[test]
    fn support_threshold_is_strict_and_replacement_needs_a_new_choice() {
        let (registry, roster, now) = group();
        assert!(registry.assignment(&roster, Task::Heal(30), now).is_none());
        let task = Task::Heal(60);
        let shown = registry.assignment(&roster, task, now).unwrap();
        assert_eq!((shown.executor, shown.target.id), (1, 3));
        registry.0[&1].watch.paused.store(true, Ordering::Release);
        assert!(!registry.request_assignment(&roster, task, shown, now));
        let next = registry.assignment(&roster, task, now).unwrap();
        assert_eq!(next.executor, 2);
        assert!(registry.request_assignment(&roster, task, next, now));
        assert!(!registry.request_assignment(&roster, task, next, now));
        assert!(registry.0[&3].watch.team.lock().unwrap().pending.is_none());
        assert!(Task::Mana(60).label().contains("MP"));
        assert!(registry.assignment(&roster, Task::Mana(60), now).is_some());
    }

    #[test]
    fn assist_uses_local_incarnation_and_rejects_allied_or_changed_target() {
        let (registry, roster, now) = group();
        let source = &registry.0[&1].watch;
        source.team.lock().unwrap().target = 3;
        assert!(registry.assignment(&roster, Task::Assist, now).is_none());
        source.team.lock().unwrap().target = 99;
        let shown = registry.assignment(&roster, Task::Assist, now).unwrap();
        assert_eq!(
            (shown.source, shown.executor, shown.target.incarnation),
            (Some(1), 2, 2)
        );
        source.team.lock().unwrap().target = 0;
        assert!(!registry.request_assignment(&roster, Task::Assist, shown, now));
        source.team.lock().unwrap().target = 99;
        assert!(registry.request_assignment(&roster, Task::Assist, shown, now));
        let pending = registry.0[&2]
            .watch
            .team
            .lock()
            .unwrap()
            .pending
            .take()
            .unwrap();
        source.team.lock().unwrap().target = 3;
        assert!(!pending.valid(&roster[1].1, now));
    }

    #[test]
    fn readiness_counts_guests_separately_and_expires() {
        let (registry, roster, now) = group();
        let report = registry.readiness(&roster, now).unwrap();
        assert!(report.contains("3 из 4"));
        assert!(report.contains("P4 — нет подтверждения"));
        registry.0[&2].watch.paused.store(true, Ordering::Release);
        assert!(registry.readiness(&roster, now).unwrap().contains("2 из 4"));
        assert!(registry
            .readiness(&roster, now + Duration::from_secs(3))
            .is_err());
        let mut changed = roster[2].1.clone();
        if let Party::Active { leader, .. } = &mut changed.party {
            *leader = 2;
        }
        registry.0[&3].watch.report(changed);
        assert!(registry.readiness(&roster, now).is_err());
    }

    #[test]
    fn ongoing_group_follow_preserves_each_radius_and_rejects_partial_start() {
        let (registry, roster, now) = group();
        let members = roster[1..]
            .iter()
            .map(|(id, h)| {
                let mut team = registry.0[id].watch.team.lock().unwrap();
                team.formation.radius = h.own * 80;
                (*id, h.clone(), team.visible[&1])
            })
            .collect::<Vec<_>>();
        let assign = || registry.assign_followers(1, &roster[0].1, &members, now, March::Follow);
        registry.0[&3].watch.paused.store(true, Ordering::Release);
        assert!(assign().is_err());
        assert!(!registry.0[&2].watch.team.lock().unwrap().active());
        registry.0[&3].watch.paused.store(false, Ordering::Release);
        assign().unwrap();
        for (id, _, actor) in members {
            let team = registry.0[&id].watch.team.lock().unwrap();
            assert!(!team.formation.regroup);
            assert_eq!(team.formation.radius, id as u32 * 80);
            assert_eq!(team.formation.leaders, [actor]);
        }
    }

    #[test]
    fn line_and_ring_follow_stable_profile_order_and_hold_rechecks_position() {
        let (registry, roster, now) = group();
        let watch = &registry.0[&2].watch;
        watch.team.lock().unwrap().position = Some([40, 50, 60]);
        assert!(!registry.hold_positions(&vec![(2, roster[1].1.clone(), [0; 3])], now));
        assert!(registry.hold_positions(&vec![(2, roster[1].1.clone(), [40, 50, 60])], now));
        let station = watch.team.lock().unwrap().formation.clone();
        assert!(station.assigned());
        assert!(registry.stop_following(2, &roster[1].1, &station, now));
        let members = roster[1..]
            .iter()
            .rev()
            .map(|(id, h)| {
                (
                    *id,
                    h.clone(),
                    registry.0[id].watch.team.lock().unwrap().visible[&1],
                )
            })
            .collect::<Vec<_>>();
        for (mode, distance) in [(March::Ring, 180), (March::Line, 120)] {
            registry
                .assign_followers(1, &roster[0].1, &members, now, mode)
                .unwrap();
            for (id, h, _) in &members {
                let formation = registry.0[id].watch.team.lock().unwrap().formation.clone();
                assert_eq!(
                    formation.offset,
                    Some([if *id == 2 { distance } else { -distance }, 0])
                );
                assert!(registry.stop_following(*id, h, &formation, now));
            }
        }
    }

    #[test]
    fn group_hold_does_not_start_on_partial_or_duplicate_assignments() {
        let (registry, roster, now) = group();
        let mut stations: Stations = roster
            .iter()
            .map(|(id, h)| {
                let point = [h.own as i32, 0, 0];
                registry.0[id].watch.team.lock().unwrap().position = Some(point);
                (*id, h.clone(), point)
            })
            .collect();
        stations.push(stations[0].clone());
        assert!(!registry.hold_positions(&stations, now));
        stations.pop();
        registry.0[&3].watch.paused.store(true, Ordering::Release);
        assert!(!registry.hold_positions(&stations, now));
        assert!(!registry.0[&1].watch.team.lock().unwrap().active());
        registry.0[&3].watch.paused.store(false, Ordering::Release);
        assert!(registry.hold_positions(&stations, now));
        for (id, _, point) in stations {
            assert_eq!(
                registry.0[&id].watch.team.lock().unwrap().formation.station,
                Some(point)
            );
        }
    }

    #[test]
    fn unknown_anchor_leader_does_not_hide_conflicting_follower_reports() {
        let (registry, mut roster, now) = group();
        for (profile, h) in &mut roster {
            if let Party::Active { leader, .. } = &mut h.party {
                *leader = if *profile == 1 { 0 } else { h.own };
            }
            registry.0[profile].watch.report(h.clone());
        }
        let followers = roster[1..]
            .iter()
            .map(|(profile, sample)| {
                let team = registry.0[profile].watch.team.lock().unwrap();
                (*profile, sample.clone(), team.visible[&1])
            })
            .collect::<Vec<_>>();
        assert!(registry
            .assign_followers(1, &roster[0].1, &followers, now, March::Follow)
            .is_err());
        assert!(registry.readiness(&roster, now).is_err());
        assert!(registry
            .0
            .values()
            .all(|entry| !entry.watch.team.lock().unwrap().active()));
    }

    #[test]
    fn stopping_followers_preserves_new_assignments_and_radius() {
        let (registry, roster, now) = group();
        let watch = &registry.0[&2].watch;
        let mut team = watch.team.lock().unwrap();
        team.formation = Formation {
            leaders: vec![team.visible[&1]],
            radius: 300,
            ..Default::default()
        };
        let shown = team.formation.clone();
        team.formation.leaders = vec![team.visible[&3]];
        let updated = team.formation.clone();
        drop(team);
        assert!(!registry.stop_following(2, &roster[1].1, &shown, now));
        watch.paused.store(true, Ordering::Release);
        assert!(registry.stop_following(2, &roster[1].1, &updated, now));
        let stopped = watch.team.lock().unwrap();
        assert!(!stopped.active());
        assert_eq!(stopped.formation.radius, 300);
    }

    #[test]
    fn different_party_does_not_confirm_expel_and_timeout_requests_refresh() {
        let (registry, roster, _) = group();
        let watch = &registry.0[&1].watch;
        let mut current = roster[0].1.clone();
        let action = GameAction::Expel(3, "P3".into());
        assert!(watch.request_context(current.clone(), action.clone()));
        current.at = Instant::now();
        let sent = current.at;
        assert_eq!(watch.context_tick(&current, sent), Some(action));
        if let Party::Active { members, .. } = &mut current.party {
            members.retain(|m| m.id != 3);
            members[1].name = "Another".into();
        }
        current.at += Duration::from_secs(1);
        assert!(watch.context_tick(&current, current.at).is_none());
        assert!(watch.context_busy());
        assert!(watch
            .context_tick(&current, sent + Duration::from_secs(15))
            .is_none());
        assert!(!watch.context_busy());
        assert!(watch.refresh_party.load(Ordering::Acquire));
        assert!(watch.action.lock().unwrap().contains("ERR-IG-025"));
    }
}
