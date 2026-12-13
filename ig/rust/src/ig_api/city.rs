//! Обход доступных районов Gludin и наблюдаемых в них персонажей.

use super::{
    ActionRun, ActorSummary, Candidate, Evidence, PositionSource, Session, WorldSnapshot,
    ACTION_TIMEOUT, MAPPED_DISTANCE, POLL_INTERVAL,
};
use crate::navigation::{CityBounds, Navigator, Route, SECTOR_RADIUS};
use crate::world::{distance_squared, Position};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

// Приближение по наблюдениям Pawn, а не серверная граница мирной зоны.
const GLUDIN: CityBounds = CityBounds {
    center: [-82000, 151000],
    radius: 4096,
};
const VISIT_RADIUS: u32 = 80;
pub(super) const TARGET_LOST: &str = "ERR-IG-022: цель покинула область подхода";
pub(in crate::ig_api) const TOUR_TIMEOUT: Duration = Duration::from_secs(3600);

pub(super) struct Survey {
    pub(super) bounds: CityBounds,
    pub(super) deadline: Instant,
    seen: HashSet<u32>,
    visited: HashSet<u32>,
    attempts: HashMap<u32, u8>,
    sectors: Vec<Position>,
    missed_sectors: usize,
    passing_sectors: usize,
    step: usize,
    motion: Motion,
    deferred: Option<Position>,
}

// Сохраняем направление между целями. Иначе потеряем разворот в момент
// перехода от посещённого NPC к контрольной точке или обратно.
#[derive(Default)]
struct Motion {
    anchor: Option<Position>,
    previous: Option<(usize, Position)>,
}

impl Motion {
    fn reverses(&self, position: Position, goal: Position) -> bool {
        let (Some((_, from)), Some(pivot)) = (self.previous, self.anchor) else {
            return false;
        };
        let x = f64::from(pivot[0]) - f64::from(from[0]);
        let y = f64::from(pivot[1]) - f64::from(from[1]);
        let dx = f64::from(goal[0]) - f64::from(position[0]);
        let dy = f64::from(goal[1]) - f64::from(position[1]);
        let dot = x * dx + y * dy;
        // Угол от 135 градусов. Прямоугольный обход здания сюда не попадает.
        dot < 0.0 && 2.0 * dot * dot >= (x * x + y * y) * (dx * dx + dy * dy)
    }

    fn observe(&mut self, step: usize, position: Position) -> Option<(usize, Position, Position)> {
        let pivot = *self.anchor.get_or_insert(position);
        let dx = f64::from(position[0]) - f64::from(pivot[0]);
        let dy = f64::from(position[1]) - f64::from(pivot[1]);
        // Три клетки отсекают мелкие поправки координат у стен.
        if dx * dx + dy * dy < 48.0 * 48.0 {
            return None;
        }
        let reversal = self.reverses(pivot, position);
        self.anchor = Some(position);
        let (previous_step, from) = self.previous.replace((step, pivot))?;
        reversal.then_some((previous_step, from, pivot))
    }

    // Сравниваем только цели одного приоритета. До проверки достижимости
    // направление на цель приблизительное, поэтому ограничиваем цену отклонения.
    fn choose<T: Copy>(
        &self,
        position: Position,
        radius: u32,
        candidates: impl Iterator<Item = (T, Position, u32)>,
        navigator: &mut Navigator,
    ) -> Result<Option<(T, Option<Position>)>, String> {
        let mut nearest = None;
        let mut forward = None;
        for (item, point, id) in candidates {
            let distance = distance_squared(position, point);
            let key = (distance, id);
            if nearest.is_none_or(|(best, _, _)| key < best) {
                nearest = Some((key, item, point));
            }
            if self.previous.is_some()
                && forward.is_none_or(|(best, _, _)| key < best)
                && !self.reverses(position, point)
            {
                forward = Some((key, item, point));
            }
        }
        let Some(((distance, _), item, point)) = nearest else {
            return Ok(None);
        };
        if let Some(((other, _), alternative, goal)) = forward {
            // Не более 25% и 192 единиц сверху. За стеной направление
            // на цель может быть противоположно началу реального пути.
            if distance > u128::from(radius).pow(2)
                && self.reverses(position, point)
                && other * 16 <= distance * 25
                && (other as f64).sqrt() <= (distance as f64).sqrt() + 192.0
                && navigator.clear_to_target(position, goal)?
            {
                return Ok(Some((alternative, Some(point))));
            }
        }
        Ok(Some((item, None)))
    }
}

impl Survey {
    pub(super) fn retreat_point(
        &self,
        origin: Position,
        nav: &mut Navigator,
    ) -> Result<Option<Position>, String> {
        let Some((_, back)) = self.motion.previous else {
            return Ok(None);
        };
        if (48 * 48..=512 * 512).contains(&distance_squared(origin, back))
            && nav.can_walk(origin, back)?
        {
            return Ok(Some(back));
        }
        Ok(None)
    }

    fn new(bounds: CityBounds, sectors: Vec<Position>) -> Self {
        Self {
            bounds,
            deadline: Instant::now() + TOUR_TIMEOUT,
            seen: HashSet::new(),
            visited: HashSet::new(),
            attempts: HashMap::new(),
            sectors,
            missed_sectors: 0,
            passing_sectors: 0,
            step: 0,
            motion: Motion::default(),
            deferred: None,
        }
    }

