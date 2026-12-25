//! Роли принадлежат профилю. Игровые назначения действуют только в текущем поколении мира.
use super::movement::{Formation, March};
use super::{Actor, Heartbeat, Party, Registry, Watch};
use crate::world::Position;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering;
use std::sync::Weak;
use std::time::{Duration, Instant};

pub const ROLES: &[(&str, &str)] = &[
    ("assist", "Основной ассист"),
    ("tank", "Танк"),
    ("damage", "Урон"),
    ("heal", "Лечение"),
    ("mana", "Восстановление MP"),
    ("buff", "Бафы"),
    ("dance", "Танцы"),
    ("song", "Песни"),
    ("spoil", "Спойл"),
    ("resurrect", "Воскрешение"),
    ("protect", "Защита"),
    ("backup", "Резерв поручений"),
];

pub fn profile_roles(saved: &str) -> BTreeSet<&'static str> {
    ROLES
        .iter()
        .filter_map(|&(key, _)| {
            saved
                .split_ascii_whitespace()
                .any(|value| value == key)
                .then_some(key)
        })
        .collect()
}

#[derive(Clone)]
pub struct Selection {
    pub actor: Actor,
    pub resource: Option<Resource>,
    pub source: Option<(Weak<Watch>, Heartbeat)>,
    pub requested: Instant,
    pub before: Heartbeat,
}

#[derive(Clone, Copy)]
pub enum Resource {
    Hp,
    Mp,
    HpBelow(u8),
    MpBelow(u8),
}

impl Resource {
    pub fn recipient(self, h: &Heartbeat) -> Option<u32> {
        let Party::Active { members, .. } = &h.party else {
            return None;
        };
        members
            .iter()
            .filter(|m| m.id != h.own && m.dead == Some(false))
            .filter_map(|m| {
                let ([remaining, max], limit) = match self {
                    Self::Hp => (m.vitals.hp, 100),
                    Self::Mp => (m.vitals.mp, 100),
                    Self::HpBelow(percent) => (m.vitals.hp, percent),
                    Self::MpBelow(percent) => (m.vitals.mp, percent),
                };
                (limit <= 100 && u64::from(remaining) * 100 < u64::from(max) * u64::from(limit))
                    .then_some((m.id, u64::from(remaining), u64::from(max)))
            })
            .min_by(|a, b| (a.1 * b.2).cmp(&(b.1 * a.2)).then_with(|| a.0.cmp(&b.0)))
            .map(|(id, ..)| id)
    }
}

impl Selection {
    pub fn valid(&self, current: &Heartbeat, now: Instant) -> bool {
        if now.saturating_duration_since(self.requested) >= Duration::from_secs(3)
            || !same_roster(&self.before, current)
            || current.dead
        {
            return false;
        }
        if self
            .resource
            .is_some_and(|r| r.recipient(current) != Some(self.actor.id))
        {
            return false;
        }
        let Some((source, old)) = &self.source else {
            return true;
        };
        let Some(source) = source.upgrade() else {
            return false;
        };
        source.can_act()
            && source.latest().is_some_and(|h| {
                same_roster(old, &h)
                    && !h.dead
                    && now.saturating_duration_since(h.at) < Duration::from_secs(3)
                    && source.team.lock().unwrap().target == self.actor.id
            })
    }
}

pub fn same_roster(before: &Heartbeat, current: &Heartbeat) -> bool {
    if !before.same_session(current) {
        return false;
    }
    match (&before.party, &current.party) {
        (
            Party::Active {
                members: a,
                leader: x,
                ..
            },
            Party::Active {
                members: b,
                leader: y,
                ..
            },
        ) => {
            x == y
                && a.iter()
                    .map(|m| (m.id, &m.name))
                    .eq(b.iter().map(|m| (m.id, &m.name)))
        }
        (Party::Solo, Party::Solo)
        | (Party::InitialUnknown, Party::InitialUnknown)
        | (Party::Unknown, Party::Unknown) => true,
        _ => false,
    }
}

