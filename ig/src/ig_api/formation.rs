//! Планирование одного отрезка за раз. Подтверждение прибытия и пауза общие с ручным шагом.
use super::{navigator, Navigator, Phase, Position, Session, Trial, Watch, WorldSnapshot, QUIET};
use crate::ig_api::live_state::Details;
use crate::navigation::Route;
use crate::sessions::movement::{Formation, Tracking};
use crate::sessions::Actor;
use crate::world::distance_squared;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

pub(super) const ARRIVED: &str = "Отрезок следования подтверждён.";

#[derive(Default)]
pub(super) struct Planner {
    pub(super) arrived: bool,
    nav: Option<Navigator>,
    tracking: Tracking,
    last: Option<(Formation, Vec<Position>)>,
    wait_reason: Option<&'static str>,
    pub(super) selection: Option<Actor>,
}

fn inside(point: Position, goals: &[Position], bands: &[(u32, u32)]) -> bool {
    !goals.is_empty()
        && goals.len() == bands.len()
        && goals.iter().zip(bands).all(|(&goal, &(min, max))| {
            (u128::from(min).pow(2)..=u128::from(max).pow(2))
                .contains(&distance_squared(point, goal))
        })
}

fn candidates(from: Position, goals: &[Position], bands: &[(u32, u32)]) -> Vec<Position> {
    // Проверяем центр и точки на окружностях. Каждую конечную точку ещё сверяем с картой.
    let center = std::array::from_fn(|i| {
        (goals.iter().map(|p| i64::from(p[i])).sum::<i64>() / goals.len() as i64) as i32
    });
    let mut points = vec![center];
    for (goal, &(min, radius)) in goals.iter().zip(bands) {
        for step in 0..16 {
            let angle = f64::from(step) * std::f64::consts::TAU / 16.0;
            let r = f64::from(radius.saturating_sub(24).max(min.midpoint(radius)));
            points.push([
                goal[0].saturating_add((r * angle.cos()).round() as i32),
                goal[1].saturating_add((r * angle.sin()).round() as i32),
                goal[2],
            ]);
        }
    }
    points.retain(|p| inside(*p, goals, bands));
    points.sort_unstable_by_key(|p| (distance_squared(from, *p), *p));
    points.dedup();
    points
}

impl Planner {
    fn segment(
        &mut self,
        world: &WorldSnapshot,
        session: &Session,
        from: Position,
        goals: &[Position],
        bands: &[(u32, u32)],
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Position, String> {
        if self.nav.is_none() {
            self.nav = Some(navigator(world, session, record)?);
        }
        let nav = self.nav.as_mut().unwrap();
        nav.poll_doors(record)?;
        nav.update_actors(crate::ig_api::live_actions::obstacles(world, 0));
        for mut goal in candidates(from, goals, bands).into_iter().take(6) {
            let Some(z) = nav.nearest_height(goal)? else {
                continue;
            };
            goal[2] = z;
            if !inside(goal, goals, bands) {
                continue;
            }
            // Узлы сетки находятся в центрах ячеек. Запас покрывает округление до узла.
            let Route::Found(path) = nav.route(from, goal, 20)? else {
                continue;
            };
            if !path.last().is_some_and(|end| inside(*end, goals, bands)) {
                continue;
            }
            let Some(&next) = path.first() else {
                continue;
            };
            // Ограничиваем длину уже отправленного участка при потере ведущего.
            let length = (distance_squared(from, next) as f64).sqrt();
            if length == 0.0 {
                continue;
            }
            let ratio = (240.0 / length).min(1.0);
            let mut to = std::array::from_fn(|i| {
                (f64::from(from[i]) + (f64::from(next[i]) - f64::from(from[i])) * ratio).round()
                    as i32
            });
            let Some(z) = nav.nearest_height(to)? else {
                continue;
            };
            to[2] = z;
            if to != from
                && nav.can_walk(from, to)?
                && nav.doors().crossing(from, to, false).is_none()
            {
                return Ok(to);
            }
        }
        Err(
            "ERR-IG-035: доступная точка следования не найдена. Проверьте дистанции и карту."
                .into(),
        )
    }
}

impl Trial {
    pub(in crate::ig_api) fn observe_team(
        &mut self,
        watch: &Watch,
        world: &WorldSnapshot,
        details: &Details,
        sampled: Instant,
        tick_ms: u64,
        movement: bool,
    ) {
        let mut team = watch.team.lock().unwrap();
        if team
            .generation
            .is_some_and(|generation| generation != world.generation)
        {
            if team.pending.is_some() {
                watch.finish_step("Смена поколения. Выбор отменён.".into());
            }
            team.reset();
            self.formation = Planner::default();
        }
        team.generation = Some(world.generation);
        team.target = world.target_id;
        team.movement = movement
            && details
                .own_position
                .is_some_and(|s| s.incarnation != 0 && s.revision != 0 && s.tick_ms != 0);
        team.position = team.movement.then_some(world.own.position);
        team.nearby.clone_from(&details.nearby);
        team.visible.clear();
        let previous = std::mem::take(&mut team.observed);
        self.formation.tracking.positions.clear();
        for actor in &world.actors {
            if actor.id == world.own.id || actor.dead || !matches!(actor.kind, 1 | 2) {
                continue;
            }
            let Some(stamp) = details
                .positions
                .get(&actor.id)
                .filter(|s| s.incarnation != 0)
            else {
                continue;
            };
            let key = Actor {
                id: actor.id,
                incarnation: stamp.incarnation,
                kind: actor.kind,
            };
            team.visible.insert(actor.id, key);
            if actor.kind == 1
                && stamp.revision != 0
                && stamp.tick_ms != 0
                && tick_ms
                    .checked_sub(stamp.tick_ms)
                    .is_some_and(|age| age < 3000)
            {
                let age = Duration::from_millis(tick_ms - stamp.tick_ms);
                // Повторный снимок той же ревизии не продлевает срок подтверждения.
                if let Some(old) = previous.get(&actor.id).filter(|old| {
                    old.incarnation == stamp.incarnation && old.revision == stamp.revision
                }) {
                    team.observed.insert(actor.id, *old);
                } else if let Some(at) = sampled.checked_sub(age) {
                    team.observed.insert(
                        actor.id,
                        crate::sessions::team::Observation {
                            incarnation: stamp.incarnation,
                            revision: stamp.revision,
                            position: actor.position,
                            at,
                        },
                    );
                }
                if !team.formation.leaders.contains(&key) {
                    continue;
                }
                self.formation
                    .tracking
                    .positions
                    .insert(actor.id, actor.position);
            }
        }
    }