    pub(super) fn track_motion(
        &mut self,
        position: Position,
        target: ActorSummary,
        waypoint: Position,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        if let Some((previous_step, from, pivot)) = self.motion.observe(self.step, position) {
            record(&format!(
                "event=city_reversal previous_step={previous_step} target_id={} goal={:?} waypoint={waypoint:?} from={from:?} pivot={pivot:?} position={position:?}",
                target.id, target.position
            ))?;
            println!(
                "Gludin #{} — разворот около {pivot:?}, цель {:?}",
                self.step, target.position
            );
        }
        Ok(())
    }

    fn eligible(&self, actor: &ActorSummary, own: u32) -> bool {
        actor.id != 0
            && actor.id != own
            && !actor.dead
            && matches!(actor.kind, 1 | 2)
            && self.bounds.contains(actor.position)
    }

    // Активная точка уже вынута из очереди. По пути отмечаем только другие
    // районы и только по наблюдаемой позиции, без интерполяции между отчётами.
    pub(super) fn cover_nearby(
        &mut self,
        position: Position,
        navigator: &mut Navigator,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut index = 0;
        while index < self.sectors.len() {
            let point = self.sectors[index];
            if distance_squared(position, point) <= u128::from(SECTOR_RADIUS).pow(2)
                && navigator.clear_to_target(position, point)?
            {
                self.sectors.swap_remove(index);
                self.passing_sectors += 1;
                record(&format!(
                    "event=city_sector_reached point={point:?} source=passing position={position:?} remaining_sectors={}",
                    self.sectors.len()
                ))?;
            } else {
                index += 1;
            }
        }
        Ok(())
    }

    pub(super) fn observe(&mut self, world: &WorldSnapshot) {
        for actor in &world.actors {
            if self.eligible(actor, world.own.id) {
                self.seen.insert(actor.id);
            }
        }
    }

    fn next(
        &mut self,
        world: &WorldSnapshot,
        position: Position,
        navigator: &mut Navigator,
    ) -> Result<Option<ActorSummary>, String> {
        // Один повтор после исследования районов: проход мог освободиться.
        let limit = if self.sectors.is_empty() { 2 } else { 1 };
        let candidates = world
            .actors
            .iter()
            .filter(|actor| self.eligible(actor, world.own.id))
            .filter(|actor| !self.visited.contains(&actor.id))
            .filter(|actor| self.attempts.get(&actor.id).copied().unwrap_or(0) < limit)
            .filter(|actor| {
                self.sectors.is_empty()
                    || distance_squared(position, actor.position) <= MAPPED_DISTANCE.pow(2)
            })
            .map(|actor| (*actor, actor.position, actor.id));
        if let Some((actor, deferred)) =
            self.motion
                .choose(position, VISIT_RADIUS, candidates, navigator)?
        {
            self.deferred = deferred;
            *self.attempts.entry(actor.id).or_default() += 1;
            return Ok(Some(actor));
        }
        let sectors = self
            .sectors
            .iter()
            .enumerate()
            .map(|(index, point)| (index, *point, 0));
        let Some((index, deferred)) =
            self.motion
                .choose(position, SECTOR_RADIUS, sectors, navigator)?
        else {
            return Ok(None);
        };
        self.deferred = deferred;
        Ok(Some(ActorSummary {
            id: 0,
            kind: 0,
            position: self.sectors.swap_remove(index),
            dead: false,
            attackable: false,
        }))
    }
}

fn walk_to(
    run: &mut ActionRun,
    stream: &mut (impl Read + Write),
    world: &WorldSnapshot,
    mut candidate: Candidate,
    radius: u32,
    record: &mut impl FnMut(&str) -> Result<(), String>,
) -> Result<bool, String> {
    let target = candidate.actor;
    let id = target.id;
    let mut origin = run.route_position.unwrap_or(world.own.position);
    // Повтор выбора уже выделенного персонажа может вызвать взаимодействие.
    // Для районов и атакуемых NPC только снимаем прежнее выделение.
    let desired = if target.kind == 2 && target.attackable {
        0
    } else {
        id
    };
    let mut selected = world.target_id;
    if selected != desired {
        let mut evidence = Evidence::Selection {
            target: id,
            before: world.revision,
            approach: None,
            dialog: None,
        };
        record(&format!(
            "event=city_focus_requested id={id} previous={selected} desired={desired}"
        ))?;
        if desired == 0 {
            run.command(stream, 7, &[], &mut evidence)?;
        } else {
            run.command(stream, 6, &desired.to_le_bytes(), &mut evidence)?;
        }
        // Выделение служит ориентиром. Не задерживаем маршрут на полный
        // таймаут действия, если сервер не подтвердил его сразу.
        let started = Instant::now();
        let snapshot = loop {
            let snapshot = run.snapshot(stream, &mut evidence)?;
            if snapshot.target_id == desired
                || started.elapsed() >= POLL_INTERVAL
                || matches!(evidence, Evidence::Selection {dialog: Some(revision), ..} if snapshot.revision >= revision)
            {
                break snapshot;
            }
            thread::sleep(Duration::from_millis(20));
        };
        selected = snapshot.target_id;
        origin = run.route_position.unwrap_or(snapshot.own.position);
        if !GLUDIN.contains(origin) {
            return Err("ERR-IG-034: персонаж покинул границы города".into());
        }
        if id != 0 {
            candidate
                .confirm(world, &snapshot)
                .map_err(|_| TARGET_LOST)?;
            let current = candidate.actor;
            if current.kind != target.kind
                || !GLUDIN.contains(current.position)
                || (current.position != target.position
                    && distance_squared(origin, current.position) > MAPPED_DISTANCE.pow(2))
            {
                return Err(TARGET_LOST.into());
            }
            if current.kind == 2
                && !current.attackable
                && desired == id
                && (selected == 0 || selected == id)
                && matches!(evidence, Evidence::Selection {dialog: Some(revision), ..} if snapshot.revision >= revision)
            {
                record(&format!("event=city_focus_dialog id={id}"))?;
                return Ok(true);
            }
            if current.position != target.position {
                record(&format!(
                    "event=city_goal_updated id={id} point={:?}",
                    current.position
                ))?;
            }
        } else if world.own.position != snapshot.own.position
            || !super::obstacles(world, id).eq(super::obstacles(&snapshot, id))
        {
            candidate.preview = None;
        }
        run.update_actors(&snapshot, id);
    }
    record(&format!(
        "event=city_focus id={id} desired={desired} selected={selected} confirmed={}",
        desired == selected
    ))?;
    if candidate.preview.is_none()
        && distance_squared(origin, candidate.actor.position) <= u128::from(radius).pow(2)
        && run.clear_to_target(origin, candidate.actor.position)?
    {
        return Ok(false);
    }
    run.city
        .as_mut()
        .unwrap()
        .motion
        .anchor
        .get_or_insert(origin);
    run.navigate(
        stream,
        origin,
        candidate,
        radius,
        PositionSource::Client,
        record,
    )?;
    Ok(false)
}