/// Имя для выбора в интерфейсе. Одна дистанция относится только к текущему снимку.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Nearby {
    pub id: u32,
    pub name: String,
    pub distance: u64,
}

#[derive(Clone, Copy)]
pub(crate) struct Observation {
    pub incarnation: u32,
    pub revision: u32,
    pub position: Position,
    pub at: Instant,
}

#[derive(Default)]
pub struct Team {
    pub(crate) observed: BTreeMap<u32, Observation>,
    peers: Vec<(Weak<Watch>, u32)>,
    pub creation_result: Option<(u32, u32)>,
    pub position: Option<Position>,
    pub roles: BTreeSet<&'static str>,
    pub formation: Formation,
    pub nearby: std::sync::Arc<Vec<Nearby>>,
    pub visible: BTreeMap<u32, Actor>,
    pub target: u32,
    pub pending: Option<Selection>,
    pub generation: Option<u32>,
    pub movement: bool,
}

impl Team {
    pub fn active(&self) -> bool {
        self.pending.is_some() || self.formation.assigned()
    }

    pub fn reset(&mut self) {
        *self = Self {
            roles: std::mem::take(&mut self.roles),
            ..Self::default()
        };
    }
}

fn matching_party(a: &Heartbeat, b: &Heartbeat) -> bool {
    let (
        Party::Active {
            members: left,
            leader,
            ..
        },
        Party::Active {
            members: right,
            leader: other,
            ..
        },
    ) = (&a.party, &b.party)
    else {
        return false;
    };
    a.own != b.own
        && !a.dead
        && !b.dead
        && leader == other
        && left.iter().any(|m| m.id == a.own)
        && left.iter().any(|m| m.id == b.own)
        && left
            .iter()
            .map(|m| (m.id, &m.name))
            .eq(right.iter().map(|m| (m.id, &m.name)))
}

impl Watch {
    // Читаем только прямые наблюдения. Никогда не удерживаем два замка Team одновременно.
    pub(crate) fn witnessed_position(
        &self,
        own: u32,
        generation: u32,
        after: Instant,
        now: Instant,
    ) -> Option<Position> {
        let current = self.latest()?;
        if current.own != own || current.generation != generation {
            return None;
        }
        let peers = self.team.lock().unwrap().peers.clone();
        let mut result = None;
        for (weak, expected) in peers {
            let Some(peer) = weak.upgrade() else { continue };
            let Some(h) = peer.latest() else { continue };
            if h.generation != expected
                || !matching_party(&current, &h)
                || now.saturating_duration_since(h.at) >= Duration::from_secs(3)
                || peer.cancel.load(Ordering::Acquire)
                || peer.recovering.load(Ordering::Acquire)
                || peer.disconnected.load(Ordering::Acquire)
                || peer.paused.load(Ordering::Acquire)
            {
                continue;
            }
            let team = peer.team.lock().unwrap();
            let Some(report) = team.observed.get(&own) else {
                continue;
            };
            if team.generation != Some(expected)
                || report.at <= after
                || report.at > now
                || now.duration_since(report.at) >= Duration::from_secs(3)
            {
                continue;
            }
            if result.is_some_and(|point| point != report.position) {
                return None;
            }
            result = Some(report.position);
        }
        result
    }

    pub fn change_formation(&self, generation: u32, shown: &Formation, next: Formation) -> bool {
        let context = self.context.lock().unwrap();
        let mut team = self.team.lock().unwrap();
        if team.generation != Some(generation) || team.formation != *shown {
            return false;
        }
        // Снять назначение можно и на паузе, но из устаревшего меню его возобновлять нельзя.
        if next.assigned()
            && (context.is_some()
                || !self.can_act()
                || !team.movement
                || next
                    .leaders
                    .iter()
                    .any(|a| !shown.leaders.contains(a) && team.visible.get(&a.id) != Some(a)))
        {
            return false;
        }
        team.formation = next;
        true
    }