    pub(in crate::ig_api) fn team_tick(
        &mut self,
        watch: &Watch,
        world: &WorldSnapshot,
        session: &Session,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Option<(u16, Vec<u8>)>, String> {
        let now = Instant::now();
        let Some(h) = watch.latest() else {
            return Ok(None);
        };
        let (plan, selection, enabled) = {
            let mut team = watch.team.lock().unwrap();
            let ready = team.pending.as_ref().is_some_and(|s| h.at >= s.requested);
            (
                team.formation.clone(),
                if ready { team.pending.take() } else { None },
                team.movement,
            )
        };
        let visible = |a: Actor| watch.team.lock().unwrap().visible.get(&a.id) == Some(&a);
        let manual = self
            .manual
            .is_some_and(|at| now.saturating_duration_since(at) < QUIET);
        if let Some(request) = selection {
            let a = request.actor;
            if !request.valid(&h, now)
                || !visible(a)
                || manual
                || self.interrupted.is_some()
                || watch.paused.load(Ordering::Acquire)
                || world.target_id == a.id
            {
                watch.finish_step("Выбор пропущен. Проверьте цель и состояние персонажа.".into());
                return Ok(None);
            }
            self.formation.selection = Some(a);
            self.phase = Phase::Selecting {
                id: a.id,
                before: world.revision,
                kind: a.kind,
            };
            self.started = Some(now);
            record(&format!(
                "event=team_select target={} incarnation={}",
                a.id, a.incarnation
            ))?;
            return Ok(Some((6, a.id.to_le_bytes().to_vec())));
        }
        if self
            .formation
            .selection
            .is_some_and(|actor| !visible(actor))
        {
            self.interrupted = Some("Цель больше не наблюдается в этом экземпляре.");
        }
        let goals = if !plan.assigned() || !enabled {
            if !self.following {
                self.formation.last = None;
                self.formation.tracking.reset_priority();
                self.formation.nav = None;
            }
            None
        } else {
            self.formation.tracking.goals(&plan, now)
        };
        // Координаты могут устареть, пока мы заканчиваем уже проверенный отрезок.
        // До новой позиции не строим следующий, но и не включаем операторскую паузу.
        let waiting = plan.assigned() && goals.is_none();
        let fresh = self.formation.tracking.positions.len();
        let reason = if !waiting {
            None
        } else if !enabled {
            Some("movement_unavailable")
        } else if plan.leaders.iter().any(|&actor| !visible(actor)) {
            Some("leader_not_visible")
        } else if plan.reserve && fresh > 0 {
            Some("reserve_delay")
        } else {
            Some("position_stale")
        };
        if self.formation.wait_reason != reason {
            self.formation.wait_reason = reason;
            record(&format!(
                "event=team_position waiting={waiting} movement={enabled} leaders={} fresh={fresh} moving={} reason={} regroup={}",
                plan.leaders.len(), self.following, reason.unwrap_or("none"), plan.regroup
            ))?;
        }
        if self.following
            && self.stopping.is_none()
            && !watch.paused.load(Ordering::Acquire)
            && self
                .formation
                .last
                .as_ref()
                .is_none_or(|(previous, points)| {
                    previous != &plan
                        || !enabled
                        || match &goals {
                            None => plan.leaders.iter().any(|&actor| !visible(actor)),
                            Some(current) => {
                                current.len() != points.len()
                                    || current
                                        .iter()
                                        .zip(points)
                                        .any(|(&a, &b)| distance_squared(a, b) > 600 * 600)
                            }
                        }
                })
        {
            watch.paused.store(true, Ordering::Release);
            record("event=team_stop reason=leader_changed")?;
        }
        if h.dead || self.interrupted.is_some() || self.generation != world.generation {
            watch.team.lock().unwrap().formation.clear_targets();
        }
        if !matches!(self.phase, Phase::Idle)
            || watch.step_busy.load(Ordering::Acquire)
            || self.interrupted.is_some()
            || self.generation != world.generation
        {
            let result = self.tick(watch, world, session, now, record);
            if matches!(self.phase, Phase::Idle) {
                self.formation.selection = None;
            }
            return result;
        }
        if !plan.assigned() || manual || h.dead || !watch.can_act() || watch.context_busy() {
            return Ok(None);
        }
        let Some(goals) = goals else {
            let message = match reason {
                Some("movement_unavailable") => {
                    "Нет подтверждённой позиции персонажа или поддержки движения."
                }
                Some("leader_not_visible") => {
                    "Ведущий не виден. Проверьте расстояние и выбор ведущего."
                }
                Some("reserve_delay") => "Ожидание переключения на резервного ведущего.",
                _ => "Нет свежих координат. Переместите ведущего в поле зрения ведомого.",
            };
            *watch.action.lock().unwrap() = message.into();
            return Ok(None);
        };
        let from = self.follow_origin(world);
        if plan.outside_station(from) {
            let mut team = watch.team.lock().unwrap();
            if team.formation == plan {
                team.formation.clear_targets();
                drop(team);
                record("event=team_station_cancel reason=outside_area")?;
                *watch.action.lock().unwrap() =
                    "Удержание отменено · персонаж покинул область позиции.".into();
            }
            return Ok(None);
        }
        let bands = self.formation.tracking.bands(&plan);
        if inside(from, &goals, &bands) {
            if plan.regroup {
                let mut team = watch.team.lock().unwrap();
                if team.formation == plan {
                    team.formation = Formation::default();
                    drop(team);
                    *watch.action.lock().unwrap() = "Сбор · дистанция подтверждена.".into();
                    record("event=team_regroup reached=true")?;
                }
                return Ok(None);
            }
            *watch.action.lock().unwrap() = if plan.station.is_some() {
                "Удержание · персонаж на позиции.".into()
            } else if plan.offset.is_some() {
                "Строй · персонаж на своём месте.".into()
            } else {
                "Следование · дистанция выдержана.".into()
            };
            return Ok(None);
        }
        let point = self
            .formation
            .segment(world, session, from, &goals, &bands, record)
            .and_then(|to| {
                if h.at.elapsed() >= Duration::from_secs(3) {
                    return Err(
                        "ERR-IG-023: снимок устарел за время расчёта пути. Следование остановлено."
                            .into(),
                    );
                }
                Ok(to)
            });
        let to = match point {
            Ok(to) => to,
            Err(error) => {
                let mut team = watch.team.lock().unwrap();
                if team.formation == plan {
                    team.formation = Formation::default();
                }
                drop(team);
                record(&format!("event=team_route_failed reason={error:?}"))?;
                *watch.action.lock().unwrap() = error;
                return Ok(None);
            }
        };
        if !watch.reserve_segment(&plan) {
            return Ok(None);
        }
        *watch.action.lock().unwrap() = "Движение · ожидаем подтверждение отрезка.".into();
        self.formation.last = Some((plan, goals));
        self.following = true;
        self.started = Some(Instant::now());
        self.phase = Phase::Moving {
            from,
            to,
            before: world.revision,
        };
        record(&format!(
            "event=team_move session={} generation={} revision={} from={from:?} to={to:?}",
            session.id, world.generation, world.revision
        ))?;
        let fields = from
            .into_iter()
            .chain(to)
            .flat_map(i32::to_le_bytes)
            .collect();
        Ok(Some((24, fields)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ig_api::live_state::{ActorSummary, PositionStamp};
    use crate::sessions::{team::Selection, Heartbeat, Party};

    fn leader(id: u32) -> Actor {
        Actor {
            id,
            kind: 1,
            incarnation: 7,
        }
    }

    #[test]
    fn station_stays_inside_radius_and_cancels_after_large_displacement() {
        let watch = Watch::default();
        let mut trial = Trial::new(1, false);
        let mut world = WorldSnapshot {
            own: ActorSummary {
                id: 1,
                kind: 1,
                position: [80, 0, 0],
                dead: false,
                attackable: false,
            },
            actors: vec![],
            generation: 1,
            revision: 1,
            target_id: 0,
            run_dir: None,
            doors_revision: None,
            own_name: "A".into(),
            excluded: None,
        };
        let session = Session { id: 2, pid: 1 };
        watch.report(Heartbeat {
            at: Instant::now(),
            pid: 1,
            session: 2,
            generation: 1,
            own: 1,
            dead: false,
            vitals: Default::default(),
            class_id: None,
            party: Party::Solo,
        });
        for outside in [[601, 0, 0], [0, 0, 121]] {
            {
                let mut team = watch.team.lock().unwrap();
                team.movement = true;
                team.formation.station = Some([0; 3]);
            }
            world.own.position = [80, 0, 0];
            assert!(trial
                .team_tick(&watch, &world, &session, &mut |_| Ok(()))
                .unwrap()
                .is_none());
            assert!(watch.team.lock().unwrap().active());
            world.own.position = outside;
            world.revision += 1;
            let mut events = Vec::new();
            assert!(trial
                .team_tick(&watch, &world, &session, &mut |event| {
                    events.push(event.to_owned());
                    Ok(())
                })
                .unwrap()
                .is_none());
            assert_eq!(events, ["event=team_station_cancel reason=outside_area"]);
            assert!(!watch.team.lock().unwrap().active());
        }
    }

    #[test]
    fn simultaneous_follow_requires_common_area_and_priority_waits_for_stable_recovery() {
        let mut planner = Tracking::default();
        let mut plan = Formation {
            leaders: vec![leader(2), leader(3)],
            radius: 180,
            ..Default::default()
        };
        let start = Instant::now();
        planner.positions.insert(3, [300, 0, 0]);
        assert!(planner.goals(&plan, start).is_none());
        planner.positions.insert(2, [0; 3]);
        let goals = planner.goals(&plan, start).unwrap();
        let points = candidates([800, 0, 0], &goals, &[(0, 180); 2]);
        assert!(points.contains(&[150, 0, 0]));
        assert!(points.iter().all(|p| inside(*p, &goals, &[(0, 180); 2])));
        assert!(candidates([0; 3], &goals, &[(0, 100); 2]).is_empty());
        assert!(!inside([150, 0, 0], &goals, &[(0, 180), (200, 400)]));
        assert!(inside([70, 0, 0], &goals, &[(0, 80), (200, 400)]));
        plan.reserve = true;
        planner.positions.remove(&2);
        assert_eq!(planner.goals(&plan, start), Some(vec![[300, 0, 0]]));
        planner.positions.insert(2, [0; 3]);
        assert_eq!(planner.goals(&plan, start), Some(vec![[300, 0, 0]]));
        assert_eq!(
            planner.goals(&plan, start + Duration::from_secs(2)),
            Some(vec![[0; 3]])
        );
    }

    #[test]
    fn ageing_visible_anchor_does_not_pause_an_inflight_segment_but_loss_still_does() {
        let session = Session { id: 2, pid: 1 };
        let own = ActorSummary {
            id: 1,
            kind: 1,
            position: [0; 3],
            dead: false,
            attackable: false,
        };
        let mut world = WorldSnapshot {
            own,
            actors: vec![ActorSummary {
                id: 2,
                position: [600, 0, 0],
                ..own
            }],
            generation: 1,
            revision: 10,
            target_id: 0,
            run_dir: None,
            doors_revision: None,
            own_name: "A".into(),
            excluded: Some(vec![]),
        };
        let stamp = PositionStamp {
            incarnation: 7,
            revision: 3,
            tick_ms: 500,
        };
        let mut details = Details {
            own_position: Some(stamp),
            ..Details::default()
        };
        details.positions.insert(2, stamp);
        let watch = Watch::default();
        watch.report(Heartbeat {
            at: Instant::now(),
            pid: 1,
            session: 2,
            generation: 1,
            own: 1,
            dead: false,
            vitals: Default::default(),
            class_id: None,
            party: Party::Solo,
        });
        let mut trial = Trial::new(1, false);
        let plan = Formation {
            leaders: vec![leader(2)],
            ..Default::default()
        };
        watch.team.lock().unwrap().formation = plan.clone();
        trial.formation.last = Some((plan, vec![[600, 0, 0]]));
        trial.following = true;
        trial.started = Some(Instant::now());
        trial.move_tick = Some(700);
        trial.phase = Phase::Moving {
            from: [0; 3],
            to: [240, 0, 0],
            before: 9,
        };
        trial.observe_team(&watch, &world, &details, Instant::now(), 3500, true);
        let mut events = Vec::new();
        for _ in 0..2 {
            assert!(trial
                .team_tick(&watch, &world, &session, &mut |event| {
                    events.push(event.to_string());
                    Ok(())
                })
                .unwrap()
                .is_none());
            assert!(!watch.paused.load(Ordering::Acquire));
        }
        assert_eq!(events.len(), 1);
        assert!(events[0].contains("waiting=true"));
        world.actors.clear();
        trial.observe_team(&watch, &world, &details, Instant::now(), 3600, true);
        let stop = trial
            .team_tick(&watch, &world, &session, &mut |_| Ok(()))
            .unwrap();
        assert_eq!(stop.unwrap().0, 25);
        assert!(watch.paused.load(Ordering::Acquire));
    }

    #[test]
    fn duplicate_snapshot_does_not_refresh_leader_and_reused_id_cannot_be_selected() {
        let mut trial = Trial::new(1, false);
        let watch = Watch::default();
        let own = ActorSummary {
            id: 1,
            kind: 1,
            position: [0; 3],
            dead: false,
            attackable: false,
        };
        let mut world = WorldSnapshot {
            own,
            actors: vec![ActorSummary {
                id: 2,
                position: [400, 0, 0],
                ..own
            }],
            generation: 1,
            revision: 10,
            target_id: 0,
            run_dir: None,
            doors_revision: None,
            own_name: "A".into(),
            excluded: Some(vec![]),
        };
        let mut details = Details::default();
        details.positions.insert(
            2,
            PositionStamp {
                incarnation: 7,
                revision: 3,
                tick_ms: 500,
            },
        );
        watch.team.lock().unwrap().formation.leaders.push(leader(2));
        trial.observe_team(&watch, &world, &details, Instant::now(), 500, true);
        assert_eq!(trial.formation.tracking.positions[&2], [400, 0, 0]);
        world.revision += 1;
        trial.observe_team(&watch, &world, &details, Instant::now(), 3500, true);
        assert!(trial.formation.tracking.positions.is_empty());
        let mut before = Heartbeat {
            at: Instant::now(),
            pid: 1,
            session: 2,
            generation: 1,
            own: 1,
            dead: false,
            vitals: Default::default(),
            class_id: None,
            party: Party::Solo,
        };
        let session = Session { id: 2, pid: 1 };
        for incarnation in [8, 7] {
            assert!(watch.select_once(Selection {
                actor: leader(2),
                resource: None,
                source: None,
                before: before.clone(),
                requested: Instant::now()
            }));
            details.positions.get_mut(&2).unwrap().incarnation = incarnation;
            trial.observe_team(&watch, &world, &details, Instant::now(), 3501, true);
            before.at = Instant::now();
            watch.report(before.clone());
            let sent = trial
                .team_tick(&watch, &world, &session, &mut |_| Ok(()))
                .unwrap();
            if incarnation == 8 {
                assert!(sent.is_none());
                details.positions.get_mut(&2).unwrap().incarnation = 7;
                trial.observe_team(&watch, &world, &details, Instant::now(), 3502, true);
            } else {
                assert_eq!(sent, Some((6, 2u32.to_le_bytes().to_vec())));
                world.target_id = 2;
                world.revision += 1;
                assert!(trial
                    .team_tick(&watch, &world, &session, &mut |_| Ok(()))
                    .unwrap()
                    .is_none());
                assert!(!watch.step_busy.load(Ordering::Acquire));
            }
        }
    }
}
