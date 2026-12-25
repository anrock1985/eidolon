//! Один запрос за период отсутствия. Действия конкретного лидера сериализует его Watch.
use super::{GameAction, Heartbeat, Party, Registry, Watch};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(crate) struct Assembly(BTreeMap<(i64, i64), Rule>);

#[derive(Default)]
struct Rule {
    absent: Option<(Heartbeat, Heartbeat)>,
    attempted: Arc<AtomicBool>,
    leader_run: Weak<Watch>,
    member_run: Weak<Watch>,
}

/// Не удерживает сессию или удалённое правило в живых до исполнения.
pub(super) struct Permit {
    member: Weak<Watch>,
    observed: Heartbeat,
    attempted: Weak<AtomicBool>,
}

impl Permit {
    pub(super) fn take(&self, now: Instant) -> bool {
        let (Some(member), Some(attempted)) = (self.member.upgrade(), self.attempted.upgrade())
        else {
            return false;
        };
        member.can_act()
            && member.latest().is_some_and(|h| {
                h.same_session(&self.observed)
                    && h.at >= self.observed.at
                    && now.saturating_duration_since(h.at) < Duration::from_secs(3)
                    && h.party == self.observed.party
                    && h.party.may_receive_invite()
                    && !h.dead
            })
            && !attempted.swap(true, Ordering::AcqRel)
    }
}

impl Party {
    fn may_receive_invite(&self) -> bool {
        matches!(self, Self::Solo | Self::InitialUnknown)
    }
}

impl Heartbeat {
    pub(super) fn may_invite(&self, id: u32, name: &str) -> bool {
        if self.dead
            || self.own == 0
            || id == 0
            || id == self.own
            || crate::profiles::validate(name).is_err()
            || name.encode_utf16().count() > 16
        {
            return false;
        }
        match &self.party {
            Party::Solo | Party::InitialUnknown => true,
            Party::Active {
                leader, members, ..
            } => {
                *leader == self.own
                    && members.len() < 9
                    && !members
                        .iter()
                        .any(|m| m.id == id || m.name.eq_ignore_ascii_case(name))
            }
            Party::Unknown => false,
        }
    }

    pub(super) fn includes(&self, id: u32, name: &str) -> bool {
        matches!(&self.party, Party::Active { members, .. }
            if members.iter().any(|m| m.id == id && m.name.eq_ignore_ascii_case(name)))
    }
}