    pub fn reserve_segment(&self, plan: &Formation) -> bool {
        let context = self.context.lock().unwrap();
        if context.is_some() || !self.can_act() || self.team.lock().unwrap().formation != *plan {
            return false;
        }
        self.step_busy.store(true, Ordering::Release);
        true
    }

    pub fn select_once(&self, selection: Selection) -> bool {
        let context = self.context.lock().unwrap();
        if context.is_some() || !self.can_act() {
            return false;
        }
        let mut team = self.team.lock().unwrap();
        if team.pending.is_some() || team.visible.get(&selection.actor.id) != Some(&selection.actor)
        {
            return false;
        }
        team.pending = Some(selection);
        self.step_busy.store(true, Ordering::Release);
        true
    }
}

impl Registry {
    pub fn link_party_observers(&self, now: Instant) {
        let live = self
            .0
            .values()
            .filter_map(|entry| {
                let h = entry.snapshot(now).1?;
                let Party::Active { members, .. } = &h.party else {
                    return None;
                };
                members
                    .iter()
                    .any(|m| m.id == h.own && m.name.eq_ignore_ascii_case(&entry.profile.character))
                    .then_some((entry, h))
            })
            .collect::<Vec<_>>();
        for (entry, current) in &live {
            let mut team = entry.watch.team.lock().unwrap();
            team.peers.clear();
            if team.generation != Some(current.generation) || !team.formation.assigned() {
                continue;
            }
            for (peer, other) in &live {
                if entry.profile.world == peer.profile.world && matching_party(current, other) {
                    team.peers
                        .push((std::sync::Arc::downgrade(&peer.watch), other.generation));
                }
            }
        }
    }

    pub fn regroup(
        &self,
        anchor_id: i64,
        before: &Heartbeat,
        members: &[(i64, Heartbeat, Actor)],
        now: Instant,
    ) -> Result<(), String> {
        self.assign_followers(anchor_id, before, members, now, March::Gather)
    }

    pub fn assign_followers(
        &self,
        anchor_id: i64,
        before: &Heartbeat,
        members: &[(i64, Heartbeat, Actor)],
        now: Instant,
        mode: March,
    ) -> Result<(), String> {
        let changed = "ERR-IG-022: состав или видимость изменились. Сбор отменён.";
        let leader = self.0.get(&anchor_id).ok_or(changed)?;
        let anchor = leader
            .snapshot(now)
            .1
            .filter(|h| !h.dead && same_roster(before, h))
            .ok_or(changed)?;
        let Party::Active {
            leader: mut known_leader,
            ..
        } = anchor.party
        else {
            return Err(changed.into());
        };
        if members.is_empty() || anchor.own == 0 {
            return Err(changed.into());
        }
        let mut assignments = Vec::new();
        let mut distinct = BTreeSet::new();
        let mut ordered: Vec<_> = members.iter().collect();
        ordered.sort_by_key(|(id, _, _)| *id);
        for (rank, (id, prior, actor)) in ordered.into_iter().enumerate() {
            let entry = self.0.get(id).ok_or(changed)?;
            let sample = entry.snapshot(now).1.ok_or(changed)?;
            let Party::Active {
                leader: observed, ..
            } = sample.party
            else {
                return Err(changed.into());
            };
            if known_leader != 0 && observed != 0 && known_leader != observed {
                return Err(changed.into());
            }
            known_leader = known_leader.max(observed);
            if !distinct.insert(*id)
                || !same_roster(prior, &sample)
                || sample.dead
                || entry.profile.world != leader.profile.world
                || sample.own == anchor.own
                || actor.id != anchor.own
                || actor.incarnation == 0
                || actor.kind != 1
                || !super::coordination::compatible(&anchor, &sample)
                || !entry.watch.can_act()
                || entry.watch.context_busy()
            {
                return Err(changed.into());
            }
            let plan = mode.assignment(rank, *actor).ok_or(changed)?;
            if self.cyclic(&entry.profile.world, sample.own, &plan) {
                return Err("ERR-IG-022: сбор создаёт цикл следования.".into());
            }
            assignments.push((&entry.watch, sample.generation, plan));
        }
        // Панель одна. Поток каждой сессии берёт только собственную блокировку назначений.
        let mut teams = Vec::new();
        for (watch, generation, mut plan) in assignments {
            let team = watch.team.lock().unwrap();
            if team.generation != Some(generation)
                || !team.movement
                || team.active()
                || team.visible.get(&anchor.own) != plan.leaders.first()
                || !watch.can_act()
            {
                return Err("ERR-IG-022: для сбора нужны свободные боты с видимым ведущим и доступным движением.".into());
            }
            if mode != March::Gather {
                plan.radius = team.formation.radius();
                plan.reserve = team.formation.reserve;
                plan.loss_seconds = team.formation.loss_seconds;
                plan.recovery_seconds = team.formation.recovery_seconds;
            }
            teams.push((team, plan));
        }
        for (mut team, plan) in teams {
            team.formation = plan;
        }
        Ok(())
    }

