//! Связь между постоянными профилями и видимыми персонажами действующих попыток.
use crate::profiles::routes::{Link, Route};
use crate::sessions::movement::Formation;
use crate::sessions::{Actor, Heartbeat, Registry};
use std::time::Instant;

pub(super) const DELAYS: [u8; 5] = [0, 1, 2, 5, 10];
pub(super) const RADII: [u32; 6] = [80, 120, 180, 250, 400, 600];
pub(super) const RANGES: [Option<(u32, u32)>; 6] = [
    None,
    Some((0, 80)),
    Some((60, 180)),
    Some((120, 250)),
    Some((200, 400)),
    Some((300, 600)),
];

fn visible_leader(
    registry: &Registry,
    follower: i64,
    sample: &Heartbeat,
    leader: i64,
    now: Instant,
) -> Option<Actor> {
    let source = registry.0.get(&follower)?;
    let target = registry.0.get(&leader)?;
    if follower == leader || source.profile.world != target.profile.world {
        return None;
    }
    let h = target.snapshot(now).1?;
    if h.dead || h.own == sample.own || h.own == 0 {
        return None;
    }
    let team = source.watch.team.lock().unwrap();
    let actor = *team.visible.get(&h.own)?;
    (team.generation == Some(sample.generation) && actor.kind == 1 && actor.incarnation != 0)
        .then_some(actor)
}

pub(super) fn save(
    registry: &Registry,
    follower: i64,
    sample: &Heartbeat,
    plan: &Formation,
    now: Instant,
) -> Result<Route, String> {
    if plan.regroup || plan.leaders.is_empty() {
        return Err("ERR-IG-022: назначьте постоянных ведущих.".into());
    }
    let mut links = Vec::new();
    for actor in &plan.leaders {
        let mut matches = registry
            .0
            .keys()
            .copied()
            .filter(|&id| visible_leader(registry, follower, sample, id, now) == Some(*actor));
        let Some(leader) = matches.next().filter(|_| matches.next().is_none()) else {
            return Err("ERR-IG-022: каждому ведущему нужен один видимый активный профиль.".into());
        };
        links.push(Link {
            leader,
            range: plan.ranges.get(&actor.id).copied(),
        });
    }
    Ok(Route {
        offset: plan.offset,
        loss_seconds: plan.loss_seconds,
        recovery_seconds: plan.recovery_seconds,
        radius: plan.radius(),
        reserve: plan.reserve,
        links,
    })
}

pub(super) fn restore(
    registry: &Registry,
    follower: i64,
    sample: &Heartbeat,
    route: &Route,
    now: Instant,
) -> Result<Formation, String> {
    let missing = "ERR-IG-022: ведущий не подтверждён. Проверьте вход и видимость.";
    let entry = registry.0.get(&follower).ok_or(missing)?;
    if !entry
        .snapshot(now)
        .1
        .is_some_and(|h| !h.dead && h.same_session(sample))
        || !entry.watch.can_act()
        || entry.watch.context_busy()
        || route.links.is_empty()
    {
        return Err("ERR-IG-022: исполнитель недоступен или нет назначений.".into());
    }
    let mut plan = Formation {
        offset: route.offset,
        loss_seconds: route.loss_seconds,
        recovery_seconds: route.recovery_seconds,
        radius: route.radius,
        reserve: route.reserve,
        ..Default::default()
    };
    for link in &route.links {
        let actor = visible_leader(registry, follower, sample, link.leader, now).ok_or(missing)?;
        if plan.leaders.contains(&actor) {
            return Err(missing.into());
        }
        plan.leaders.push(actor);
        if let Some(range) = link.range {
            plan.ranges.insert(actor.id, range);
        }
    }
    if save(registry, follower, sample, &plan, now)? != *route
        || registry.cyclic(&entry.profile.world, sample.own, &plan)
    {
        return Err("ERR-IG-022: конфликт ведущих или цикл следования.".into());
    }
    Ok(plan)
}

#[test]
fn template_rebinds_only_to_fresh_visible_profiles_and_rejects_cycles() {
    use crate::profiles::Profile;
    use crate::sessions::Party;
    use std::time::Duration;
    let mut registry = Registry::default();
    let now = Instant::now();
    for id in 1..=2 {
        let p = Profile {
            id,
            version: 1,
            account: id,
            character: format!("P{id}"),
            world: "LS".into(),
            key: format!("K{id}"),
        };
        let watch = registry.reserve(&p, Default::default()).unwrap();
        watch.report(Heartbeat {
            at: now,
            session: 1,
            pid: id as u32,
            generation: 1,
            own: id as u32,
            dead: false,
            vitals: Default::default(),
            class_id: None,
            party: Party::Solo,
        });
        watch.team.lock().unwrap().generation = Some(1);
    }
    let first = &registry.0[&1].watch;
    let second = &registry.0[&2].watch;
    let sample = first.latest().unwrap();
    let leader = Actor {
        id: 2,
        incarnation: 50,
        kind: 1,
    };
    let mut plan = Formation {
        leaders: vec![leader],
        radius: 400,
        reserve: true,
        ..Default::default()
    };
    plan.ranges.insert(2, (60, 180));
    assert!(save(&registry, 1, &sample, &plan, now).is_err());
    first.team.lock().unwrap().visible.insert(2, leader);
    let route = save(&registry, 1, &sample, &plan, now).unwrap();
    assert_eq!(restore(&registry, 1, &sample, &route, now).unwrap(), plan);
    assert!(restore(&registry, 1, &sample, &route, now + Duration::from_secs(3)).is_err());
    let mut changed = second.latest().unwrap();
    changed.own = 42;
    second.report(changed);
    assert!(restore(&registry, 1, &sample, &route, now).is_err());
    let new_actor = Actor {
        id: 42,
        incarnation: 100,
        kind: 1,
    };
    first.team.lock().unwrap().visible.insert(42, new_actor);
    let updated = restore(&registry, 1, &sample, &route, now).unwrap();
    assert_eq!(updated.leaders, [new_actor]);
    assert_eq!(updated.band(42), (60, 180));
    second
        .team
        .lock()
        .unwrap()
        .formation
        .leaders
        .push(Actor { id: 1, ..leader });
    assert!(restore(&registry, 1, &sample, &route, now).is_err());
}