pub(in crate::ig_api) fn tour(
    stream: &mut (impl Read + Write),
    session: &Session,
    initial: WorldSnapshot,
    release: Option<PathBuf>,
    mut record: impl FnMut(&str) -> Result<(), String>,
) -> Result<&'static str, String> {
    let start = initial.own.position;
    let mut survey = Survey::new(GLUDIN, Vec::new());
    survey.observe(&initial);
    let mut run = ActionRun::new(session, initial, release, &mut record)?;
    let navigator = run
        .navigator
        .as_mut()
        .ok_or("ERR-IG-034: для обхода города нужна геодата")?;
    survey.sectors = navigator.city_sectors(start, GLUDIN)?;
    let total = survey.sectors.len();
    if total == 0 {
        return Err("ERR-IG-035: нет доступных районов города".into());
    }
    record(&format!(
        "event=city_started center={:?} radius={} sectors={total}",
        GLUDIN.center, GLUDIN.radius
    ))?;
    run.city = Some(survey);
    let mut idle = false;
    let mut stalled_at = None;
    loop {
        run.deadline = Instant::now() + ACTION_TIMEOUT;
        let world = run.snapshot(stream, &mut Evidence::Idle)?;
        let position = run.route_position.unwrap_or(world.own.position);
        if !GLUDIN.contains(position) {
            return Err("ERR-IG-034: персонаж за границей Gludin".into());
        }
        let survey = run.city.as_mut().unwrap();
        let navigator = run.navigator.as_mut().unwrap();
        navigator.reset_obstacles();
        let Some(target) = survey.next(&world, position, navigator)? else {
            if idle {
                break;
            }
            idle = true;
            thread::sleep(POLL_INTERVAL);
            continue;
        };
        idle = false;
        let id = target.id;
        let point = target.position;
        survey.step += 1;
        let step = survey.step;
        let attempt = survey.attempts.get(&id).copied().unwrap_or(1);
        let reason = if id == 0 {
            "nearest_sector"
        } else if attempt > 1 {
            "retry"
        } else if survey.sectors.is_empty() {
            "remaining_actor"
        } else {
            "nearby_actor"
        };
        let mut record = |event: &str| record(&format!("{event} city_step={step}"));
        if let Some(nearest) = survey.deferred {
            record(&format!("event=city_direction_kept origin={position:?} nearest={nearest:?} chosen={point:?}"))?;
        }
        record(&format!(
            "event=city_destination id={id} kind={} point={point:?} remaining_sectors={} origin={position:?} reason={reason} attempt={attempt} selected={}",
            target.kind,
            survey.sectors.len(), world.target_id
        ))?;
        let radius = if id == 0 { SECTOR_RADIUS } else { VISIT_RADIUS };
        run.update_actors(&world, id);
        let navigator = run.navigator.as_mut().unwrap();
        let route = navigator.route_with_passages(position, point, radius, &mut record)?;
        let mut dialog = false;
        let reached = match route {
            Route::Found(points) if points.is_empty() => true,
            Route::Found(points) => {
                let candidate = Candidate {
                    actor: target,
                    preview: Some(points),
                };
                let kind = match target.kind {
                    1 => "игрок",
                    2 => "NPC",
                    _ => "район",
                };
                println!("Gludin #{step} — {kind} {id}, цель {point:?}");
                match walk_to(&mut run, stream, &world, candidate, radius, &mut record) {
                    Ok(opened) => {
                        dialog = opened;
                        true
                    }
                    Err(error) if error == TARGET_LOST => {
                        record(&format!("event=city_skipped id={id} reason=target_lost"))?;
                        continue;
                    }
                    Err(error)
                        if error.starts_with("ERR-IG-035:") || error.starts_with("ERR-IG-036:") =>
                    {
                        record(&format!("event=city_detour_failed id={id} error={error:?}"))?;
                        if error.starts_with("ERR-IG-036:") {
                            let last = run.route_position.unwrap_or(position);
                            if stalled_at == Some(last) && last == position {
                                record(&format!("event=city_recovery_failed position={last:?}"))?;
                                return Err(format!(
                                    "ERR-IG-036: повторная остановка в {last:?}, обход прерван"
                                ));
                            }
                            stalled_at = Some(last);
                        }
                        false
                    }
                    Err(error) => return Err(error),
                }
            }
            Route::Unreachable => {
                let cause = navigator.city_route_failure(point)?;
                record(&format!(
                    "event=city_unreachable id={id} point={point:?} cause={cause}"
                ))?;
                false
            }
            Route::BudgetExceeded => {
                record(&format!("event=city_search_limit id={id}"))?;
                false
            }
            Route::UnknownArea => return Err("ERR-IG-034: неполная геодата города".into()),
        };
        if !reached {
            if id == 0 {
                let survey = run.city.as_mut().unwrap();
                if let Some(backup) = run.navigator.as_mut().unwrap().take_sector_backup(point) {
                    survey.sectors.push(backup);
                    record(&format!(
                        "event=city_sector_retry point={point:?} backup={backup:?}"
                    ))?;
                    continue;
                }
                survey.missed_sectors += 1;
            }
            record(&format!(
                "event=city_skipped id={id} point={point:?} reason=no_route"
            ))?;
            continue;
        }
        if id == 0 {
            stalled_at = None;
            record(&format!("event=city_sector_reached point={point:?}"))?;
            continue;
        }
        stalled_at = None;
        let opened = if dialog {
            true
        } else if target.kind == 2 && !target.attackable {
            match run.try_dialog(stream, id, radius, None, &mut record) {
                Err(error) if error == TARGET_LOST => {
                    record(&format!("event=city_skipped id={id} reason=target_lost"))?;
                    continue;
                }
                result => result?,
            }
        } else {
            false
        };
        let result = if opened {
            "dialog_opened"
        } else {
            "close_enough"
        };
        let survey = run.city.as_mut().unwrap();
        survey.visited.insert(id);
        record(&format!(
            "event=city_visited id={id} kind={} result={result} visited={}",
            target.kind,
            survey.visited.len()
        ))?;
    }
    let survey = run.city.unwrap();
    let seen = survey.seen.len();
    let visited = survey.visited.len();
    let skipped = seen - visited;
    for id in survey.seen.difference(&survey.visited) {
        let attempts = survey.attempts.get(id).copied().unwrap_or_default();
        record(&format!("event=city_unvisited id={id} attempts={attempts}"))?;
    }
    let missed = survey.missed_sectors;
    let passing = survey.passing_sectors;
    let summary = format!(
        "seen={seen} visited={visited} skipped={skipped} sectors={total} missed_sectors={missed} passing_sectors={passing}"
    );
    record(&format!("event=city_finished {summary}"))?;
    println!("Gludin — посещено {visited} из {seen} обнаруженных персонажей, пропущено районов {missed} из {total}, обследовано по пути {passing}.");
    if visited == 0 {
        return Err("ERR-IG-035: в городе не подтверждено ни одного посещения".into());
    }
    Ok(if skipped == 0 && missed == 0 {
        "city_tour=completed"
    } else {
        "city_tour=partial"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn actor(id: u32, kind: u8, x: i32) -> ActorSummary {
        ActorSummary {
            id,
            kind,
            position: [x, 151000, -3120],
            dead: false,
            attackable: false,
        }
    }

    fn scene() -> WorldSnapshot {
        let own = actor(1, 1, -82000);
        WorldSnapshot {
            generation: 1,
            revision: 1,
            own,
            own_name: String::new(),
            target_id: 0,
            actors: vec![
                own,
                actor(2, 1, -82100),
                actor(3, 2, -82200),
                actor(4, 3, -82000),
                actor(5, 1, -77000),
                ActorSummary {
                    dead: true,
                    ..actor(6, 2, -82000)
                },
            ],
        }
    }

    #[test]
    fn reversal_uses_horizontal_reports_and_preserves_the_previous_step() {
        let mut survey = Survey::new(GLUDIN, Vec::new());
        let mut events = Vec::new();
        let mut track = |step, x, y, z| {
            survey.step = step;
            survey
                .track_motion([x, y, z], actor(2, 2, -82000), [100, 0, 0], &mut |line| {
                    events.push(line.to_owned());
                    Ok(())
                })
                .unwrap();
        };
        track(1, 0, 0, 0);
        track(1, 100, 0, 0);
        track(1, 99, 0, 120);
        track(1, 100, 100, 0);
        track(3, 100, 52, 0);
        track(3, 100, 52, 0);
        track(3, 100, 100, 0);
        assert_eq!(events.len(), 2);
        assert!(events[0].contains("city_reversal previous_step=1 target_id=2"));
        assert!(events[0].contains("pivot=[100, 100, 0]"));
        assert!(events[1].contains("city_reversal previous_step=3"));
    }

    #[test]
    fn prefers_a_comparable_open_goal_without_losing_the_deferred_visit() {
        let mut nav = super::super::tests::flat_navigation().navigator.unwrap();
        let position = [552, 552, 0];
        let bounds = CityBounds {
            center: [552, 552],
            radius: 4096,
        };
        let mut survey = Survey::new(bounds, vec![[312, 552, 0], [832, 552, 0]]);
        survey.motion.observe(1, [400, 552, 0]);
        survey.motion.observe(1, position);
        let mut world = scene();
        world.actors = vec![
            ActorSummary {
                position: [452, 552, 0],
                ..actor(2, 2, 0)
            },
            ActorSummary {
                position: [677, 552, 0],
                ..actor(3, 1, 0)
            },
        ];
        assert_eq!(
            survey.next(&world, position, &mut nav).unwrap().unwrap().id,
            3
        );
        assert_eq!(survey.deferred, Some([452, 552, 0]));
        assert!(!survey.attempts.contains_key(&2));
        survey.visited.insert(3);
        assert_eq!(
            survey.next(&world, position, &mut nav).unwrap().unwrap().id,
            2
        );
        survey.visited.insert(2);
        assert_eq!(
            survey
                .next(&world, position, &mut nav)
                .unwrap()
                .unwrap()
                .position,
            [832, 552, 0]
        );
        assert_eq!(survey.sectors, [[312, 552, 0]]);
        for (behind, ahead) in [(80, 90), (100, 126), (800, 993)] {
            let candidates = [
                (2, [552 - behind, 552, 0], 2),
                (3, [552 + ahead, 552, 0], 3),
            ];
            assert_eq!(
                survey
                    .motion
                    .choose(position, VISIT_RADIUS, candidates.into_iter(), &mut nav)
                    .unwrap(),
                Some((2, None))
            );
        }
    }

    #[test]
    fn discovers_both_kinds_and_retries_only_unvisited_ids() {
        let mut nav = Navigator::new(std::env::temp_dir());
        let mut world = scene();
        let position = world.own.position;
        let mut survey = Survey::new(GLUDIN, vec![position]);
        survey.observe(&world);
        assert_eq!(survey.seen, HashSet::from([2, 3]));
        assert_eq!(
            survey.next(&world, position, &mut nav).unwrap().unwrap().id,
            2
        );
        survey.visited.insert(2);
        world.actors[1].position = position;
        assert_eq!(
            survey.next(&world, position, &mut nav).unwrap().unwrap().id,
            3
        );
        assert_eq!(
            survey.next(&world, position, &mut nav).unwrap().unwrap().id,
            0
        );
        world.actors.push(actor(7, 2, -82020));
        survey.observe(&world);
        assert_eq!(
            survey.next(&world, position, &mut nav).unwrap().unwrap().id,
            7
        );
        survey.visited.insert(7);
        assert_eq!(
            survey.next(&world, position, &mut nav).unwrap().unwrap().id,
            3
        );
        assert!(survey.next(&world, position, &mut nav).unwrap().is_none());
    }

    #[test]
    #[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
    fn gludin_turn_and_sector_recovery_of_0_2_45() {
        use super::super::{LegOutcome, LegSample, ReplanReason, RouteLeg, CLIENT_REPORT};

        let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        let points = nav.city_sectors([-82312, 150280, -3120], GLUDIN).unwrap();
        let primary = *points
            .iter()
            .min_by_key(|&&point| distance_squared(point, [-85144, 151704, -3104]))
            .unwrap();
        let backup = nav.take_sector_backup(primary).unwrap();
        assert!(GLUDIN.contains(backup));
        assert!(nav.take_sector_backup(primary).is_none());
        assert!(matches!(
            nav.route(primary, backup, SECTOR_RADIUS).unwrap(),
            Route::Found(_)
        ));
        for (from, to) in [
            ([-84837, 151988, -3129], [-84728, 152088, -3280]),
            ([-84833, 152022, -3129], [-84840, 151960, -3112]),
            ([-84828, 152018, -3129], [-84824, 151960, -3112]),
        ] {
            assert!(nav.block_exit(from, to).unwrap());
        }
        let leg = RouteLeg {
            origin: [-84828, 152018, -3129],
            waypoint: [-84856, 152024, -3112],
            next: Some([-84840, 151960, -3112]),
            source: PositionSource::Client,
        };
        let report = LegSample {
            position: [-84833, 152021, -3129],
            source: CLIENT_REPORT,
            destination: Some([-84840, 152024, -3120]),
            stalled: false,
            turn_distance: 24,
        };
        let sector = ActorSummary {
            position: [-85144, 151704, -3104],
            ..actor(0, 0, 0)
        };
        let mut run = super::super::tests::flat_navigation();
        run.navigator = Some(nav);
        assert!(matches!(
            run.evaluate_position(&leg, sector, sector, SECTOR_RADIUS, report)
                .unwrap(),
            Some(LegOutcome::Replan {
                reason: ReplanReason::TurnClearance,
                ..
            })
        ));
    }

    #[test]
    fn only_repeated_directed_failures_survive_city_target_changes() {
        let mut run = super::super::tests::flat_navigation();
        let nav = run.navigator.as_mut().unwrap();
        let from = [152, 152, 0];
        let to = [168, 152, 0];
        nav.city_sectors(
            from,
            CityBounds {
                center: [152, 152],
                radius: 96,
            },
        )
        .unwrap();
        assert!(nav.block_exit(from, to).unwrap());
        nav.reset_obstacles();
        assert!(nav.can_walk(from, to).unwrap());
        assert!(nav.block_exit(from, to).unwrap());
        nav.reset_obstacles();
        assert!(!nav.can_walk(from, to).unwrap());
        assert!(nav.can_walk(to, from).unwrap());
        let other = [[136, 152, 0], [152, 168, 0], [152, 136, 0]];
        for _ in 0..2 {
            for point in other {
                nav.block_exit(from, point).unwrap();
            }
            nav.reset_obstacles();
        }
        assert!(other
            .iter()
            .any(|&point| nav.can_walk(from, point).unwrap()));
    }

    #[test]
    fn leg_timeout_requires_a_fresh_position_and_city_mode() {
        use super::super::{LegOutcome, ReplanReason, RouteLeg, CLIENT_REPORT};

        let mut run = super::super::tests::flat_navigation();
        let leg = RouteLeg {
            origin: [-82000, 151000, -3120],
            waypoint: [-82400, 151000, -3120],
            next: None,
            source: PositionSource::Client,
        };
        let target = actor(2, 2, -82460);
        let position = [-82300, 151000, -3120];
        let fresh = Some((CLIENT_REPORT, position));
        assert!(run
            .expired_leg(&leg, target, fresh, Some(position))
            .is_err());
        run.city = Some(Survey::new(GLUDIN, vec![]));
        for sample in [None, Some((CLIENT_REPORT, leg.origin))] {
            assert!(matches!(
                run.expired_leg(&leg, target, sample, Some(position)),
                Err(error) if error.starts_with(super::super::LEG_TIMEOUT_PREFIX)
            ));
        }
        assert!(matches!(
            run.expired_leg(&leg, target, fresh, Some(position)),
            Ok(LegOutcome::Replan {
                position: observed,
                reason: ReplanReason::LegTimeout,
                ..
            }) if observed == position
        ));
    }

    #[test]
    #[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
    fn gludin_door_replans_from_the_last_report_of_0_2_43() {
        use super::super::{LegOutcome, LegSample, RouteLeg, CLIENT_REPORT};

        let mut run = super::super::tests::flat_navigation();
        let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        let sectors = nav.city_sectors([-83512, 151032, -3120], GLUDIN).unwrap();
        run.city = Some(Survey::new(GLUDIN, sectors));
        nav.update_actors([[-82211, 149504, -3125]].into_iter());
        let target = ActorSummary {
            position: [-81864, 149502, -3125],
            ..actor(2, 2, -81864)
        };
        let position = [-81990, 149549, -3124];
        let next = [-81912, 149528, -3112];
        let leg = RouteLeg {
            origin: [-81946, 149696, -3129],
            waypoint: [-81992, 149544, -3112],
            next: Some(next),
            source: PositionSource::Client,
        };
        assert!(nav.can_walk(position, next).unwrap());
        assert!(!nav.can_turn(position, leg.waypoint, next).unwrap());
        run.navigator = Some(nav);
        let report = LegSample {
            position,
            source: CLIENT_REPORT,
            destination: Some([-81992, 149544, -3120]),
            stalled: false,
            turn_distance: 24,
        };
        let decision = run
            .evaluate_position(&leg, target, target, VISIT_RADIUS, report)
            .unwrap();
        let Some(LegOutcome::Replan {
            position: observed,
            reason,
            ..
        }) = decision
        else {
            panic!("Нужно пересчитать путь по первому отчёту у двери");
        };
        assert_eq!(reason.label(), "turn_clearance");
        assert_eq!(observed, position);
        let path = run
            .plan_route(observed, target, VISIT_RADIUS, 2, None, &mut |_| Ok(()))
            .unwrap();
        assert_eq!(path, [next]);
        assert!(distance_squared(next, target.position) <= u128::from(VISIT_RADIUS).pow(2));
    }

    #[test]
    fn approaching_player_counts_even_when_pawn_has_not_moved_yet() {
        use super::super::{LegOutcome, LegSample, RouteLeg, CLIENT_REPORT};

        let mut run = super::super::tests::flat_navigation();
        let origin = [152, 152, 0];
        let leg = RouteLeg {
            origin,
            waypoint: [360, 152, 0],
            next: None,
            source: PositionSource::Client,
        };
        let mut target = actor(2, 1, 400);
        target.position = [400, 152, 0];
        let current = ActorSummary {
            position: [200, 152, 0],
            ..target
        };
        let sample = LegSample {
            position: origin,
            source: CLIENT_REPORT,
            destination: None,
            stalled: false,
            turn_distance: 24,
        };
        run.city = Some(Survey::new(
            CityBounds {
                center: [152, 152],
                radius: 4096,
            },
            vec![],
        ));
        assert!(matches!(
            run.evaluate_position(&leg, target, current, VISIT_RADIUS, sample)
                .unwrap(),
            Some(LegOutcome::Arrived(..))
        ));
        run.city.as_mut().unwrap().deadline = Instant::now();
        assert!(run.next_seq().unwrap_err().starts_with("ERR-IG-025"));
    }

    #[test]
    fn disappearing_npc_does_not_cancel_player_visit_or_trigger_an_action() {
        use crate::ig_api::protocol::write_frame;
        use std::io::{self, Cursor};

        struct Snapshots(Cursor<Vec<u8>>, Vec<Vec<u8>>);

        impl Read for Snapshots {
            fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
                self.0.read(data)
            }
        }

        impl Write for Snapshots {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                if data[4..6] == 0x30u16.to_le_bytes() {
                    self.1.push(data[24..].to_vec());
                } else {
                    assert_eq!(data[4..6], 0x52u16.to_le_bytes());
                }
                Ok(data.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        // Один проходимый блок в центре города, остальные выше на 3120 единиц.
        let root =
            crate::run_log::create_run_directory(&std::env::temp_dir(), "city-visit").unwrap();
        std::fs::create_dir(root.join("geodata")).unwrap();
        let mut region = vec![0; 256 * 256 * 3];
        let block =
            ((-82000i32).div_euclid(128).rem_euclid(256) * 256 + 151000 / 128 % 256) as usize;
        region[block * 3 + 1..block * 3 + 3].copy_from_slice(&(-3120i16).to_le_bytes());
        std::fs::write(root.join("geodata/17_22.l2j"), region).unwrap();
        let snapshot = |revision: u32, selected: u32| {
            let mut data = 1u32.to_le_bytes().to_vec();
            data.extend([0; 8]);
            data.push(3);
            data.extend(1u32.to_le_bytes());
            data.extend(revision.to_le_bytes());
            data.push(1);
            let other = if revision <= 6 {
                actor(2, 2, -82016)
            } else {
                actor(3, 1, -81984)
            };
            for entry in [actor(1, 1, -82000), other] {
                data.extend(entry.id.to_le_bytes());
                data.push(entry.kind);
                data.extend([0; 6]);
                for coordinate in entry.position {
                    data.extend(coordinate.to_le_bytes());
                }
                data.extend([0; 28]);
                if entry.id == 1 {
                    data.extend(selected.to_le_bytes());
                    data.extend(1u16.to_le_bytes());
                }
            }
            data.extend([0; 2]);
            data
        };
        // Пока выбирали игрока, он сам оказался рядом. Повторного выбора,
        // взаимодействия или движения к прежним координатам быть не должно.
        for (id, kind, selected, expected) in
            [(3, 1, 3, vec![6, 0, 3, 0, 0, 0]), (0, 0, 0, vec![7, 0])]
        {
            let mut replies = Vec::new();
            let mut ack = 1u32.to_le_bytes().to_vec();
            ack.extend(6u32.to_le_bytes());
            ack.extend([0; 6]);
            write_frame(&mut replies, 0x31, 6, &ack).unwrap();
            write_frame(&mut replies, 0x53, 7, &snapshot(7, selected)).unwrap();
            let mut stream = Snapshots(Cursor::new(replies), Vec::new());
            let world = super::super::world_snapshot(&snapshot(1, 2), 1).unwrap();
            let mut run = ActionRun::new(
                &Session { id: 1, pid: 1 },
                super::super::world_snapshot(&snapshot(1, 2), 1).unwrap(),
                Some(root.clone()),
                &mut |_| Ok(()),
            )
            .unwrap();
            run.city = Some(Survey::new(GLUDIN, vec![]));
            let candidate = Candidate {
                actor: actor(id, kind, if id == 0 { -82016 } else { -82300 }),
                preview: Some(vec![[-82016, 151000, -3120]]),
            };
            assert!(!walk_to(
                &mut run,
                &mut stream,
                &world,
                candidate,
                VISIT_RADIUS,
                &mut |_| Ok(())
            )
            .unwrap());
            assert_eq!(stream.1, [expected]);
        }
        let snapshot = |revision| snapshot(revision, 0);
        let mut replies = Vec::new();
        for seq in 6..=11 {
            write_frame(&mut replies, 0x53, seq, &snapshot(seq)).unwrap();
        }
        let mut events = Vec::new();
        let mut stream = Snapshots(Cursor::new(replies), Vec::new());
        let result = tour(
            &mut stream,
            &Session { id: 1, pid: 1 },
            super::super::world_snapshot(&snapshot(1), 1).unwrap(),
            Some(root.clone()),
            |event| {
                events.push(event.to_owned());
                Ok(())
            },
        );
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(result.unwrap(), "city_tour=partial");
        assert!(stream.1.is_empty());
        assert!(events
            .iter()
            .any(|line| line.contains("reason=nearby_actor") && line.contains("city_step=1")));
        assert!(events
            .iter()
            .any(|line| line.contains("city_skipped id=2 reason=target_lost")));
        assert!(events
            .iter()
            .any(|line| line.contains("city_visited id=3 kind=1 result=close_enough")));
        assert!(events
            .last()
            .unwrap()
            .contains("seen=2 visited=1 skipped=1 sectors=1 missed_sectors=0"));
    }

    #[test]
    fn rejects_missing_map_before_sending_a_command() {
        let mut stream = std::io::Cursor::new(Vec::new());
        let error = tour(
            &mut stream,
            &Session { id: 1, pid: 1 },
            scene(),
            None,
            |_| Ok(()),
        )
        .unwrap_err();
        assert!(error.starts_with("ERR-IG-034"));
        assert!(stream.into_inner().is_empty());
    }

    #[test]
    fn passing_credits_only_visible_points_within_the_spatial_radius_once() {
        let mut nav = super::super::tests::flat_navigation().navigator.unwrap();
        let position = [552, 552, 0];
        let blocked = [600, 552, 0];
        assert!(nav.block_exit(position, blocked).unwrap());
        let mut survey = Survey::new(
            GLUDIN,
            vec![
                [360, 552, 0],
                blocked,
                [552, 616, 0],
                [552, 359, 0],
                [552, 552, 193],
            ],
        );
        let mut events = Vec::new();
        for _ in 0..2 {
            survey
                .cover_nearby(position, &mut nav, &mut |event| {
                    events.push(event.to_owned());
                    Ok(())
                })
                .unwrap();
        }
        assert_eq!(events.len(), 2);
        assert!(events.iter().all(|line| line.contains("source=passing")));
        assert_eq!(survey.passing_sectors, 2);
        assert_eq!(survey.sectors.len(), 3);
        assert!(survey.sectors.contains(&blocked));
        assert!(survey.sectors.contains(&[552, 359, 0]));
        assert!(survey.sectors.contains(&[552, 552, 193]));
        assert!(survey.visited.is_empty());
    }

    #[test]
    #[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
    fn retreat_from_the_stall_of_0_2_48_checks_the_previous_report() {
        let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        let mut survey = Survey::new(GLUDIN, Vec::new());
        let origin = [-81386, 148993, -3123];
        let back = [-81206, 149027, -3110];
        let stalled = [-81102, 149046, -3098];
        nav.city_sectors(origin, GLUDIN).unwrap();
        assert_eq!(survey.retreat_point(stalled, &mut nav).unwrap(), None);
        for point in [origin, back, stalled, stalled] {
            survey.motion.observe(1, point);
        }
        assert_eq!(survey.retreat_point(stalled, &mut nav).unwrap(), Some(back));
        nav.update_actors(std::iter::once(back));
        assert_eq!(survey.retreat_point(stalled, &mut nav).unwrap(), None);
    }

    #[test]
    #[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
    fn gludin_cart_and_buildings_of_0_2_47() {
        use super::super::{LegOutcome, LegSample, ReplanReason, RouteLeg, CLIENT_REPORT};

        let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        let points = nav.city_sectors([-84632, 150840, -3120], GLUDIN).unwrap();
        let old_goal = [-82584, 149784, -3112];
        let point = *points
            .iter()
            .find(|p| (-82904..-82264).contains(&p[0]) && (149464..150104).contains(&p[1]))
            .unwrap();
        assert_ne!(point, old_goal);
        for (x, y) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
            let edge = [point[0] + x * 96, point[1] + y * 96, point[2]];
            assert!(nav.can_walk(point, edge).unwrap());
        }
        nav.update_actors(
            [
                [-82437, 150282, -3129],
                [-82640, 150016, -3120],
                [-82032, 150160, -3127],
            ]
            .into_iter(),
        );
        let mut position = [-81894, 149949, -3129];
        let Route::Found(path) = nav.route(position, point, SECTOR_RADIUS).unwrap() else {
            panic!("Не найден обход фургона");
        };
        let old_turn = [-82536, 149944, -3112];
        assert!(!path.contains(&old_turn));
        for waypoint in path {
            assert!(nav.can_walk(position, waypoint).unwrap());
            position = waypoint;
        }
        assert!(distance_squared(position, point) <= u128::from(SECTOR_RADIUS).pow(2));
        for (npc, reason) in [
            ([-84401, 149606, -3127], "outside_start_area"),
            ([-81266, 152076, -3125], "outside_return_area"),
            ([-79559, 150661, -3043], "outside_return_area"),
        ] {
            assert_eq!(
                nav.route(position, npc, VISIT_RADIUS).unwrap(),
                Route::Unreachable
            );
            assert_eq!(nav.city_route_failure(npc).unwrap(), reason);
        }
        let mut run = super::super::tests::flat_navigation();
        run.navigator = Some(nav);
        let leg = RouteLeg {
            origin: [-82547, 150171, -3129],
            waypoint: old_turn,
            next: Some([-82504, 149816, -3112]),
            source: PositionSource::Client,
        };
        let sector = ActorSummary {
            position: old_goal,
            ..actor(0, 0, 0)
        };
        let actual = [-82536, 149982, -3129];
        let sample = LegSample {
            position: actual,
            source: CLIENT_REPORT,
            destination: Some([-82536, 149976, -3120]),
            stalled: false,
            turn_distance: 24,
        };
        assert!(
            matches!(run.evaluate_position(&leg, sector, sector, SECTOR_RADIUS, sample).unwrap(),
            Some(LegOutcome::Replan {reason: ReplanReason::TurnClearance, position, ..}) if position == actual)
        );
        assert!(matches!(
            run.navigator
                .unwrap()
                .route(actual, old_goal, SECTOR_RADIUS)
                .unwrap(),
            Route::Found(_)
        ));
    }

    #[test]
    #[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
    fn gludin_survey_checks_reachable_sectors_and_bounds() {
        let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        let mut position = [-85032, 151000, -3104];
        let outside = [-86097, 151000, -3104];
        assert!(nav.city_sectors(outside, GLUDIN).is_err());
        let points = nav.city_sectors(position, GLUDIN).unwrap();
        assert!(points.len() > 50);
        assert!(points.iter().all(|&point| GLUDIN.contains(point)));
        assert_eq!(
            nav.route(position, outside, VISIT_RADIUS).unwrap(),
            Route::Unreachable
        );
        let total = points.len();
        let mut survey = Survey::new(GLUDIN, points);
        let mut world = scene();
        world.actors.clear();
        let mut reached = 0;
        let mut missed = 0;
        let mut length = 0.0;
        let mut reversals = 0;
        survey.motion.anchor = Some(position);
        while let Some(target) = survey.next(&world, position, &mut nav).unwrap() {
            survey.step += 1;
            match nav.route(position, target.position, SECTOR_RADIUS).unwrap() {
                Route::Found(path) => {
                    for point in path {
                        assert!(GLUDIN.contains(point));
                        assert!(nav.can_walk(position, point).unwrap());
                        length += (distance_squared(position, point) as f64).sqrt();
                        if survey.motion.observe(survey.step, point).is_some() {
                            reversals += 1;
                        }
                        position = point;
                        survey
                            .cover_nearby(position, &mut nav, &mut |_| Ok(()))
                            .unwrap();
                    }
                    reached += 1;
                }
                other => {
                    println!("Пропуск {position:?} -> {:?}: {other:?}", target.position);
                    missed += 1;
                }
            }
        }
        let passing = survey.passing_sectors;
        println!("Целевых посещений {reached}, по пути {passing}, пропущено {missed}, длина {length}, разворотов {reversals}");
        assert_eq!(reached + passing, total);
        assert!(passing > 0);
        assert_eq!(missed, 0);
    }
}