    // Граф включает резервные связи и другие группы того же мира.
    pub fn cyclic(&self, world: &str, follower: u32, next: &Formation) -> bool {
        let mut graph = BTreeMap::new();
        for entry in self
            .0
            .values()
            .filter(|e| e.profile.world == world && e.result.is_none())
        {
            if let Some(id) = entry.watch.last_character_id() {
                let team = entry.watch.team.lock().unwrap();
                graph.insert(id, team.formation.leaders.clone());
            }
        }
        let mut stack = next.leaders.clone();
        let mut seen = BTreeSet::new();
        while let Some(actor) = stack.pop() {
            if actor.id == follower {
                return true;
            }
            if seen.insert(actor.id) {
                if let Some(others) = graph.get(&actor.id) {
                    stack.extend(others);
                }
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::Profile;
    use std::sync::Arc;

    fn sample(id: u32) -> Heartbeat {
        Heartbeat {
            at: Instant::now(),
            pid: id,
            session: id,
            generation: 1,
            own: id,
            dead: false,
            vitals: Default::default(),
            class_id: None,
            party: Party::Solo,
        }
    }

    fn actor(id: u32) -> Actor {
        Actor {
            id,
            incarnation: 1,
            kind: 1,
        }
    }

    #[test]
    fn transient_solo_never_confirms_departure_during_a_leader_change() {
        use crate::sessions::{GameAction, Member};
        for (command, size, confirmed) in [
            (GameAction::Leave, 3, true),
            (GameAction::Expel(2, "P2".into()), 2, true),
            (GameAction::Expel(2, "P2".into()), 3, false),
        ] {
            let watch = Watch::default();
            let mut h = sample(1);
            let party = Party::Active {
                leader: 1,
                distribution: 0,
                members: (1..=size)
                    .map(|id| Member {
                        id,
                        name: format!("P{id}"),
                        dead: Some(false),
                        vitals: Default::default(),
                        level: 1,
                        class_id: None,
                    })
                    .collect(),
            };
            h.party = party.clone();
            watch.report(h.clone());
            assert!(watch.request_context(h.clone(), command.clone()));
            h.at = Instant::now();
            assert_eq!(watch.context_tick(&h, h.at), Some(command));
            let sent = h.at;
            for (ms, state) in [(100, Party::Solo), (400, party), (1200, Party::Solo)] {
                h.at = sent + Duration::from_millis(ms);
                h.party = state;
                assert_eq!(watch.context_tick(&h, h.at), None);
                assert!(watch.context_busy());
            }
            assert_eq!(watch.context_tick(&h, h.at + Duration::from_secs(1)), None);
            assert!(watch.context_busy());
            h.at += Duration::from_secs(1);
            assert_eq!(watch.context_tick(&h, h.at), None);
            assert_eq!(watch.context_busy(), !confirmed);
        }
    }

    #[test]
    fn stale_menu_cannot_restart_a_cancelled_follow_or_override_a_new_one() {
        let watch = Watch::default();
        let shown = Formation::default();
        let mut follow = shown.clone();
        follow.leaders.push(actor(1));
        {
            let mut team = watch.team.lock().unwrap();
            team.movement = true;
            team.generation = Some(2);
            team.visible.insert(1, actor(1));
        }
        assert!(!watch.change_formation(1, &shown, follow.clone()));
        assert!(watch.change_formation(2, &shown, follow.clone()));
        assert!(!watch.change_formation(2, &shown, shown.clone()));
        watch.paused.store(true, Ordering::Release);
        assert!(watch.change_formation(2, &follow, shown.clone()));
        assert!(!watch.change_formation(2, &shown, follow.clone()));
        watch.paused.store(false, Ordering::Release);
        assert!(!watch.change_formation(2, &follow, follow.clone()));
    }

    #[test]
    fn regroup_requires_every_follower_to_see_the_same_anchor_before_any_assignment() {
        let mut registry = Registry::default();
        let roster = (1..=3)
            .map(|id| super::super::Member {
                id,
                name: format!("P{id}"),
                level: 1,
                class_id: None,
                dead: Some(false),
                vitals: Default::default(),
            })
            .collect::<Vec<_>>();
        let mut snapshots = Vec::new();
        for id in 1..=3 {
            let profile = Profile {
                id: id.into(),
                account: id.into(),
                version: 1,
                world: "LS".into(),
                character: format!("P{id}"),
                key: format!("k{id}"),
            };
            let watch = registry.reserve(&profile, Default::default()).unwrap();
            let h = Heartbeat {
                party: Party::Active {
                    members: roster.clone(),
                    leader: 1,
                    distribution: 0,
                },
                ..sample(id)
            };
            watch.report(h.clone());
            snapshots.push(h);
            let mut team = watch.team.lock().unwrap();
            team.generation = Some(1);
            team.movement = true;
            team.visible.insert(1, actor(1));
        }
        let follower = &registry.0[&2].watch;
        follower
            .team
            .lock()
            .unwrap()
            .formation
            .leaders
            .push(actor(1));
        let leader = &registry.0[&1].watch;
        let now = Instant::now();
        let start = now - Duration::from_secs(1);
        leader.team.lock().unwrap().observed.insert(
            2,
            Observation {
                incarnation: 1,
                revision: 1,
                position: [50; 3],
                at: now,
            },
        );
        registry.link_party_observers(now);
        assert_eq!(follower.witnessed_position(2, 1, start, now), Some([50; 3]));
        assert_eq!(follower.witnessed_position(2, 1, now, now), None);
        assert_eq!(
            follower.witnessed_position(2, 1, start, now + Duration::from_secs(3)),
            None
        );
        assert_eq!(follower.witnessed_position(3, 1, start, now), None);
        leader.report(sample(1));
        assert_eq!(follower.witnessed_position(2, 1, start, now), None);
        leader.report(snapshots[0].clone());
        follower.team.lock().unwrap().formation = Formation::default();
        let members = [
            (2, snapshots[1].clone(), actor(1)),
            (3, snapshots[2].clone(), actor(1)),
        ];
        let last = &registry.0[&3].watch;
        last.team.lock().unwrap().visible.clear();
        assert!(registry
            .regroup(1, &snapshots[0], &members, Instant::now())
            .is_err());
        assert!(!registry.0[&2].watch.team.lock().unwrap().active());
        last.team.lock().unwrap().visible.insert(1, actor(1));
        registry
            .regroup(1, &snapshots[0], &members, Instant::now())
            .unwrap();
        assert!(!registry.0[&1].watch.team.lock().unwrap().active());
        for id in [2, 3] {
            assert!(registry.0[&id].watch.team.lock().unwrap().formation.regroup);
        }
    }

    #[test]
    fn reserve_edges_cannot_close_a_cycle_across_parties() {
        let mut registry = Registry::default();
        for id in 1..=3 {
            let profile = Profile {
                id: id.into(),
                account: id.into(),
                version: 1,
                world: "LS".into(),
                key: format!("k{id}"),
                character: format!("P{id}"),
            };
            let watch = registry.reserve(&profile, Default::default()).unwrap();
            watch.report(sample(id));
            watch.team.lock().unwrap().formation = Formation {
                leaders: vec![actor(10), actor(id + 1)],
                reserve: true,
                radius: 200,
                ..Default::default()
            };
        }
        let plan = Formation {
            leaders: vec![actor(1)],
            ..Default::default()
        };
        assert!(registry.cyclic("LS", 4, &plan));
        assert!(registry.cyclic("LS", 1, &plan));
        assert!(!registry.cyclic("Other", 4, &plan));
        assert!(!registry.cyclic("LS", 5, &plan));
    }

    #[test]
    fn assist_is_cancelled_on_target_change_disconnect_generation_or_expiry() {
        let source = Arc::new(Watch::default());
        let follower = Watch::default();
        let own = sample(1);
        let other = sample(2);
        source.report(other.clone());
        source.team.lock().unwrap().target = 55;
        let selection = Selection {
            actor: actor(55),
            resource: None,
            source: Some((Arc::downgrade(&source), other.clone())),
            before: own.clone(),
            requested: Instant::now(),
        };
        let now = selection.requested;
        assert!(selection.valid(&own, now));
        assert!(!selection.valid(&own, now + Duration::from_secs(3)));
        assert!(!follower.select_once(selection.clone()));
        follower.team.lock().unwrap().visible.insert(55, actor(55));
        assert!(follower.select_once(selection.clone()));
        assert!(!follower.select_once(selection.clone()));
        source.team.lock().unwrap().target = 56;
        assert!(!selection.valid(&own, now));
        source.team.lock().unwrap().target = 55;
        source.report(Heartbeat {
            generation: 2,
            ..other.clone()
        });
        assert!(!selection.valid(&own, now));
        source.report(other);
        source.stop();
        assert!(!selection.valid(&own, now));
    }

    #[test]
    fn support_compares_ratios_and_rechecks_the_recipient_before_sending() {
        use crate::sessions::{Member, Vitals};
        let member = |id, hp, mp, dead| Member {
            id,
            name: format!("P{id}"),
            dead,
            vitals: Vitals {
                hp,
                mp,
                ..Default::default()
            },
            level: 1,
            class_id: None,
        };
        let mut h = sample(1);
        h.party = Party::Active {
            leader: 1,
            distribution: 0,
            members: vec![
                member(1, [1, 100], [0, 20], Some(false)),
                member(2, [8, 10], [0, 70], Some(false)),
                member(3, [10, 100], [0, 0], Some(false)),
                member(4, [0, 100], [0, 100], Some(true)),
                member(5, [1, 200], [1, 100], None),
            ],
        };
        assert_eq!(Resource::Hp.recipient(&h), Some(3));
        assert_eq!(Resource::Mp.recipient(&h), Some(2));
        let request = Selection {
            actor: actor(3),
            resource: Some(Resource::Hp),
            source: None,
            requested: Instant::now(),
            before: h.clone(),
        };
        assert!(request.valid(&h, Instant::now()));
        if let Party::Active { members, .. } = &mut h.party {
            members[2].vitals.hp = [99, 100];
        }
        assert!(!request.valid(&h, Instant::now()));
    }

    #[test]
    fn only_profile_roles_survive_a_generation_change() {
        let mut team = Team::default();
        team.roles.extend(ROLES.iter().map(|&(key, _)| key));
        assert_eq!(team.roles.len(), ROLES.len());
        team.formation.leaders.push(actor(1));
        team.reset();
        assert_eq!(team.roles.len(), ROLES.len());
        assert_eq!(
            profile_roles("assist unknown assist heal"),
            BTreeSet::from(["assist", "heal"])
        );
        assert!(!team.active());
    }
}