impl Assembly {
    pub fn wait_reason(
        &self,
        registry: &Registry,
        leader: i64,
        member: i64,
        now: Instant,
    ) -> Option<&'static str> {
        let rule = self.0.get(&(leader, member))?;
        let Some((a, b)) = registry.0.get(&leader).zip(registry.0.get(&member)) else {
            return Some("ожидание входа обоих персонажей");
        };
        let Some((source, target)) = a.snapshot(now).1.zip(b.snapshot(now).1) else {
            return Some("нет свежих данных обоих окон");
        };
        if source.includes(target.own, &b.profile.character) {
            return None;
        }
        Some(if rule.attempted.load(Ordering::Acquire) {
            "попытка выполнена, повтора нет"
        } else if source.party == Party::Unknown || target.party == Party::Unknown {
            "ожидание подтверждения состава IG"
        } else if !target.party.may_receive_invite() {
            "участник в другой группе"
        } else if !source.may_invite(target.own, &b.profile.character) {
            "проверьте права лидера и свободные места"
        } else if !a.watch.can_act() || !b.watch.can_act() || target.dead {
            "ожидание готовности персонажей"
        } else if source.party == Party::InitialUnknown || target.party == Party::InitialUnknown {
            "состав ещё неизвестен · одно приглашение после сверки"
        } else {
            "сверка состава и ожидание очереди"
        })
    }

    pub fn configure(&mut self, rules: Vec<(i64, i64)>) {
        let mut old = std::mem::take(&mut self.0);
        for pair in rules {
            self.0.insert(pair, old.remove(&pair).unwrap_or_default());
        }
    }

    pub fn tick(&mut self, registry: &Registry, now: Instant, mut queued: impl FnMut(i64, i64)) {
        for (&(leader, member), rule) in &mut self.0 {
            let pair = registry.0.get(&leader).zip(registry.0.get(&member));
            let Some((a, b)) = pair else {
                rule.absent = None;
                continue;
            };
            // Повторный запуск может получить те же числовые ID. Временная потеря
            // снимков в прежней попытке, напротив, не разрешает повторную отправку.
            if !std::ptr::eq(rule.leader_run.as_ptr(), Arc::as_ptr(&a.watch))
                || !std::ptr::eq(rule.member_run.as_ptr(), Arc::as_ptr(&b.watch))
            {
                *rule = Rule {
                    leader_run: Arc::downgrade(&a.watch),
                    member_run: Arc::downgrade(&b.watch),
                    ..Rule::default()
                };
            }
            let Some((source, target)) = a.snapshot(now).1.zip(b.snapshot(now).1) else {
                rule.absent = None;
                continue;
            };
            let name = &b.profile.character;
            if a.profile.world != b.profile.world || a.profile.account == b.profile.account {
                rule.absent = None;
                continue;
            }
            if source.includes(target.own, name) {
                rule.absent = None;
                if rule.attempted.load(Ordering::Acquire) {
                    rule.attempted = Arc::default();
                }
                continue;
            }
            if !source.may_invite(target.own, name)
                || !target.party.may_receive_invite()
                || target.dead
                || !a.watch.can_act()
                || !b.watch.can_act()
            {
                rule.absent = None;
                continue;
            }
            if rule.attempted.load(Ordering::Acquire)
                || a.watch.context_busy()
                || b.watch.context_busy()
            {
                continue;
            }
            // Во время передачи лидерства оба окна могут кратковременно показывать Solo.
            let stable = rule.absent.as_ref().is_some_and(|(first, second)| {
                super::team::same_roster(first, &source)
                    && super::team::same_roster(second, &target)
            });
            if !stable {
                rule.absent = Some((source, target));
                a.watch.refresh_party.store(true, Ordering::Release);
                b.watch.refresh_party.store(true, Ordering::Release);
                continue;
            }
            let (first, second) = rule.absent.as_ref().unwrap();
            if source.at.saturating_duration_since(first.at) < Duration::from_secs(1)
                || target.at.saturating_duration_since(second.at) < Duration::from_secs(1)
            {
                continue;
            }
            let action = GameAction::Invite(target.own, name.clone());
            let permit = Permit {
                member: Arc::downgrade(&b.watch),
                observed: target,
                attempted: Arc::downgrade(&rule.attempted),
            };
            if a.watch.enqueue(source, action, Some(permit)) {
                queued(leader, member);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::Profile;
    use crate::sessions::{Member, Vitals};

    fn sample(id: u32, at: Instant, party: Party) -> Heartbeat {
        Heartbeat {
            at,
            pid: id,
            session: id,
            generation: 1,
            own: id,
            party,
            dead: false,
            vitals: Vitals::default(),
            class_id: None,
        }
    }

    fn group(leader: u32, ids: &[u32]) -> Party {
        Party::Active {
            leader,
            distribution: 0,
            members: ids
                .iter()
                .map(|&id| Member {
                    id,
                    name: format!("P{id}"),
                    level: 1,
                    dead: None,
                    vitals: Vitals::default(),
                    class_id: None,
                })
                .collect(),
        }
    }

    fn setup() -> (Registry, Assembly) {
        let mut registry = Registry::default();
        for id in 1..=3 {
            let profile = Profile {
                id,
                version: 1,
                account: id,
                world: "LS".into(),
                character: format!("P{id}"),
                key: String::new(),
            };
            registry.reserve(&profile, Default::default()).unwrap();
        }
        let mut assembly = Assembly::default();
        assembly.configure(vec![(1, 2)]);
        (registry, assembly)
    }

    fn tick(
        registry: &Registry,
        assembly: &mut Assembly,
        at: Instant,
        a: Party,
        b: Party,
    ) -> usize {
        registry.0[&1].watch.report(sample(1, at, a));
        registry.0[&2].watch.report(sample(2, at, b));
        let mut count = 0;
        assembly.tick(registry, at, |_, _| count += 1);
        count
    }

    fn prepare(registry: &Registry, assembly: &mut Assembly) {
        let now = Instant::now();
        assert_eq!(
            tick(
                registry,
                assembly,
                now - Duration::from_secs(1),
                Party::Solo,
                Party::Solo
            ),
            0
        );
        assert_eq!(tick(registry, assembly, now, Party::Solo, Party::Solo), 1);
    }

    #[test]
    fn initial_unknown_allows_one_attempt_without_granting_group_rights() {
        let (registry, mut assembly) = setup();
        let leader = &registry.0[&1].watch;
        let start = Instant::now() - Duration::from_secs(1);
        let initial = Party::InitialUnknown;
        assert!(sample(1, start, initial.clone()).choices().is_empty());
        for seconds in 0..=1 {
            let at = start + Duration::from_secs(seconds);
            let count = tick(
                &registry,
                &mut assembly,
                at,
                initial.clone(),
                initial.clone(),
            );
            assert_eq!(count, seconds as usize);
        }
        let sent = Instant::now();
        assert_eq!(
            leader.context_tick(&sample(1, sent, initial.clone()), sent),
            Some(GameAction::Invite(2, "P2".into()))
        );
        let timeout = sent + Duration::from_secs(16);
        assert_eq!(
            leader.context_tick(&sample(1, timeout, initial.clone()), timeout),
            None
        );
        assert!(!leader.context_busy());
        for seconds in 0..4 {
            let at = timeout + Duration::from_secs(seconds);
            let state = if seconds < 2 {
                initial.clone()
            } else {
                Party::Solo
            };
            assert_eq!(tick(&registry, &mut assembly, at, state.clone(), state), 0);
        }
    }

    #[test]
    fn changing_initial_state_restarts_observation_and_invalidates_queued_invite() {
        let (registry, mut assembly) = setup();
        let leader = &registry.0[&1].watch;
        let start = Instant::now() - Duration::from_secs(2);
        let party = group(1, &[1, 3]);
        for (seconds, state, expected) in [
            (0, Party::Solo, 0),
            (1, Party::InitialUnknown, 0),
            (2, Party::InitialUnknown, 1),
        ] {
            let at = start + Duration::from_secs(seconds);
            assert_eq!(
                tick(&registry, &mut assembly, at, party.clone(), state),
                expected
            );
        }
        let now = Instant::now();
        registry.0[&2].watch.report(sample(2, now, Party::Solo));
        assert_eq!(leader.context_tick(&sample(1, now, party), now), None);
        assert!(!leader.context_busy());
    }

    #[test]
    fn only_a_confirmed_return_and_exit_allow_a_new_invitation() {
        let (registry, mut assembly) = setup();
        prepare(&registry, &mut assembly);
        let leader = &registry.0[&1].watch;
        let now = Instant::now();
        assert_eq!(
            leader.context_tick(&sample(1, now, Party::Solo), now),
            Some(GameAction::Invite(2, "P2".into()))
        );
        let timeout = now + Duration::from_secs(16);
        assert_eq!(
            leader.context_tick(&sample(1, timeout, Party::Solo), timeout),
            None
        );
        assert!(!leader.context_busy());
        assembly.configure(vec![(1, 2)]);
        for second in 0..3 {
            assert_eq!(
                tick(
                    &registry,
                    &mut assembly,
                    timeout + Duration::from_secs(second),
                    Party::Solo,
                    Party::Solo
                ),
                0
            );
        }
        let joined = group(1, &[1, 2, 3]);
        assert_eq!(
            tick(
                &registry,
                &mut assembly,
                timeout + Duration::from_secs(3),
                joined.clone(),
                joined
            ),
            0
        );
        let remaining = group(1, &[1, 3]);
        assert_eq!(
            tick(
                &registry,
                &mut assembly,
                timeout + Duration::from_secs(4),
                remaining.clone(),
                Party::Solo
            ),
            0
        );
        assert_eq!(
            tick(
                &registry,
                &mut assembly,
                timeout + Duration::from_secs(5),
                remaining,
                Party::Solo
            ),
            1
        );
    }

    #[test]
    fn restarting_either_bot_requires_two_new_samples_and_rearms_one_invitation() {
        for id in [1, 2] {
            let (mut registry, mut assembly) = setup();
            prepare(&registry, &mut assembly);
            let start = Instant::now();
            let invite = Some(GameAction::Invite(2, "P2".into()));
            let leader = &registry.0[&1].watch;
            assert_eq!(
                leader.context_tick(&sample(1, start, Party::Solo), start),
                invite
            );
            leader.finish_context("Нет ответа");
            let profile = registry.0.remove(&id).unwrap().profile;
            assembly.tick(&registry, start, |_, _| panic!("Нет второй сессии"));
            registry.reserve(&profile, Default::default()).unwrap();

            for (ms, count) in [(0, 0), (999, 0), (1000, 1), (2000, 0)] {
                let at = start + Duration::from_millis(ms);
                assert_eq!(
                    tick(&registry, &mut assembly, at, Party::Solo, Party::Solo),
                    count
                );
                if count == 1 {
                    assert_eq!(
                        registry.0[&1]
                            .watch
                            .context_tick(&sample(1, at, Party::Solo), at),
                        invite
                    );
                }
            }
        }
    }

    #[test]
    fn clearing_a_rule_or_changing_a_member_invalidates_queued_work() {
        for case in 0..4 {
            let (registry, mut assembly) = setup();
            prepare(&registry, &mut assembly);
            let now = Instant::now();
            let member = &registry.0[&2].watch;
            match case {
                0 => assembly.configure(Vec::new()),
                1 => member.report(sample(2, now, group(3, &[2, 3]))),
                2 => member.paused.store(true, Ordering::Release),
                _ => member.report(sample(4, now, Party::Solo)),
            }
            let leader = &registry.0[&1].watch;
            assert_eq!(leader.context_tick(&sample(1, now, Party::Solo), now), None);
            assert!(!leader.context_busy());
        }
    }

    #[test]
    fn missing_rights_full_group_and_a_transient_reset_do_not_trigger_invites() {
        let (registry, mut assembly) = setup();
        let at = Instant::now();
        assert_eq!(
            tick(&registry, &mut assembly, at, Party::Unknown, Party::Solo),
            0
        );
        assert_eq!(
            assembly.wait_reason(&registry, 1, 2, at),
            Some("ожидание подтверждения состава IG")
        );
        for party in [
            Party::Unknown,
            group(0, &[1, 3]),
            group(3, &[1, 3]),
            group(1, &[1, 3, 4, 5, 6, 7, 8, 9, 10]),
        ] {
            assert!(!sample(1, Instant::now(), party).may_invite(2, "P2"));
        }
        let now = Instant::now();
        let other = group(3, &[1, 2, 3]);
        assert_eq!(
            tick(&registry, &mut assembly, now, Party::Solo, Party::Solo),
            0
        );
        assert_eq!(
            tick(
                &registry,
                &mut assembly,
                now + Duration::from_secs(1),
                other.clone(),
                other
            ),
            0
        );
        assert!(!registry.0[&1].watch.request_context(
            sample(1, now, Party::Solo),
            GameAction::Invite(2, "P2".into())
        ));
    }

    #[test]
    fn one_leader_waits_for_the_first_join_before_inviting_the_next_member() {
        let (registry, mut assembly) = setup();
        assembly.configure(vec![(1, 2), (1, 3)]);
        let now = Instant::now();
        for elapsed in [1, 0] {
            let at = now - Duration::from_secs(elapsed);
            registry.0[&3].watch.report(sample(3, at, Party::Solo));
            assert_eq!(
                tick(&registry, &mut assembly, at, Party::Solo, Party::Solo),
                usize::from(elapsed == 0)
            );
        }
        let leader = &registry.0[&1].watch;
        let sent = Instant::now();
        assert_eq!(
            leader.context_tick(&sample(1, sent, Party::Solo), sent),
            Some(GameAction::Invite(2, "P2".into()))
        );
        let joined = group(1, &[1, 2]);
        let at = sent + Duration::from_millis(100);
        assert_eq!(
            leader.context_tick(&sample(1, at, joined.clone()), at),
            None
        );
        assert!(!leader.context_busy());
        assert_eq!(
            tick(&registry, &mut assembly, at, joined.clone(), joined.clone()),
            0
        );
        let next = at + Duration::from_secs(1);
        registry.0[&3].watch.report(sample(3, next, Party::Solo));
        assert_eq!(
            tick(&registry, &mut assembly, next, joined.clone(), joined),
            1
        );
    }
}
