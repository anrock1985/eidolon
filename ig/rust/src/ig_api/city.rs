//! Обход доступных районов Gludin и наблюдаемых в них персонажей.

use super::NavFailure;
use super::{
    ActionRun, ActorSummary, Candidate, Evidence, Session, WalkMode, WorldSnapshot, ACTION_TIMEOUT,
    MAPPED_DISTANCE, POLL_INTERVAL,
};
use crate::navigation::{CityBounds, Navigator, Passage, Route, SECTOR_RADIUS};
use crate::world::{distance_squared, Position};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

#[path = "coverage.rs"]
mod coverage;

// Приближение по наблюдениям Pawn, а не серверная граница мирной зоны.
const GLUDIN: CityBounds = CityBounds {
    center: [-82000, 151000],
    radius: 4096,
};
const VISIT_RADIUS: u32 = 80;
const EXIT_RADIUS: u32 = 48;
pub(super) const TELEPORTED: &str = "ERR-IG-022: персонаж переместился телепортом";
pub(super) const TARGET_LOST: &str = "ERR-IG-022: цель покинула область подхода";
pub(in crate::ig_api) const TOUR_TIMEOUT: Duration = Duration::from_secs(3600);

pub(super) const TARGET_TIMEOUT: &str = "ERR-IG-036: исчерпано время подхода к персонажу";
pub(super) const SECTOR_TIMEOUT: &str = "ERR-IG-036: исчерпано время обследования района";

pub(super) struct TargetBudget {
    started: Instant,
    improved: Instant,
    goal: Position,
    closest: f64,
    pub(super) sector: bool,
    planning: Duration,
}

impl TargetBudget {
    pub(super) fn new(origin: Position, goal: Position, now: Instant) -> Self {
        Self {
            started: now,
            improved: now,
            goal,
            closest: (distance_squared(origin, goal) as f64).sqrt(),
            sector: false,
            planning: Duration::ZERO,
        }
    }

    pub(super) fn account_search(&mut self, elapsed: Duration) {
        self.planning += elapsed;
        if self.sector {
            self.improved += elapsed;
        }
    }

    // Движение по кругу не продлевает попытку. Измеряем относительно
    // начальной цели, чтобы смещение самого NPC не засчитывалось за шаг Pawn.
    pub(super) fn observe(&mut self, position: Position, crossed: bool, now: Instant) {
        let distance = (distance_squared(position, self.goal) as f64).sqrt();
        if crossed || distance + 64.0 <= self.closest {
            self.closest = self.closest.min(distance);
            self.improved = now;
        }
    }

    pub(super) fn check(
        &self,
        id: u32,
        position: Position,
        now: Instant,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        let Some(reason) = self.expired(now) else {
            return Ok(());
        };
        let elapsed_ms = now.duration_since(self.started).as_millis();
        if self.sector {
            record(&format!("event=city_sector_timeout reason={reason} position={position:?} elapsed_ms={elapsed_ms} search_ms={}", self.planning.as_millis()))?;
            return Err(SECTOR_TIMEOUT.into());
        }
        record(&format!("event=city_target_timeout id={id} reason={reason} position={position:?} elapsed_ms={elapsed_ms}"))?;
        Err(TARGET_TIMEOUT.into())
    }

    pub(super) fn expired(&self, now: Instant) -> Option<&'static str> {
        if self.sector {
            if now.duration_since(self.started) >= Duration::from_secs(180) {
                return Some("sector_limit");
            }
            return (now.saturating_duration_since(self.improved) >= super::NAVIGATION_TIMEOUT)
                .then_some("sector_no_progress");
        }
        if now.duration_since(self.started) >= super::NAVIGATION_TIMEOUT {
            Some("target_timeout")
        } else if now.duration_since(self.improved) >= Duration::from_secs(30) {
            Some("no_progress")
        } else {
            None
        }
    }
}

pub(super) struct Survey {
    pub(super) bounds: CityBounds,
    pub(super) deadline: Instant,
    pub(super) initial_exit: Option<Passage>,
    seen: HashSet<u32>,
    visited: HashSet<u32>,
    attempts: HashMap<u32, u8>,
    inaccessible: HashMap<u32, u32>,
    sectors: Vec<Position>,
    pub(super) coverage: coverage::Coverage,
    missed_sectors: usize,
    passing_sectors: usize,
    step: usize,
    motion: Motion,
    refresh_area: bool,
    reports: std::collections::VecDeque<(Position, Instant)>,
    deferred: Option<Position>,
    selection: Option<String>,
    pub(super) last_recovery: Option<Position>,
    interrupted: Option<ActorSummary>,
    postponed: Vec<Position>,
    retrying_sectors: bool,
    pub(super) trace_return: Option<(Position, Position)>,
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
    pub(super) fn reset_motion(&mut self) {
        self.reports.clear();
        self.trace_return = None;
        self.last_recovery = None;
        self.motion = Motion::default();
        self.deferred = None;
    }

    pub(super) fn threshold_return(
        &self,
        position: Position,
        nav: &mut Navigator,
    ) -> Result<Option<Position>, String> {
        let Some(&(last, time)) = self.reports.back() else {
            return Ok(None);
        };
        if last != position
            || time.elapsed() > super::LEG_STALL
            || self
                .last_recovery
                .is_some_and(|old| distance_squared(old, position) <= 96 * 96)
        {
            return Ok(None);
        }
        // Два отчёта одной команды могут попасть в один снимок. В reports
        // хранится последняя позиция опроса, в trace_return — оба отчёта.
        if let Some((point, back)) = self.trace_return {
            if point == position && nav.can_reverse_trace(position, back)? {
                return Ok(Some(back));
            }
        }
        if let Some(&(back, seen)) = self.reports.iter().rev().nth(1) {
            if time.saturating_duration_since(seen) <= super::LEG_STALL
                && nav.can_reverse_gap(position, back)?
            {
                return Ok(Some(back));
            }
        }
        for &(point, seen) in self.reports.iter().rev().skip(1) {
            if seen.elapsed() > Duration::from_secs(8) || position[2].abs_diff(point[2]) > 16 {
                break;
            }
            if nav.can_retrace_threshold(position, point)? {
                return Ok(Some(point));
            }
        }
        nav.threshold_start(position, self.bounds)
    }

    pub(super) fn retreat_point(
        &self,
        origin: Position,
        nav: &mut Navigator,
    ) -> Result<Option<Position>, String> {
        let pivot = self.motion.previous.map(|(_, point)| point);
        // У препятствия последние повороты часто слишком близки. Ищем
        // свободный обратный отрезок среди недавних фактических позиций.
        let recent = self
            .reports
            .iter()
            .rev()
            .take_while(|(_, time)| time.elapsed() <= Duration::from_secs(8))
            .map(|&(point, _)| point);
        for back in pivot.into_iter().chain(recent) {
            if (48 * 48..=512 * 512).contains(&distance_squared(origin, back))
                && nav.can_walk(origin, back)?
            {
                return Ok(Some(back));
            }
        }
        Ok(None)
    }

    pub(super) fn restore_access(
        &mut self,
        nav: &Navigator,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        // Открыться мог другой вход в ту же комнату. Доступность проверит новый поиск.
        if nav.doors.expired || nav.doors.reopened.is_some() {
            let door = nav.doors.reopened.unwrap_or_default();
            self.refresh_area = true;
            for (id, previous) in self.inaccessible.drain() {
                self.attempts.remove(&id);
                record(&format!("event=target_access_recheck id={id} door_id={door} previous_blocker={previous} recheck=required"))?;
            }
        }
        Ok(())
    }

    fn new(bounds: CityBounds, sectors: Vec<Position>) -> Self {
        Self {
            bounds,
            deadline: Instant::now() + TOUR_TIMEOUT,
            initial_exit: None,
            seen: HashSet::new(),
            visited: HashSet::new(),
            attempts: HashMap::new(),
            inaccessible: HashMap::new(),
            sectors,
            coverage: Default::default(),
            missed_sectors: 0,
            passing_sectors: 0,
            step: 0,
            motion: Motion::default(),
            refresh_area: false,
            reports: std::collections::VecDeque::with_capacity(12),
            deferred: None,
            selection: None,
            last_recovery: None,
            interrupted: None,
            postponed: Vec::new(),
            retrying_sectors: false,
            trace_return: None,
        }
    }

    pub(super) fn track_motion(
        &mut self,
        position: Position,
        target: ActorSummary,
        waypoint: Position,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        if self.reports.len() == 12 {
            self.reports.pop_front();
        }
        self.reports.push_back((position, Instant::now()));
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
        if self.initial_exit.is_some() {
            return Ok(());
        }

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
        self.coverage.scan(position, &mut self.sectors, record)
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
            .filter(|actor| {
                !self.visited.contains(&actor.id) && !self.inaccessible.contains_key(&actor.id)
            })
            .filter(|actor| self.attempts.get(&actor.id).copied().unwrap_or(0) < limit)
            .filter(|actor| {
                self.sectors.is_empty()
                    || distance_squared(position, actor.position) <= MAPPED_DISTANCE.pow(2)
            })
            .map(|actor| (*actor, actor.position, actor.id))
            .collect::<Vec<_>>();
        self.selection = None;
        self.deferred = None;
        if candidates.len() > 1 {
            let started = Instant::now();
            let goals: Vec<_> = candidates
                .iter()
                .map(|&(_, point, id)| (id, point))
                .collect();
            let choice = navigator.local_choice(position, &goals)?;
            let nearest = goals
                .iter()
                .min_by_key(|&&(id, point)| (distance_squared(position, point), id))
                .unwrap()
                .0;
            let stats = navigator.analysis_stats();
            let elapsed = started.elapsed().as_micros();
            if let Some(choice) = choice {
                let id = choice.id;
                let actor = candidates.iter().find(|entry| entry.2 == id).unwrap().0;
                self.selection = Some(format!(
                    "event=city_choice id={id} nearest={nearest} cost={} crossings={} expanded={} elapsed_us={elapsed} {stats}",
                    choice.cost, choice.crossings, choice.expanded
                ));
                *self.attempts.entry(id).or_default() += 1;
                return Ok(Some(actor));
            }
            self.selection = Some(format!(
                "event=city_choice_fallback nearest={nearest} elapsed_us={elapsed} {stats}"
            ));
        }
        if let Some((actor, deferred)) =
            self.motion
                .choose(position, VISIT_RADIUS, candidates.into_iter(), navigator)?
        {
            self.deferred = deferred;
            *self.attempts.entry(actor.id).or_default() += 1;
            return Ok(Some(actor));
        }
        navigator.update_actors(super::obstacles(world, 0));
        if let Some((index, event)) =
            self.coverage
                .choose(position, &self.sectors, &self.motion, navigator)?
        {
            self.selection = Some(event);
            return Ok(Some(ActorSummary {
                id: 0,
                kind: 0,
                position: self.sectors.swap_remove(index),
                dead: false,
                attackable: false,
            }));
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
) -> Result<bool, NavFailure> {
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
    let focus_started = Instant::now();
    if selected != desired {
        let mut evidence = Evidence::Selection {
            target: id,
            before: world.revision,
            approach: None,
            dialog: None,
            linked: None,
        };
        record(&format!(
            "event=city_focus_requested id={id} previous={selected} desired={desired}"
        ))?;
        let issued = Instant::now();
        if desired == 0 {
            run.command(stream, 7, &[], &mut evidence)?;
        } else {
            run.command(stream, 6, &desired.to_le_bytes(), &mut evidence)?;
        }
        // Выделение служит ориентиром. Не задерживаем маршрут на полный
        // таймаут действия, если сервер не подтвердил его сразу.
        // Вдали от цели подтверждение выделения может прийти уже в пути.
        // В зоне диалога сохраняем ожидание, чтобы не повторить взаимодействие.
        let distant = desired != 0 && distance_squared(origin, target.position) > 150 * 150;
        let started = Instant::now();
        let snapshot = loop {
            let snapshot = run.snapshot(stream, &mut evidence)?;
            if snapshot.target_id == desired
                || distant
                || started.elapsed() >= POLL_INTERVAL
                || evidence.confirmed_dialog(&snapshot).is_some()
            {
                break snapshot;
            }
            thread::sleep(Duration::from_millis(20));
        };
        selected = snapshot.target_id;
        origin = run.route_position.unwrap_or(snapshot.own.position);
        if run.refresh_doors(stream, &mut evidence, origin, record)? {
            candidate.check_preview_doors(run.navigator.as_ref(), origin);
        }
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
            {
                if let Some((revision, correlation)) = evidence.confirmed_dialog(&snapshot) {
                    run.steering
                        .dialogs
                        .push(issued.elapsed().as_micros() as u64);
                    record(&format!("event=city_focus_dialog id={id} revision={revision} correlation={correlation}"))?;
                    return Ok(true);
                }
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
        "event=city_focus id={id} desired={desired} selected={selected} confirmed={} elapsed_us={}",
        desired == selected,
        focus_started.elapsed().as_micros()
    ))?;
    if run.probe_before_walk(stream, origin, &mut candidate, selected, record)? {
        return Ok(true);
    }
    if run.dialog_only() && candidate.preview.as_ref().is_some_and(Vec::is_empty) {
        return Ok(false);
    }
    if run.city.as_ref().unwrap().initial_exit.is_none()
        && candidate.preview.is_none()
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
    run.interaction_target = None;
    run.navigate(stream, origin, candidate, radius, WalkMode::Route, record)?;
    Ok(run.interaction_target == Some(id))
}

// Не расходуем попытки посещения NPC, пока карта ограничена стартовой комнатой.
// Вывод относится только к исследованным выходам стартовой комнаты.
// Снимок не подтверждает отсутствие боя, поэтому автоматической команды нет.
fn recovery_reason(
    confirmed: bool,
    elapsed: Duration,
    start: Position,
    last: Option<Position>,
) -> &'static str {
    if !confirmed {
        return "exit_not_confirmed";
    }
    let Some(last) = last else {
        return "position_unknown";
    };
    if distance_squared(start, last) > 48 * 48 {
        return "away_from_start";
    }
    if elapsed < Duration::from_secs(120) {
        return "observation_short";
    }
    "isolated_start"
}

fn leave_initial_room(
    run: &mut ActionRun,
    stream: &mut (impl Read + Write),
    start: Position,
    record: &mut impl FnMut(&str) -> Result<(), String>,
) -> Result<bool, String> {
    let (exits, closed) = run.navigator.as_mut().unwrap().starting_room(start)?;
    if exits.is_empty() && closed.is_empty() {
        return Ok(true);
    }
    let count = exits.len();
    record(&format!(
        "event=city_initial_room origin={start:?} exits={count} closed_doors={closed:?}"
    ))?;
    if exits.is_empty() {
        record("event=city_initial_room_blocked")?;
        record("event=unstuck_assessment reason=known_exits_closed attempts=0 manual_only=true recommended=false")?;
        return Ok(false);
    }
    let started = Instant::now();
    let mut confirmed_blockage = true;
    for exit in exits {
        run.deadline = Instant::now() + ACTION_TIMEOUT;
        let world = run.snapshot(stream, &mut Evidence::Idle)?;
        run.update_actors(&world, 0);
        run.navigator.as_mut().unwrap().reset_obstacles();
        let candidate = Candidate {
            actor: ActorSummary {
                id: 0,
                kind: 0,
                dead: false,
                attackable: false,
                position: exit.end,
            },
            preview: None,
        };
        record(&format!(
            "event=city_exit_attempt start={:?} end={:?}",
            exit.start, exit.end
        ))?;
        run.city.as_mut().unwrap().initial_exit = Some(exit);
        let result = walk_to(run, stream, &world, candidate, EXIT_RADIUS, record);
        run.city.as_mut().unwrap().initial_exit = None;
        match result {
            Ok(_) => {
                let actual = run
                    .route_position
                    .ok_or("ERR-IG-025: нет позиции после выхода")?;
                let survey = run.city.as_mut().unwrap();
                let previous = survey.sectors.len();
                survey.sectors = run
                    .navigator
                    .as_mut()
                    .unwrap()
                    .rebuild_sectors(actual, GLUDIN)?;
                survey.passing_sectors = 0;
                record(&format!(
                    "event=city_sectors_rebuilt position={actual:?} previous={previous} sectors={}",
                    survey.sectors.len()
                ))?;
                return Ok(true);
            }
            Err(error @ (NavFailure::Unreachable(_) | NavFailure::Exhausted(_))) => {
                confirmed_blockage &= run.navigator.as_ref().unwrap().rejected_in_attempt(exit);
                record(&format!("event=city_exit_failed error={error:?}"))?;
            }
            Err(error) => {
                if matches!(error, NavFailure::Fatal(_)) {
                    record("event=city_exit_unconfirmed unstuck=false")?;
                    record("event=unstuck_assessment reason=position_unknown manual_only=true recommended=false")?;
                }
                return Err(error.into());
            }
        }
    }
    record("event=city_initial_room_blocked")?;
    let elapsed = started.elapsed();
    let last = run.route_position;
    let reason = if run.refresh_doors(stream, &mut Evidence::Idle, last.unwrap_or(start), record)? {
        "doors_changed"
    } else {
        recovery_reason(confirmed_blockage, elapsed, start, last)
    };
    let recommended = reason == "isolated_start";
    record(&format!("event=unstuck_assessment reason={reason} attempts={count} confirmed={confirmed_blockage} elapsed_ms={} start={start:?} last={last:?} manual_only=true recommended={recommended}",elapsed.as_millis()))?;
    if recommended {
        record("event=unstuck_required reason=isolated_start manual_only=true")?;
    }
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
    run.city = Some(survey);
    let mut origin = start;
    let mut progress = None;
    let result = loop {
        let result = visit_city(&mut run, stream, origin, &mut progress, &mut record);
        if !matches!(&result, Err(error) if error == TELEPORTED) {
            break result;
        }
        match run.resume_transfer(&mut record) {
            Ok(point) => origin = point,
            Err(error) => break Err(error),
        }
    };
    if let Some(nav) = run.navigator.as_mut() {
        nav.save_memory(&mut record)?;
    }
    if let Some(api) = &run.door_api {
        record(&api.summary(run.session_id, run.generation))?;
    }
    if result.is_err() {
        if let Some(city) = &mut run.city {
            city.coverage.flush(&mut record)?;
        }
        run.steering.log_latency(&mut record)?;
        navigation_stats(&run, &mut record)?;
    }
    result
}

fn risky_sector(origin: Position, goal: Position, path: &[Position]) -> bool {
    let direct = (distance_squared(origin, goal) as f64).sqrt();
    let lowest = origin[2].min(goal[2]);
    let highest = origin[2].max(goal[2]);
    let excursion = path
        .iter()
        .any(|p| p[2].abs_diff(p[2].clamp(lowest, highest)) >= 96);
    excursion && Navigator::sector_cost(origin, goal, path) > (direct * 1.65).max(1024.0)
}

impl Survey {
    pub(super) fn after_transfer(&mut self) {
        self.reset_motion();
        self.initial_exit = None;
        self.refresh_area = true;
        if let Some(active) = self.interrupted.take() {
            if active.id == 0 {
                self.sectors.push(active.position);
            } else if let Some(attempts) = self.attempts.get_mut(&active.id) {
                *attempts = attempts.saturating_sub(1);
            }
        }
    }
}

fn navigation_stats(
    run: &ActionRun,
    record: &mut impl FnMut(&str) -> Result<(), String>,
) -> Result<(), String> {
    if let Some(city) = &run.city {
        record(&city.coverage.stats())?;
        city.coverage.distribution(record)?;
    }
    let stats = &run.steering;
    let hits = run.navigator.as_ref().map_or(0, |nav| nav.cache_hits);
    record(&format!(
        "event=city_navigation_stats searches={} search_us={} previews={} cache_hits={hits} repairs={} turns={} corrections_kept={} recoveries={}",
        stats.searches, stats.search_us, stats.reused, stats.repairs, stats.turns, stats.corrections_kept, stats.recoveries
    ))
}

fn visit_city(
    run: &mut ActionRun,
    stream: &mut (impl Read + Write),
    mut start: Position,
    progress: &mut Option<(bool, usize)>,
    mut record: impl FnMut(&str) -> Result<(), String>,
) -> Result<&'static str, String> {
    if progress.is_some() {
        let world = run.snapshot(stream, &mut Evidence::Idle)?;
        start = world.own.position;
        run.route_position = Some(start);
    }
    run.sync_doors(stream, &mut Evidence::Idle, &mut record)?;
    let navigator = run
        .navigator
        .as_mut()
        .ok_or("ERR-IG-034: для обхода города нужна геодата")?;
    if GLUDIN.contains(start) && !navigator.has_start_layer(start)? {
        let world = run.snapshot(stream, &mut Evidence::Idle)?;
        start = world.own.position;
        run.refresh_doors(stream, &mut Evidence::Idle, start, &mut record)?;
        run.update_actors(&world, 0);
        let navigator = run.navigator.as_mut().unwrap();
        if !navigator.has_start_layer(start)? {
            record(&format!(
                "event=city_start_layer_missing position={start:?}"
            ))?;
            record(&format!("event=geo_anomaly_detected position={start:?}"))?;
            let back = navigator.threshold_start(start, GLUDIN)?.ok_or_else(|| {
                "ERR-IG-034: нет стартового слоя города и безопасного выхода с порога".to_string()
            })?;
            record(&format!(
                "event=geo_anomaly_classified kind=bounded_gap destination={back:?}"
            ))?;
            record(&format!(
                "event=city_start_probe origin={start:?} destination={back:?}"
            ))?;
            start = run.probe_floor(stream, start, back, &mut record)?;
            record(&format!("event=city_start_confirmed position={start:?}"))?;
        }
    }
    if progress.is_none() {
        run.city.as_mut().unwrap().sectors = run
            .navigator
            .as_mut()
            .unwrap()
            .city_sectors(start, GLUDIN)?;
        let outside = leave_initial_room(run, stream, start, &mut record)?;
        let total = run.city.as_ref().unwrap().sectors.len();
        if total == 0 {
            return Err("ERR-IG-035: нет доступных районов города".into());
        }
        record(&format!(
            "event=city_started center={:?} radius={} sectors={total}",
            GLUDIN.center, GLUDIN.radius
        ))?;
        *progress = Some((outside, total));
    }
    let (outside, total) = progress.unwrap();
    run.city
        .as_mut()
        .unwrap()
        .coverage
        .start(start, &mut record)?;
    let mut idle = false;
    let mut stalled_at = None;
    loop {
        run.city.as_mut().unwrap().interrupted = None;
        run.deadline = Instant::now() + ACTION_TIMEOUT;
        let world = run.snapshot(stream, &mut Evidence::Idle)?;
        let position = run.route_position.unwrap_or(world.own.position);
        if !GLUDIN.contains(position) {
            return Err("ERR-IG-034: персонаж за границей Gludin".into());
        }
        run.refresh_doors(stream, &mut Evidence::Idle, position, &mut record)?;
        let survey = run.city.as_mut().unwrap();
        let navigator = run.navigator.as_mut().unwrap();
        navigator.reset_obstacles();
        // При потере стартового слоя Unreachable ничего не говорит о цели.
        // До восстановления не извлекаем из очереди ни район, ни персонажа.
        if run.route_position.is_some() && !navigator.has_start_layer(position)? {
            navigator.update_actors(super::obstacles(&world, 0));
            run.recover_threshold(stream, position, &mut record)?;
            continue;
        }
        if survey.refresh_area && navigator.on_city_floor(position)? {
            let started = Instant::now();
            navigator.invalidate_doors(position)?;
            survey.refresh_area = false;
            record(&format!(
                "event=city_area_refreshed elapsed_us={}",
                started.elapsed().as_micros()
            ))?;
        }
        survey
            .coverage
            .scan(position, &mut survey.sectors, &mut record)?;
        if survey.sectors.is_empty() && !survey.postponed.is_empty() {
            survey.retrying_sectors = true;
            survey.sectors.append(&mut survey.postponed);
            record(&format!(
                "event=city_resume_sectors count={}",
                survey.sectors.len()
            ))?;
            continue;
        }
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
        survey.interrupted = Some(target);
        survey.step += 1;
        let step = survey.step;
        let attempt = survey.attempts.get(&id).copied().unwrap_or(1);
        let reason = if id == 0 {
            if survey.selection.is_some() {
                "coverage_sector"
            } else {
                "nearest_sector"
            }
        } else if attempt > 1 {
            "retry"
        } else if survey.sectors.is_empty() {
            "remaining_actor"
        } else {
            "nearby_actor"
        };
        let mut record = |event: &str| record(&format!("{event} city_step={step}"));
        if let Some(selection) = survey.selection.take() {
            record(&selection)?;
        }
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
        let survey = run.city.as_ref().unwrap();
        let navigator = run.navigator.as_mut().unwrap();
        if id == 0 {
            navigator.begin_sector(point);
        }
        let started = Instant::now();
        let mut route = navigator.route_with_passages(position, point, radius, &mut record)?;
        run.steering.searches += 1;
        let search_us = started.elapsed().as_micros();
        run.steering.search_times.push(search_us as u64);
        run.steering.search_us += search_us;
        if id != 0 && attempt == 1 && matches!(route, Route::Found(_)) {
            if let Some(entry) = navigator.deferred_entry() {
                record(&format!(
                    "event=city_entry_deferred id={id} start={:?} end={:?}",
                    entry.start, entry.end
                ))?;
                continue;
            }
        }
        if route == Route::Unreachable
            && target.kind == 2
            && !target.attackable
            && navigator.doors.blocked.get().is_none()
        {
            route = navigator.dialog_approach(position, point, false)?;
            if let Some((_, stand)) = navigator.dialog_goal {
                record(&format!(
                    "event=city_dialog_approach id={id} point={point:?} stand={stand:?}"
                ))?;
            }
        }
        let mut skip_reason = "no_route";
        record(&format!(
            "event=city_search id={id} elapsed_us={}",
            started.elapsed().as_micros()
        ))?;
        let mut dialog = false;
        let reached = match route {
            Route::Found(ref points)
                if id == 0
                    && !survey.retrying_sectors
                    && !survey.sectors.is_empty()
                    && risky_sector(position, point, points) =>
            {
                let survey = run.city.as_mut().unwrap();
                survey.postponed.push(point);
                record(&format!(
                    "event=city_sector_postponed point={point:?} reason=terrain_detour"
                ))?;
                continue;
            }
            Route::Found(ref points)
                if id == 0
                    && survey.coverage.low_gain_climb(
                        point,
                        &survey.sectors,
                        coverage::steep_rise(position, points),
                    ) =>
            {
                skip_reason = "steep_low_gain";
                record(&format!(
                    "event=city_steep_sector origin={position:?} point={point:?} rise={}",
                    coverage::steep_rise(position, points)
                ))?;
                false
            }
            Route::Found(ref points)
                if id == 0 && navigator.costly_layer_detour(position, point, points) =>
            {
                skip_reason = "layer_detour";
                record(&format!(
                    "event=city_layer_detour origin={position:?} point={point:?}"
                ))?;
                false
            }
            Route::Found(points)
                if id == 0 && Navigator::sector_detour(position, point, &points) =>
            {
                skip_reason = "excessive_detour";
                record(&format!(
                    "event=city_sector_detour origin={position:?} point={point:?}"
                ))?;
                false
            }
            Route::Found(points) if points.is_empty() && navigator.dialog_goal.is_none() => true,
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
                match walk_to(run, stream, &world, candidate, radius, &mut record) {
                    Ok(opened) => {
                        dialog = opened;
                        true
                    }
                    Err(NavFailure::Lost) => {
                        record(&format!("event=city_skipped id={id} reason=target_lost"))?;
                        continue;
                    }
                    Err(NavFailure::SectorEscaped) if id == 0 => {
                        skip_reason = "escaped";
                        false
                    }
                    Err(NavFailure::SectorTimeout) if id == 0 => {
                        skip_reason = "sector_timeout";
                        false
                    }
                    Err(NavFailure::TargetTimeout) => {
                        record(&format!("event=city_skipped id={id} reason=target_timeout"))?;
                        continue;
                    }
                    Err(error @ (NavFailure::Unreachable(_) | NavFailure::Exhausted(_))) => {
                        record(&format!("event=city_detour_failed id={id} error={error:?}"))?;
                        record(&format!(
                            "event=city_recovery_exhausted id={id} point={point:?}"
                        ))?;
                        if matches!(error, NavFailure::Exhausted(_)) {
                            let last = run.route_position.unwrap_or(position);
                            let repeated =
                                stalled_at.is_some_and(|p| distance_squared(p, last) <= 64 * 64);
                            if run.client_tick.is_some()
                                && (repeated || run.steering.trail.has_return(last))
                            {
                                let axis = usize::from(
                                    last[1].abs_diff(point[1]) > last[0].abs_diff(point[0]),
                                );
                                let exit = if repeated {
                                    run.return_or_step(stream, last, &mut record)?
                                } else {
                                    run.leave_trap(stream, last, axis, target, &mut record)?
                                };
                                skip_reason = "escaped";
                                record(&format!(
                                    "event=city_recovered position={exit:?} deferred={point:?}"
                                ))?;
                            }
                            stalled_at = Some(last);
                        }
                        false
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            Route::Unreachable => {
                if let Some(door) = navigator.doors.blocked.get().filter(|_| id != 0) {
                    run.city.as_mut().unwrap().inaccessible.insert(id, door);
                    record(&format!(
                        "event=target_access_blocked id={id} door_id={door}"
                    ))?;
                }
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
                let backup = if matches!(skip_reason, "steep_low_gain" | "escaped") {
                    None
                } else {
                    run.navigator.as_mut().unwrap().take_sector_backup(point)
                };
                if let Some(backup) = backup {
                    survey.sectors.push(backup);
                    record(&format!(
                        "event=city_sector_alternative point={point:?} backup={backup:?}"
                    ))?;
                    record(&format!(
                        "event=city_sector_retry point={point:?} backup={backup:?}"
                    ))?;
                    continue;
                }
                if skip_reason == "escaped"
                    && !survey.retrying_sectors
                    && !survey.sectors.is_empty()
                {
                    survey.postponed.push(point);
                    record(&format!(
                        "event=city_sector_postponed point={point:?} reason=escaped episode={}",
                        run.steering.recovery.id()
                    ))?;
                    continue;
                }
                survey.missed_sectors += 1;
            }
            record(&format!(
                "event=city_skipped id={id} point={point:?} reason={skip_reason}"
            ))?;
            continue;
        }
        if id == 0 {
            stalled_at = None;
            record(&format!("event=city_sector_reached point={point:?}"))?;
            continue;
        }
        stalled_at = None;
        let dialog_required = target.kind == 2 && !target.attackable;
        let opened = if dialog {
            true
        } else if target.kind == 2 && !target.attackable {
            let result = if run.dialog_only() {
                run.counter_dialog(stream, id, radius, WalkMode::Route, &mut record)
            } else {
                run.try_dialog(stream, id, radius, None, &mut record)
                    .map_err(NavFailure::from)
            };
            match result {
                Err(
                    NavFailure::TargetTimeout
                    | NavFailure::Unreachable(_)
                    | NavFailure::Exhausted(_),
                ) => {
                    record(&format!(
                        "event=city_skipped id={id} reason=dialog_retry_failed"
                    ))?;
                    continue;
                }
                Err(NavFailure::Lost) => {
                    record(&format!("event=city_skipped id={id} reason=target_lost"))?;
                    continue;
                }
                result => result?,
            }
        } else {
            false
        };
        if !opened && dialog_required {
            record(&format!(
                "event=city_skipped id={id} reason=dialog_required"
            ))?;
            continue;
        }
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
    run.city.as_mut().unwrap().coverage.flush(&mut record)?;
    let survey = run.city.take().unwrap();
    let seen = survey.seen.len();
    let visited = survey.visited.len();
    let skipped = seen - visited;
    for id in survey.seen.difference(&survey.visited) {
        let attempts = survey.attempts.get(id).copied().unwrap_or_default();
        record(&format!("event=city_unvisited id={id} attempts={attempts}"))?;
    }
    let missed = survey.missed_sectors;
    let passing = survey.passing_sectors;
    let estimated = survey.coverage.estimated();
    let summary = format!(
        "seen={seen} visited={visited} skipped={skipped} sectors={total} missed_sectors={missed} passing_sectors={passing} estimated_sectors={estimated}"
    );
    run.steering.log_latency(&mut record)?;
    navigation_stats(run, &mut record)?;
    record(&format!("event=city_finished {summary}"))?;
    println!("Gludin — посещено {visited} из {seen} обнаруженных персонажей, пропущено районов {missed} из {total}, обследовано по пути {passing}, по оценке видимости {estimated}.");
    if visited == 0 {
        return Err("ERR-IG-035: в городе не подтверждено ни одного посещения".into());
    }
    Ok(
        if outside && skipped == 0 && missed == 0 && survey.coverage.estimated() == 0 {
            "city_tour=completed"
        } else {
            "city_tour=partial"
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ig_api::protocol::write_frame;
    use std::io::{self, Cursor};

    #[test]
    fn coverage_requires_two_views_preserves_controls_and_reopens_late_sectors() {
        let mut coverage = coverage::Coverage::default();
        let mut events = Vec::new();
        let mut record = |event: &str| {
            events.push(event.to_owned());
            Ok(())
        };
        let mut sectors: Vec<_> = (0..8).map(|i| [-82000 + i * 120, 151000, -3120]).collect();
        let upper = [-82000, 151000, -3023];
        sectors.push(upper);
        let start = [-82500, 151000, -3120];
        let end = [-82180, 151000, -3120];
        coverage.start(start, &mut record).unwrap();
        for position in [start, [-82300, 151000, -3120]] {
            coverage.scan(position, &mut sectors, &mut record).unwrap();
            assert_eq!(coverage.estimated(), 0);
        }
        coverage.scan(end, &mut sectors, &mut record).unwrap();
        assert_eq!(coverage.estimated(), 7);
        assert_eq!(sectors.len(), 2);
        assert!(sectors.contains(&upper));

        let mut world = scene();
        world.actors = vec![actor(42, 2, -82000), actor(43, 3, -82000)];
        coverage.observe(&world, end);
        coverage.scan(end, &mut sectors, &mut record).unwrap();
        assert!(sectors.contains(&[-82000, 151000, -3120]));
        let remaining = sectors.len();
        world.revision += 1;
        world.actors.clear();
        coverage.observe(&world, end);
        world.revision += 1;
        world.actors.push(actor(42, 2, -82000));
        coverage.observe(&world, end);
        coverage.scan(start, &mut sectors, &mut record).unwrap();
        assert_eq!(sectors.len(), remaining);
        assert!(events.iter().any(|e| e.contains("kind=drop change=first")));
        assert!(events.iter().any(|e| e.contains("kind=npc change=removed")));
        assert!(events
            .iter()
            .any(|e| e.contains("kind=npc change=returned")));
        assert!(coverage.stats().contains("late=1"));
    }

    #[test]
    fn coverage_prefers_a_group_and_avoids_an_unnecessary_reversal() {
        let mut nav = super::super::tests::flat_navigation().navigator.unwrap();
        let mut coverage = coverage::Coverage::default();
        let mut motion = Motion::default();
        let from = [4000, 4000, 0];
        coverage.start(from, &mut |_| Ok(())).unwrap();
        let mut points = vec![[3000, 4000, 0], [5120, 4000, 0]];
        motion.observe(1, [3800, 4000, 0]);
        motion.observe(1, from);
        let choice = coverage
            .choose(from, &points, &motion, &mut nav)
            .unwrap()
            .unwrap();
        assert_eq!(choice.0, 1);
        points.extend([[2800, 4000, 0], [2600, 4000, 0]]);
        let choice = coverage
            .choose(from, &points, &motion, &mut nav)
            .unwrap()
            .unwrap();
        assert_eq!(choice.0, 0);
    }

    #[test]
    fn sector_57_of_0_2_68_rejects_the_lower_level_behind_the_guild() {
        let origin = [-81762, 152074, -3124];
        let goal = [-78760, 149800, -3168];
        let path = [
            [-81720, 151896, -3112],
            [-81720, 151624, -3112],
            [-82056, 151480, -3112],
            [-83080, 151448, -3112],
            [-84104, 150680, -3112],
            [-84504, 150296, -3112],
            [-84664, 150280, -3112],
            [-84696, 150264, -3112],
            [-84680, 150248, -3200],
            [-83656, 150232, -3360],
            [-82632, 150232, -3360],
            [-81608, 150232, -3360],
            [-80584, 150232, -3360],
            [-79560, 150232, -3360],
            [-79112, 149944, -3352],
            [-79032, 149944, -3288],
            [-78792, 149832, -3168],
        ];
        assert!(!Navigator::excessive_detour(origin, goal, &path));
        assert!(Navigator::sector_detour(origin, goal, &path));
        assert!(!Navigator::sector_detour(origin, goal, &[goal]));
        let level = [[2000, 0, 0], [4000, 0, 0]];
        let lower = [[2000, 0, -256], [4000, 0, 0]];
        assert!(
            Navigator::sector_cost([0; 3], level[1], &lower)
                > Navigator::sector_cost([0; 3], level[1], &level) + 1000.0
        );
    }

    #[test]
    fn sacks_sector_rejects_long_detour_to_another_floor_only() {
        let nav = super::super::tests::flat_navigation().navigator.unwrap();
        let from = [-83890, 153739, -3178];
        let goal = [-83864, 154264, -3360];
        let route = [[-83896, 154136, -3168], [-84536, 154216, -3256], goal];
        assert!(nav.costly_layer_detour(from, goal, &route));
        assert!(!nav.costly_layer_detour(from, goal, &[goal]));
        let same_floor = [goal[0], goal[1], from[2]];
        assert!(!nav.costly_layer_detour(from, same_floor, &[route[0], route[1], same_floor]));
    }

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
            run_dir: None,
            doors_revision: None,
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
    fn local_search_limit_preserves_the_fallback_and_the_other_candidate() {
        let mut nav = super::super::tests::flat_navigation().navigator.unwrap();
        let position = [2040, 2040, 0];
        let bounds = CityBounds {
            center: [2040, 2040],
            radius: 1600,
        };
        let sectors = nav.city_sectors(position, bounds).unwrap();
        let mut survey = Survey::new(bounds, sectors);
        let mut world = scene();
        world.actors = vec![
            ActorSummary {
                position: [3160, 2040, 0],
                ..actor(2, 2, 0)
            },
            ActorSummary {
                position: [2040, 3192, 0],
                ..actor(3, 2, 0)
            },
        ];
        assert_eq!(
            survey.next(&world, position, &mut nav).unwrap().unwrap().id,
            2
        );
        assert!(survey
            .selection
            .as_ref()
            .unwrap()
            .contains("city_choice_fallback"));
        assert!(!survey.attempts.contains_key(&3));
        survey.visited.insert(2);
        assert_eq!(
            survey.next(&world, position, &mut nav).unwrap().unwrap().id,
            3
        );
    }

    #[test]
    fn city_choice_reuses_static_edges_but_rechecks_obstacles_and_visits() {
        let mut nav = super::super::tests::flat_navigation().navigator.unwrap();
        let position = [552, 552, 0];
        let bounds = CityBounds {
            center: [552, 552],
            radius: 480,
        };
        let sectors = nav.city_sectors(position, bounds).unwrap();
        let mut survey = Survey::new(bounds, sectors);
        let mut world = scene();
        world.actors = vec![
            ActorSummary {
                position: [648, 552, 0],
                ..actor(2, 2, 0)
            },
            ActorSummary {
                position: [552, 664, 0],
                ..actor(3, 1, 0)
            },
        ];
        let initial = nav.analysis_stats();
        let first = survey.next(&world, position, &mut nav).unwrap().unwrap();
        assert_eq!(first.id, 2);
        assert_ne!(nav.analysis_stats(), initial);
        assert!(!survey.attempts.contains_key(&3));
        survey.attempts.clear();
        nav.block_exit(position, [648, 552, 0]).unwrap();
        let second = survey.next(&world, position, &mut nav).unwrap().unwrap();
        assert_eq!(second.id, 3);
        survey.visited.insert(3);
        nav.reset_obstacles();
        assert_eq!(
            survey.next(&world, position, &mut nav).unwrap().unwrap().id,
            2
        );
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
            source: WalkMode::Route,
        };
        let report = LegSample {
            position: [-84833, 152021, -3129],
            source: CLIENT_REPORT,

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
    fn sector_time_excludes_search_but_keeps_a_hard_limit() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut budget = TargetBudget::new([0; 3], [1000, 0, 0], start);
        budget.sector = true;
        budget.account_search(Duration::from_secs(24));
        assert_eq!(budget.expired(at(61)), None);
        budget.observe([100, 0, 0], false, at(65));
        budget.observe([0; 3], false, at(100));
        assert_eq!(budget.expired(at(125)), Some("sector_no_progress"));
        let mut event = String::new();
        let result = budget.check(0, [0; 3], at(125), &mut |line| {
            event = line.to_owned();
            Ok(())
        });
        assert_eq!(result.unwrap_err(), SECTOR_TIMEOUT);
        assert!(event.contains("city_sector_timeout reason=sector_no_progress"));
        assert!(event.contains("search_ms=24000"));
        budget.account_search(Duration::from_secs(80));
        assert_eq!(budget.expired(at(180)), Some("sector_limit"));
    }

    #[test]
    fn target_time_is_not_renewed_by_reversals_or_replans() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut budget = TargetBudget::new([0, 0, 0], [1000, 0, 0], start);
        budget.observe([64, 0, 0], false, at(10));
        budget.observe([0, 0, 0], false, at(20));
        budget.observe([64, 0, 0], false, at(30));
        assert_eq!(budget.expired(at(39)), None);
        assert_eq!(budget.expired(at(40)), Some("no_progress"));
        let mut moving = TargetBudget::new([0, 0, 0], [1000, 0, 0], start);
        moving.observe([0, 200, 0], true, at(25));
        moving.observe([600, 0, 0], false, at(50));
        assert_eq!(moving.expired(at(59)), None);
        assert_eq!(moving.expired(at(60)), Some("target_timeout"));
    }

    #[test]
    fn confirmed_tail_is_private_and_rechecks_occupancy() {
        let mut run = super::super::tests::flat_navigation();
        let nav = run.navigator.as_mut().unwrap();
        let start = [152, 152, 0];
        let turn = [312, 152, 0];
        let end = [312, 312, 0];
        nav.remember_route(vec![start, turn, end]);
        let lookup = |nav: &mut Navigator| {
            let mut hit = false;
            nav.route_with_passages(turn, end, 30, &mut |event| {
                hit |= event.starts_with("event=route_cache_hit");
                Ok(())
            })
            .unwrap();
            hit
        };
        assert!(lookup(nav));
        assert!(!lookup(
            super::super::tests::flat_navigation()
                .navigator
                .as_mut()
                .unwrap()
        ));
        nav.update_actors(std::iter::once([312, 232, 0]));
        assert!(!lookup(nav));
        nav.update_actors(std::iter::empty());
        assert!(lookup(nav));
    }

    #[test]
    fn umos_short_turn_uses_client_origin_without_server_destination() {
        use super::super::{LegOutcome, LegSample, ReplanReason, RouteLeg, CLIENT_REPORT};
        let mut run = super::super::tests::flat_navigation();
        run.city = Some(Survey::new(GLUDIN, vec![]));
        let leg = RouteLeg {
            origin: [-80382, 153400, -3178],
            waypoint: [-80376, 153416, -3168],
            next: Some([-80408, 153448, -3168]),
            source: WalkMode::Route,
        };
        let mut npc = actor(2, 2, -80448);
        npc.position = [-80448, 153208, -3176];
        let report = LegSample {
            position: leg.origin,
            source: CLIENT_REPORT,
            stalled: false,
            turn_distance: 24,
        };
        assert!(
            matches!(run.evaluate_position(&leg,npc,npc,80,report).unwrap(),Some(LegOutcome::Replan{position,reason:ReplanReason::TurnClearance,..}) if position==leg.origin)
        );
    }
    #[test]
    fn rounded_micro_step_does_not_wait_for_another_report() {
        use super::super::{LegOutcome, LegSample, ReplanReason, RouteLeg, CLIENT_REPORT};
        let mut run = super::super::tests::flat_navigation();
        run.city = Some(Survey::new(GLUDIN, vec![]));
        let leg = RouteLeg {
            origin: [152, 152, 0],
            waypoint: [142, 161, 0],
            next: Some([142, 256, 0]),
            source: WalkMode::Route,
        };
        let goal = actor(2, 2, -79800);
        let sample = LegSample {
            position: leg.origin,
            source: CLIENT_REPORT,

            stalled: false,
            turn_distance: 24,
        };
        assert!(matches!(
            run.evaluate_position(&leg, goal, goal, 80, sample).unwrap(),
            Some(LegOutcome::Replan {
                reason: ReplanReason::TurnClearance,
                ..
            })
        ));
    }

    #[test]
    fn short_turn_of_0_2_53_uses_fresh_correction_before_reports_stop() {
        use super::super::{LegOutcome, LegSample, ReplanReason, RouteLeg, CLIENT_REPORT};
        let mut run = super::super::tests::flat_navigation();
        run.city = Some(Survey::new(GLUDIN, vec![]));
        let leg = RouteLeg {
            origin: [-84837, 151826, -3129],
            waypoint: [-84856, 151848, -3112],
            next: Some([-84824, 151928, -3112]),
            source: WalkMode::Route,
        };
        let goal = actor(2, 2, -85019);
        let sample = LegSample {
            position: leg.origin,
            source: CLIENT_REPORT,

            stalled: false,
            turn_distance: 24,
        };
        assert!(matches!(
            run.evaluate_position(&leg, goal, goal, 80, sample).unwrap(),
            Some(LegOutcome::Replan {
                reason: ReplanReason::NoProgress,
                ..
            })
        ));
        assert_eq!(ReplanReason::PassageRejected.budget(), 10);
        assert_eq!(ReplanReason::ActorBlocking.budget(), 5);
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
            source: WalkMode::Route,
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
            source: WalkMode::Route,
        };
        assert!(nav.can_walk(position, next).unwrap());
        assert!(!nav.can_turn(position, leg.waypoint, next).unwrap());
        run.navigator = Some(nav);
        let report = LegSample {
            position,
            source: CLIENT_REPORT,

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
            source: WalkMode::Route,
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

    #[test]
    #[ignore = "Нужна локальная геодата Gludin"]
    fn closed_clan_hall_of_0_2_51_returns_once_and_skips_the_blocked_entrance() {
        replay_clan_hall(false, true);
        replay_clan_hall(true, true);
        replay_clan_hall(false, false);
    }

    #[test]
    fn turn_reserve_of_0_2_59_sends_the_next_leg_from_the_report() {
        let mut run = super::super::tests::flat_navigation();
        let bounds = CityBounds {
            center: [300, 300],
            radius: 1024,
        };
        run.city = Some(Survey::new(bounds, Vec::new()));
        let start = [152, 152, 0];
        let corner = [360, 152, 0];
        let extended = [424, 152, 0];
        let reported = [352, 152, 0];
        let finish = [360, 560, 0];
        let mut replies = Vec::new();
        hall_movement(&mut replies, 6, start, extended, 10, &[(900, reported)]);
        hall_movement(&mut replies, 8, reported, finish, 920, &[(2700, finish)]);
        let mut stream = Snapshots(Cursor::new(replies), Vec::new());
        let sector = ActorSummary {
            position: finish,
            ..actor(0, 0, 0)
        };
        run.navigate(
            &mut stream,
            start,
            Candidate {
                actor: sector,
                preview: Some(vec![corner, finish]),
            },
            SECTOR_RADIUS,
            WalkMode::Route,
            &mut |_| Ok(()),
        )
        .unwrap();
        let segment = |a: Position, b: Position| {
            a.into_iter()
                .chain(b)
                .flat_map(i32::to_le_bytes)
                .collect::<Vec<_>>()
        };
        assert_eq!(stream.1.len(), 2);
        assert!(stream.1[0].ends_with(&segment(start, extended)));
        assert!(stream.1[1].ends_with(&segment(reported, finish)));
        assert_eq!(run.steering.early, 1);
        assert_eq!(run.route_position, Some(finish));
    }
    #[test]
    fn late_dialog_of_0_2_73_does_not_repeat_action() {
        let start = [-84596, 152200, -3125];
        let mut run = super::super::tests::flat_navigation();
        run.navigator = None;
        run.snapshot_position = start;
        run.city = Some(Survey::new(GLUDIN, Vec::new()));
        let mut replies = Vec::new();
        write_frame(&mut replies, 0x53, 6, &hall_snapshot(start, 6)).unwrap();
        let mut ack = 1u32.to_le_bytes().to_vec();
        ack.extend(7u32.to_le_bytes());
        ack.extend([0; 6]);
        write_frame(&mut replies, 0x31, 7, &ack).unwrap();
        // Ответ приходит после обычного двухсекундного окна.
        for seq in 8..38 {
            write_frame(&mut replies, 0x53, seq, &hall_snapshot(start, seq)).unwrap();
        }
        let mut dialog = 1u32.to_le_bytes().to_vec();
        dialog.extend(38u32.to_le_bytes());
        dialog.extend(2u16.to_le_bytes());
        dialog.extend(32u16.to_le_bytes());
        dialog.extend(2u32.to_le_bytes());
        dialog.extend([0; 6]);
        write_frame(&mut replies, 0x40, 0, &dialog).unwrap();
        write_frame(&mut replies, 0x53, 38, &hall_snapshot(start, 38)).unwrap();
        let mut stream = Snapshots(Cursor::new(replies), Vec::new());
        let mut events = Vec::new();
        assert!(run
            .try_dialog(&mut stream, 2, 80, None, &mut |event| {
                events.push(event.to_owned());
                Ok(())
            })
            .unwrap());
        assert_eq!(stream.1.len(), 1);
        assert!(events
            .iter()
            .any(|e| e.starts_with("event=npc_dialog_pending ")));
    }

    #[test]
    fn clipped_sector_of_0_2_73_replans_without_another_report() {
        use super::super::{CorrectionHistory, LegOutcome, RouteLeg};
        let origin = [152, 280, 0];
        let leg = RouteLeg {
            origin,
            waypoint: [559, 281, 17],
            next: None,
            source: WalkMode::Route,
        };
        let actual = [408, 280, 0];
        let mut run = super::super::tests::flat_navigation();
        run.city = Some(Survey::new(
            CityBounds {
                center: [300, 300],
                radius: 1024,
            },
            Vec::new(),
        ));
        let mut replies = Vec::new();
        movement_frames(
            &mut replies,
            6,
            origin,
            leg.waypoint,
            1000,
            &[(1828, [280, 280, 0]), (2656, actual)],
            Some([415, 281, 9]),
        );
        let mut stream = Snapshots(Cursor::new(replies), Vec::new());
        let goal = ActorSummary {
            position: [719, 281, 17],
            ..actor(0, 0, 0)
        };
        let mut events = Vec::new();
        let outcome = run.walk_leg(
            &mut stream,
            &leg,
            goal,
            SECTOR_RADIUS,
            Some(&mut CorrectionHistory::default()),
            &mut |e| {
                events.push(e.to_owned());
                Ok(())
            },
        );
        assert!(
            matches!(
                outcome,
                Ok(LegOutcome::Replan {position,..}) if position == actual
            ),
            "{:?}",
            outcome.err()
        );
        assert_eq!(run.route_position, Some(actual));
        assert_eq!(stream.1.len(), 1);
    }

    #[test]
    fn slope_of_0_2_72_replans_on_the_only_fresh_report() {
        use super::super::{CorrectionHistory, LegOutcome, ReplanReason, RouteLeg};
        let origin = [280, 600, 0];
        let actual = [282, 585, -9];
        let leg = RouteLeg {
            origin,
            waypoint: [283, 211, 167],
            next: None,
            source: WalkMode::Route,
        };
        let mut run = super::super::tests::flat_navigation();
        run.city = Some(Survey::new(
            CityBounds {
                center: [300, 300],
                radius: 1024,
            },
            Vec::new(),
        ));
        let mut replies = Vec::new();
        hall_movement(
            &mut replies,
            6,
            origin,
            leg.waypoint,
            315423968,
            &[(315424296, actual)],
        );
        let mut stream = Snapshots(Cursor::new(replies), Vec::new());
        let goal = ActorSummary {
            position: leg.waypoint,
            ..actor(0, 0, 0)
        };
        let mut events = Vec::new();
        let outcome = run.walk_leg(
            &mut stream,
            &leg,
            goal,
            SECTOR_RADIUS,
            Some(&mut CorrectionHistory::default()),
            &mut |event| {
                events.push(event.to_owned());
                Ok(())
            },
        );
        assert!(
            matches!(
                outcome,
                Ok(LegOutcome::Replan {
                    position,
                    reason: ReplanReason::NoProgress,
                    ..
                }) if position == actual
            ),
            "{:?}",
            outcome.err()
        );
        assert!(events
            .iter()
            .any(|e| e.starts_with("event=route_slope_mismatch ")));
    }

    #[test]
    fn short_stop_after_turn_of_0_2_71_replans_from_the_client_pair() {
        use super::super::{CorrectionHistory, LegOutcome, ReplanReason, RouteLeg};
        // Переносим две команды шага 54 на плоскую карту, сохраняя смещения и время.
        let origin = [280, 280, 0];
        let actual = [291, 297, 0];
        let leg = RouteLeg {
            origin,
            waypoint: [527, 576, 0],
            next: None,
            source: WalkMode::Route,
        };
        let mut run = super::super::tests::flat_navigation();
        run.city = Some(Survey::new(
            CityBounds {
                center: [300, 300],
                radius: 1024,
            },
            Vec::new(),
        ));
        let mut history = CorrectionHistory::default();
        history.observe([292, 298, 13], Some(origin));
        let mut replies = Vec::new();
        hall_movement(
            &mut replies,
            6,
            origin,
            leg.waypoint,
            313895656,
            &[(313895812, actual), (313895828, actual)],
        );
        let mut stream = Snapshots(Cursor::new(replies), Vec::new());
        let goal = ActorSummary {
            position: leg.waypoint,
            ..actor(0, 0, 0)
        };
        let outcome = run.walk_leg(
            &mut stream,
            &leg,
            goal,
            SECTOR_RADIUS,
            Some(&mut history),
            &mut |_| Ok(()),
        );
        assert!(
            matches!(
                outcome,
                Ok(LegOutcome::Replan {
                    position,
                    reason: ReplanReason::NoProgress,
                    ..
                }) if position == actual
            ),
            "после двух отчётов клиент больше не присылал координаты, получено {:?}",
            outcome.err()
        );
    }

    #[test]
    fn teleport_resets_motion_and_preserves_unfinished_work() {
        let mut run = super::super::tests::flat_navigation();
        let start = [-82000, 151000, -3120];
        let point = [-82100, 151120, -3120];
        let goal = [-82300, 151200, -3120];
        let mut survey = Survey::new(GLUDIN, vec![]);
        survey.visited.insert(23);
        survey.interrupted = Some(ActorSummary {
            position: goal,
            ..actor(0, 0, 0)
        });
        survey.reports.push_back((start, Instant::now()));
        run.city = Some(survey);
        run.route_position = Some(start);
        run.client_tick = Some(12);
        let event = |revision: u32, actor: u32, position: Position| {
            let mut payload = 1u32.to_le_bytes().to_vec();
            payload.extend(revision.to_le_bytes());
            payload.extend(2u16.to_le_bytes());
            payload.extend(7u16.to_le_bytes());
            payload.extend(actor.to_le_bytes());
            payload.extend(position.into_iter().flat_map(i32::to_le_bytes));
            payload
        };
        for data in [event(1, 1, point), event(2, 8, point)] {
            run.observe(&data, &mut Evidence::Idle).unwrap();
            assert!(run.steering.teleport.is_none());
        }
        run.observe(&event(5, 1, point), &mut Evidence::Idle)
            .unwrap();
        let received = run.steering.teleport.as_ref().unwrap().received;
        run.observe(&event(5, 1, point), &mut Evidence::Idle)
            .unwrap();
        let transfer = run.steering.teleport.as_mut().unwrap();
        assert_eq!(transfer.received, received);
        assert!((10_000..=15_000).contains(&transfer.pause.as_millis()));
        transfer.received -= Duration::from_secs(16);
        let mut wire = Vec::new();
        write_frame(&mut wire, 0x53, 6, &hall_snapshot(start, 6)).unwrap();
        let mut stream = Snapshots(Cursor::new(wire), Vec::new());
        assert_eq!(run.check_teleport(), Err(TELEPORTED.into()));
        assert_eq!(run.resume_transfer(&mut |_| Ok(())), Ok(point));
        let world = run.snapshot(&mut stream, &mut Evidence::Idle).unwrap();
        assert_eq!(world.own.position, point);
        assert_eq!(run.client_tick, None);
        let survey = run.city.as_ref().unwrap();
        assert!(survey.reports.is_empty());
        assert!(survey.visited.contains(&23));
        assert_eq!(survey.sectors, [goal]);
        assert!(stream.1.is_empty());
        run.observe(&event(7, 1, [0; 3]), &mut Evidence::Idle)
            .unwrap();
        assert!(run.resume_transfer(&mut |_| Ok(())).is_err());
        assert_eq!(run.snapshot_position, point);
    }

    #[test]
    fn street_trace_requires_recent_forward_motion_at_the_same_level() {
        use super::super::{trace_continues, RouteLeg};
        let leg = RouteLeg {
            origin: [-84617, 152590, -3178],
            waypoint: [-83592, 152200, -3360],
            next: Some([-82568, 151176, -3360]),
            source: WalkMode::Route,
        };
        let back = [-84557, 152568, -3178];
        let point = [-84347, 152491, -3178];
        assert!(trace_continues(back, point, &leg, 353474796, 353476000));
        assert!(!trace_continues(point, back, &leg, 0, 1204));
        assert!(!trace_continues(back, point, &leg, 0, 10));
        assert!(!trace_continues(back, point, &leg, 0, 1501));
        assert!(!trace_continues(
            back,
            [-84347, 152491, -3360],
            &leg,
            0,
            1204
        ));
        assert!(!trace_continues(
            back,
            [-84347, 152591, -3178],
            &leg,
            0,
            1204
        ));
    }

    #[test]
    fn long_sector_detour_is_deferred_only_with_a_height_excursion() {
        let start = [-82743, 153262, -3178];
        let goal = [-80120, 149624, -3248];
        let mut route = [
            [-82824, 153928, -3168],
            [-84632, 152616, -3168],
            [-83592, 152200, -3360],
            goal,
        ];
        assert!(risky_sector(start, goal, &route));
        route[2][2] = -3178;
        assert!(!risky_sector(start, goal, &route));
        assert!(!risky_sector(start, goal, &[goal]));
    }

    #[test]
    fn only_client_updates_navigation_between_commands() {
        let mut run = super::super::tests::flat_navigation();
        let start = run.snapshot_position;
        let mut wire = Vec::new();
        let other = [800, 800, 0];
        write_frame(&mut wire, 0x53, 6, &hall_snapshot(other, 6)).unwrap();
        for (generation, id, tick, x) in [
            (1u32, 1u32, 105u64, 240i32),
            (1, 1, 104, 300),
            (2, 1, 106, 320),
            (1, 2, 107, 340),
        ] {
            let mut event = 1u32.to_le_bytes().to_vec();
            event.extend(7u32.to_le_bytes());
            event.extend(10u16.to_le_bytes());
            event.extend(generation.to_le_bytes());
            event.extend(id.to_le_bytes());
            event.extend(tick.to_le_bytes());
            for v in [x, 152, 0, 0] {
                event.extend(v.to_le_bytes());
            }
            write_frame(&mut wire, 0x40, 0, &event).unwrap();
        }
        for seq in 7..=8 {
            write_frame(&mut wire, 0x53, seq, &hall_snapshot(other, seq)).unwrap();
        }
        let mut stream = Snapshots(Cursor::new(wire), Vec::new());
        for expected in [start, [240, 152, 0], [240, 152, 0]] {
            let world = run.snapshot(&mut stream, &mut Evidence::Idle).unwrap();
            assert_eq!(world.own.position, expected);
        }
    }

    fn hall_snapshot(start: Position, seq: u32) -> Vec<u8> {
        let goal = ActorSummary {
            position: [-84596, 152253, -3125],
            ..actor(2, 2, 0)
        };
        let mut snapshot = 1u32.to_le_bytes().to_vec();
        snapshot.extend([0; 8]);
        snapshot.push(3);
        snapshot.extend(1u32.to_le_bytes());
        snapshot.extend(seq.to_le_bytes());
        snapshot.push(1);
        for entry in [
            ActorSummary {
                position: start,
                ..actor(1, 1, 0)
            },
            goal,
        ] {
            snapshot.extend(entry.id.to_le_bytes());
            snapshot.push(entry.kind);
            snapshot.extend([0; 6]);
            for v in entry.position {
                snapshot.extend(v.to_le_bytes());
            }
            snapshot.extend([0; 28]);
            if entry.id == 1 {
                snapshot.extend(0u32.to_le_bytes());
                snapshot.extend(1u16.to_le_bytes());
            }
        }
        snapshot.extend([0; 2]);

        snapshot
    }

    fn hall_movement(
        replies: &mut Vec<u8>,
        seq: u32,
        origin: Position,
        destination: Position,
        tick: u64,
        reports: &[(u64, Position)],
    ) {
        movement_frames(replies, seq, origin, destination, tick, reports, None);
    }

    fn movement_frames(
        replies: &mut Vec<u8>,
        seq: u32,
        origin: Position,
        destination: Position,
        tick: u64,
        reports: &[(u64, Position)],
        shortened: Option<Position>,
    ) {
        let mut ack = 1u32.to_le_bytes().to_vec();
        ack.extend(seq.to_le_bytes());
        ack.extend([0; 6]);
        write_frame(replies, 0x31, seq, &ack).unwrap();
        let mut event = |kind: u16, time: u64, fields: Vec<u8>| {
            let mut data = 1u32.to_le_bytes().to_vec();
            data.extend(seq.to_le_bytes());
            data.extend(kind.to_le_bytes());
            if kind == 8 {
                data.extend(seq.to_le_bytes());
            }
            if kind != 2 {
                data.extend(1u32.to_le_bytes());
                data.extend(1u32.to_le_bytes());
                data.extend(time.to_le_bytes());
            }
            data.extend(fields);
            write_frame(replies, 0x40, 0, &data).unwrap();
        };
        event(8, tick, vec![]);
        let mut observed = vec![1];
        for v in destination.into_iter().chain(origin) {
            observed.extend(v.to_le_bytes());
        }
        event(9, tick, observed);
        if let Some(end) = shortened {
            let mut moved = 5u16.to_le_bytes().to_vec();
            moved.extend(1u32.to_le_bytes());
            for value in end.into_iter().chain(origin) {
                moved.extend(value.to_le_bytes());
            }
            event(2, tick, moved);
        }
        for &(time, point) in reports {
            let fields = point
                .into_iter()
                .chain([0])
                .flat_map(i32::to_le_bytes)
                .collect();
            event(10, time, fields);
        }

        write_frame(replies, 0x53, seq + 1, &hall_snapshot(origin, seq)).unwrap();
    }

    #[test]
    #[ignore = "Нужна локальная геодата Gludin"]
    fn blocked_exit_of_0_2_52_keeps_the_room_sectors() {
        let start = [-84008, 152024, -3120];
        let outside = [-84008, 151784, -3112];
        let mut run = super::super::tests::flat_navigation();
        run.snapshot_position = start;
        let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        let sectors = nav.city_sectors(start, GLUDIN).unwrap();
        run.city = Some(Survey::new(GLUDIN, sectors.clone()));
        run.navigator = Some(nav);
        let mut replies = Vec::new();
        write_frame(&mut replies, 0x53, 6, &hall_snapshot(start, 1)).unwrap();
        hall_movement(
            &mut replies,
            7,
            start,
            outside,
            1000,
            &[(1100, start), (2800, start)],
        );
        let mut stream = Snapshots(Cursor::new(replies), Vec::new());
        let mut log = Vec::new();
        assert!(
            !leave_initial_room(&mut run, &mut stream, start, &mut |event| {
                log.push(event.to_owned());
                Ok(())
            })
            .unwrap()
        );
        assert!(log
            .iter()
            .any(|line| line.starts_with("event=unstuck_assessment")
                && line.contains("recommended=false")));
        assert!(!log.iter().any(|line| line.contains("unstuck_required")));
        assert_eq!(stream.1.len(), 1);
        assert_eq!(run.city.unwrap().sectors, sectors);
        assert!(run
            .navigator
            .unwrap()
            .initial_exits(start)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn manual_recovery_needs_confirmed_exits_time_and_position() {
        let start = [0, 0, 0];
        let assess = |confirmed, ms, last| {
            recovery_reason(confirmed, Duration::from_millis(ms), start, last)
        };
        assert_eq!(assess(true, 119999, Some(start)), "observation_short");
        assert_eq!(assess(true, 120000, Some([48, 0, 0])), "isolated_start");
        assert_eq!(assess(true, 120001, Some([49, 0, 0])), "away_from_start");
        assert_eq!(assess(false, 120001, Some(start)), "exit_not_confirmed");
        assert_eq!(assess(true, 120001, None), "position_unknown");
    }

    #[test]
    #[ignore = "Нужна локальная геодата Gludin"]
    fn isolated_start_of_0_2_52_rebuilds_only_after_confirmed_exit() {
        let start = [-84008, 152024, -3120];
        let outside = [-84008, 151784, -3112];
        let mut run = super::super::tests::flat_navigation();
        run.snapshot_position = start;
        let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        let sectors = nav.city_sectors(start, GLUDIN).unwrap();
        assert_eq!(sectors.len(), 4);
        let exits = nav.initial_exits(start).unwrap();
        assert_eq!(exits.len(), 1);
        assert_eq!(exits[0].end, outside);
        run.city = Some(Survey::new(GLUDIN, sectors));
        run.navigator = Some(nav);
        let mut replies = Vec::new();
        write_frame(&mut replies, 0x53, 6, &hall_snapshot(start, 1)).unwrap();
        hall_movement(
            &mut replies,
            7,
            start,
            outside,
            1000,
            &[(2400, [-84008, 151790, -3129])],
        );
        let mut stream = Snapshots(Cursor::new(replies), Vec::new());
        assert!(
            leave_initial_room(&mut run, &mut stream, start, &mut |event| {
                println!("{event}");
                Ok(())
            })
            .unwrap()
        );
        assert_eq!(stream.1.len(), 1);
        assert_eq!(run.city.unwrap().sectors.len(), 148);
        assert!(run
            .navigator
            .unwrap()
            .initial_exits(outside)
            .unwrap()
            .is_empty());
    }

    #[test]
    #[ignore = "Нужна локальная геодата Gludin"]
    fn closed_door_of_0_2_52_tolerates_sideways_drift() {
        replay_door(
            &[
                (225888843, [-84009, 151869, -3129]),
                (225894968, [-84008, 151869, -3129]),
            ],
            false,
            true,
        );
    }

    fn replay_clan_hall(left_corridor: bool, returned: bool) {
        let first = if left_corridor {
            [-84048, 151811, -3129]
        } else {
            [-84011, 151811, -3129]
        };
        let stopped = [-84008, 151869, -3129];
        replay_door(
            &[
                (224372437, first),
                (224373640, stopped),
                (224379343, stopped),
            ],
            left_corridor,
            returned,
        );
    }

    fn replay_door(reports: &[(u64, Position)], left_corridor: bool, returned: bool) {
        let start = [-84011, 151778, -3129];
        let stopped = [-84008, 151869, -3129];
        let end = [-84008, 152024, -3112];
        let goal = ActorSummary {
            position: [-84596, 152253, -3125],
            ..actor(2, 2, 0)
        };
        let mut run = super::super::tests::flat_navigation();
        let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        let sectors = nav.city_sectors([-84184, 150824, -3120], GLUDIN).unwrap();
        let Route::Found(points) = nav
            .route_with_passages(start, goal.position, 80, &mut |_| Ok(()))
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(points[0], end);
        assert!(!nav.can_walk(stopped, start).unwrap());
        run.city = Some(Survey::new(GLUDIN, sectors));
        run.navigator = Some(nav);
        let mut replies = Vec::new();
        hall_movement(&mut replies, 6, start, end, reports[0].0 - 100, reports);
        if !left_corridor {
            let actual = if returned {
                [-84010, 151786, -3129]
            } else {
                stopped
            };
            let tick = reports.last().unwrap().0 + 100;
            hall_movement(
                &mut replies,
                8,
                stopped,
                start,
                tick,
                &[(tick + 500, actual)],
            );
        }
        let mut stream = Snapshots(Cursor::new(replies), Vec::new());
        let mut events = Vec::new();
        let result = run.navigate(
            &mut stream,
            start,
            Candidate {
                actor: goal,
                preview: Some(points),
            },
            80,
            WalkMode::Route,
            &mut |event| {
                events.push(event.to_owned());
                Ok(())
            },
        );
        if left_corridor || !returned {
            assert!(result.is_err());
            assert_eq!(stream.1.len(), if left_corridor { 1 } else { 2 });
            assert!(!events
                .iter()
                .any(|line| line.starts_with("event=passage_rejected")
                    || line.starts_with("event=passage_return_confirmed")));
            if left_corridor {
                assert!(events
                    .iter()
                    .any(|line| line.starts_with("event=passage_return_blocked")));
            }
            return;
        }
        assert!(
            matches!(&result, Err(NavFailure::Unreachable(_))),
            "{result:?} {events:?}"
        );
        assert_eq!(stream.1.len(), 2);
        assert_eq!(run.route_position, Some([-84010, 151786, -3129]));
        for name in ["event=passage_return_confirmed", "event=passage_rejected"] {
            assert_eq!(
                events.iter().filter(|line| line.starts_with(name)).count(),
                1
            );
        }
        let nav = run.navigator.as_mut().unwrap();
        nav.reset_obstacles();
        // Новый подход может проверить единственный выход даже до истечения TTL.
        let mut retried = false;
        assert!(matches!(
            nav.route_with_passages(start, goal.position, 80, &mut |line| {
                retried |= line == "event=route_cache_retry";
                Ok(())
            })
            .unwrap(),
            Route::Found(_)
        ));
        assert!(retried);
        assert!(matches!(
            nav.route(start, [-84760, 151665, -3129], 80).unwrap(),
            Route::Found(_)
        ));
    }

    #[test]
    fn disappearing_npc_does_not_cancel_player_visit_or_trigger_an_action() {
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
    fn retreat_uses_recent_positions_when_the_pivot_is_too_close() {
        let mut run = super::super::tests::flat_navigation();
        let nav = run.navigator.as_mut().unwrap();
        let mut survey = Survey::new(GLUDIN, Vec::new());
        let start = [152, 152, 0];
        let back = [152, 296, 0];
        survey.motion.previous = Some((1, [152, 168, 0]));
        survey
            .reports
            .push_back((back, Instant::now() - Duration::from_secs(10)));
        assert_eq!(survey.retreat_point(start, nav).unwrap(), None);
        survey.reports.push_back((back, Instant::now()));
        assert_eq!(survey.retreat_point(start, nav).unwrap(), Some(back));
        nav.update_actors(std::iter::once(back));
        assert_eq!(survey.retreat_point(start, nav).unwrap(), None);
    }

    #[test]
    fn backtrack_over_two_missing_turns_keeps_batched_reports_and_partial_progress() {
        let mut run = super::super::tests::flat_navigation();
        let start = [200, 200, 128];
        let first = [280, 200, 136];
        let second = [280, 280, 136];
        let last = [360, 280, 136];
        let partial = [320, 280, 136];
        run.city = Some(Survey::new(
            CityBounds {
                center: [280, 280],
                radius: 800,
            },
            vec![start],
        ));
        let mut events = Vec::new();
        let mut log = |line: &str| {
            events.push(line.to_owned());
            Ok(())
        };
        // Имитируем сохранённые отчёты до начала восстановления.
        for (seq, origin, waypoint) in [(6, start, first), (8, first, second), (10, second, last)] {
            let mut replies = Vec::new();
            let tick = u64::from(seq) * 1000;
            hall_movement(
                &mut replies,
                seq,
                origin,
                waypoint,
                tick,
                &[(tick + 10, origin), (tick + 510, waypoint)],
            );
            let mut stream = Snapshots(Cursor::new(replies), Vec::new());
            let leg = super::super::RouteLeg {
                origin,
                waypoint,
                next: None,
                source: WalkMode::Route,
            };
            let mut evidence = run.start_leg(&mut stream, &leg, 0, &mut log).unwrap();
            run.snapshot(&mut stream, &mut evidence).unwrap();
            run.steering
                .trail
                .flush(run.navigator.as_mut().unwrap(), false, &mut log)
                .unwrap();
        }
        assert_eq!(run.route_position, Some(last));
        assert_eq!(run.steering.trail.recent_pair, Some((last, second)));
        let mut replies = Vec::new();
        for (seq, from, to) in [
            (12, last, second),
            (15, partial, second),
            (18, second, first),
            (21, first, start),
        ] {
            write_frame(&mut replies, 0x53, seq, &hall_snapshot(from, seq)).unwrap();
            let tick = u64::from(seq) * 1000;
            if seq == 12 {
                hall_movement(
                    &mut replies,
                    seq + 1,
                    from,
                    to,
                    tick,
                    &[(tick + 250, partial), (tick + 1900, partial)],
                );
            } else {
                hall_movement(&mut replies, seq + 1, from, to, tick, &[(tick + 500, to)]);
            }
        }
        let mut stream = Snapshots(Cursor::new(replies), Vec::new());
        let result = run.recover_threshold(&mut stream, last, &mut log);
        assert_eq!(result, Ok(start), "{events:?}");
        assert_eq!(stream.1.len(), 4);
        assert_eq!(run.city.unwrap().sectors, [start]);
        assert!(events
            .iter()
            .any(|e| e.starts_with("event=route_backtrack_partial ")));
        assert!(events
            .iter()
            .any(|e| e.starts_with("event=route_backtrack_completed ") && e.contains("episode=1")));
        assert!(events
            .iter()
            .filter(|e| e.starts_with("event=route_anchor "))
            .all(|e| e.contains("episode=1")));
        assert!(!events
            .iter()
            .any(|e| e.starts_with("event=recovery_progress ")));
    }

    #[test]
    fn trail_returns_through_a_corner_in_two_confirmed_steps() {
        let safe = [200, 200, 0];
        let corner = [600, 200, 0];
        let origin = [600, 600, 0];
        let mut run = super::super::tests::flat_navigation();
        let mut log = |_: &str| Ok(());
        for point in [safe, corner, origin] {
            run.steering
                .trail
                .observe(
                    run.navigator.as_mut().unwrap(),
                    point,
                    true,
                    point != safe,
                    &mut log,
                )
                .unwrap();
        }
        let mut replies = Vec::new();
        for (seq, from, to, tick) in [(6, origin, corner, 1000), (9, corner, safe, 4000)] {
            write_frame(&mut replies, 0x53, seq, &hall_snapshot(from, seq)).unwrap();
            hall_movement(&mut replies, seq + 1, from, to, tick, &[(tick + 2500, to)]);
        }
        let mut stream = Snapshots(Cursor::new(replies), Vec::new());
        assert_eq!(run.backtrack(&mut stream, origin, &mut log), Ok(safe));
        assert_eq!(stream.1.len(), 2);
    }

    #[test]
    fn no_history_uses_a_checked_side_step_and_never_credits_the_sector() {
        let mut run = super::super::tests::flat_navigation();
        let start = [520, 280, 0];
        let goal = [880, 280, 0];
        let step = [456, 280, 0];
        run.city = Some(Survey::new(
            CityBounds {
                center: [520, 280],
                radius: 800,
            },
            vec![goal],
        ));
        run.steering.local_motion.tried = vec![goal, goal];
        run.route_position = Some(start);
        run.client_tick = Some(900);
        let mut replies = Vec::new();
        write_frame(&mut replies, 0x53, 6, &hall_snapshot(start, 6)).unwrap();
        hall_movement(&mut replies, 7, start, step, 1000, &[(1410, step)]);
        let mut stream = Snapshots(Cursor::new(replies), Vec::new());
        let result = run.leave_trap(&mut stream, start, 0, actor(0, 0, 0), &mut |_| Ok(()));
        assert_eq!(result, Ok(step));
        assert_eq!(stream.1.len(), 1);
        assert_eq!(run.city.unwrap().sectors, [goal]);
    }

    #[test]
    fn exhausted_side_steps_return_to_a_confirmed_position() {
        let origin = [520, 280, 0];
        let safe = [200, 280, 0];
        let mut run = super::super::tests::flat_navigation();
        let mut events = Vec::new();
        let mut log = |line: &str| {
            events.push(line.to_owned());
            Ok(())
        };
        for point in [safe, [400, 280, 0], origin] {
            run.steering
                .trail
                .observe(
                    run.navigator.as_mut().unwrap(),
                    point,
                    true,
                    false,
                    &mut log,
                )
                .unwrap();
        }
        run.steering.local_motion.tried = vec![origin, origin];
        let mut replies = Vec::new();
        write_frame(&mut replies, 0x53, 6, &hall_snapshot(origin, 1)).unwrap();
        hall_movement(&mut replies, 7, origin, safe, 1000, &[(2000, safe)]);
        let mut stream = Snapshots(Cursor::new(replies), Vec::new());
        let result = run.leave_trap(&mut stream, origin, 0, actor(0, 0, 0), &mut log);
        assert_eq!(result, Ok(safe), "{events:?}");
        assert!(events
            .iter()
            .any(|line| line.starts_with("event=route_backtrack_completed")));
        assert_eq!(run.route_position, Some(safe));
    }

    #[test]
    #[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
    fn street_of_0_2_75_returns_at_client_height_before_resuming_the_survey() {
        let start = [-84317, 152536, -3178];
        let landing = [-84317, 152632, -3178];
        let actual = [-84317, 152628, -3178];
        let mut run = super::super::tests::flat_navigation();
        let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        nav.city_sectors([-83912, 152760, -3168], GLUDIN).unwrap();
        run.navigator = Some(nav);
        run.route_position = Some(start);
        run.client_tick = Some(3281);
        let mut survey = Survey::new(GLUDIN, vec![landing]);
        survey.reports.push_back((start, Instant::now()));
        run.city = Some(survey);

        let mut replies = Vec::new();
        hall_movement(&mut replies, 6, start, landing, 3400, &[(3900, actual)]);
        let mut stream = Snapshots(Cursor::new(replies), Vec::new());
        let mut events = Vec::new();
        let result = run.recover_threshold(&mut stream, start, &mut |event| {
            events.push(event.to_owned());
            Ok(())
        });

        assert_eq!(result, Ok(actual), "{events:?}");
        assert_eq!(run.route_position, Some(actual));
        assert_eq!(run.city.unwrap().sectors, [landing]);
        assert_eq!(stream.1.len(), 1);
        assert!(events
            .iter()
            .any(|e| e.starts_with("event=city_origin_restored ")));
    }

    #[test]
    #[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
    fn gate_of_0_2_66_keeps_progress_and_finds_a_supported_exit() {
        let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        nav.city_sectors([-84808, 151912, -3128], GLUDIN).unwrap();
        let origin = [-84569, 152478, -3178];
        let previous = [-84581, 152519, -3178];
        let actual = [-84598, 152577, -3178];
        let goal = [-84600, 152584, -3264];
        assert!(super::super::trail::advanced(origin, actual, goal));
        assert!(!super::super::trail::advanced(origin, origin, goal));
        assert!(!super::super::trail::advanced(origin, goal, goal));
        assert!(nav.observe_floor(previous, actual).unwrap());
        assert_eq!(nav.observed_waypoint(previous, goal).unwrap()[2], -3178);
        let exit = nav.lateral_exit(actual, 1, &[], None).unwrap().unwrap();
        assert!(nav.can_walk(actual, exit).unwrap(), "{exit:?}");
        assert!(nav.can_walk(exit, actual).unwrap());
        assert!(exit[1] < 152608);
        nav.forget_floor(actual).unwrap();
        assert_eq!(nav.observed_waypoint(previous, goal).unwrap(), goal);
    }

    #[test]
    fn navigation_replay_stationary_retreat_uses_another_heading() {
        replay_retreat([520, 520, 0], false);
    }

    #[test]
    fn navigation_replay_partial_retreat_uses_actual_position() {
        replay_retreat([560, 520, 0], true);
    }

    fn replay_retreat(observed: Position, partial: bool) {
        let origin = [520, 520, 0];
        let failed = [520, 584, 0];
        let back = [600, 520, 0];
        let mut run = super::super::tests::flat_navigation();
        run.city = Some(Survey::new(
            CityBounds {
                center: [520, 520],
                radius: 1024,
            },
            vec![],
        ));
        run.route_position = Some(origin);
        let mut replies = Vec::new();
        write_frame(&mut replies, 0x53, 6, &hall_snapshot(origin, 6)).unwrap();
        // Два отчёта клиента подтверждают простой даже внутри одного опроса.
        hall_movement(
            &mut replies,
            7,
            origin,
            back,
            1000,
            &[(1203, observed), (2800, observed)],
        );
        write_frame(&mut replies, 0x53, 9, &hall_snapshot(origin, 9)).unwrap();
        let mut scene = super::super::tests::flat_navigation();
        let nav = scene.navigator.as_mut().unwrap();
        nav.observe_blockage(origin, back).unwrap();
        nav.block_exit(origin, back).unwrap();
        let (step, _) = nav.escape_step(origin, &[failed, back]).unwrap().unwrap();
        assert!(step[0] < origin[0] || step[1] < origin[1]);
        hall_movement(&mut replies, 10, origin, step, 2900, &[(3600, step)]);
        let mut stream = Snapshots(Cursor::new(replies), Vec::new());
        let mut events = Vec::new();
        let result = run.recover(&mut stream, origin, Some(back), Some(failed), &mut |line| {
            events.push(line.to_owned());
            Ok(())
        });
        assert_eq!(
            result,
            Ok(if partial { observed } else { step }),
            "{events:?}"
        );
        assert_eq!(stream.1.len(), if partial { 1 } else { 2 });
        assert!(events
            .iter()
            .any(|e| e.starts_with("event=recovery_blocked")));
    }

    #[test]
    fn fourth_stop_in_navigation_interrupts_the_current_plan() {
        let origin = [280, 280, 0];
        let waypoint = [280, 376, 0];
        let mut run = super::super::tests::flat_navigation();
        let bounds = CityBounds {
            center: [280, 280],
            radius: 1024,
        };
        let goal = [72, 280, 0];
        run.city = Some(Survey::new(bounds, vec![]));
        for _ in 0..3 {
            run.steering.local_motion.failure(origin, waypoint);
        }
        let exit = run
            .navigator
            .as_mut()
            .unwrap()
            .lateral_exit(origin, 1, &[], None)
            .unwrap()
            .unwrap();
        let mut replies = Vec::new();
        hall_movement(
            &mut replies,
            6,
            origin,
            waypoint,
            1000,
            &[(1200, origin), (2800, origin)],
        );
        write_frame(&mut replies, 0x53, 8, &hall_snapshot(origin, 8)).unwrap();
        hall_movement(&mut replies, 9, origin, exit, 2900, &[(3400, exit)]);
        let mut stream = Snapshots(Cursor::new(replies), Vec::new());
        let mut events = Vec::new();
        let result = run.navigate(
            &mut stream,
            origin,
            Candidate {
                actor: ActorSummary {
                    position: goal,
                    ..actor(0, 0, 0)
                },
                preview: Some(vec![waypoint]),
            },
            SECTOR_RADIUS,
            WalkMode::Route,
            &mut |line| {
                events.push(line.to_owned());
                Ok(())
            },
        );
        assert!(
            events
                .iter()
                .any(|line| line.starts_with("event=route_escape_confirmed")),
            "{result:?} {events:?}"
        );
        assert_eq!(result, Ok(0));
        assert_eq!(stream.1.len(), 2);
        assert_eq!(run.route_position, Some(exit));
    }

    #[test]
    #[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
    fn columns_of_0_2_65_offer_an_exit_across_the_motion_axis() {
        let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        nav.city_sectors([-84088, 154200, -3176], GLUDIN).unwrap();
        for y in [151918, 151937, 151969] {
            let origin = [-84808, y, -3129];
            let exit = nav.lateral_exit(origin, 1, &[], None).unwrap().unwrap();
            assert!(exit[0] <= -84840, "{origin:?} -> {exit:?}");
            assert!(exit[1].abs_diff(y) <= 8);
            assert!(nav.has_start_layer(exit).unwrap());
            assert_ne!(
                nav.lateral_exit(origin, 1, &[exit], None).unwrap(),
                Some(exit)
            );
            assert_eq!(
                nav.lateral_exit(origin, 1, &[], Some([-84832, y, -3129]))
                    .unwrap(),
                None
            );
            nav.update_actors(std::iter::once([-84832, y, -3129]));
            assert_eq!(nav.lateral_exit(origin, 1, &[], None).unwrap(), None);
            nav.update_actors(std::iter::empty());
            assert_eq!(
                nav.lateral_exit([-84808, y, -3184], 1, &[], None)
                    .unwrap()
                    .filter(|point| point[0] < -84808),
                None
            );
        }
    }

    #[test]
    #[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
    fn columns_of_0_2_65_try_a_new_heading_after_side_steps() {
        let mut run = super::super::tests::flat_navigation();
        let origin = [-84808, 151918, -3129];
        let goal = [-85752, 151752, -3088];
        let target = ActorSummary {
            position: goal,
            ..actor(0, 0, 0)
        };
        let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        let exit = nav.lateral_exit(origin, 1, &[], None).unwrap().unwrap();
        run.navigator = Some(nav);
        run.city = Some(Survey::new(GLUDIN, vec![goal]));
        let mut replies = Vec::new();
        write_frame(&mut replies, 0x53, 6, &hall_snapshot(origin, 6)).unwrap();
        hall_movement(&mut replies, 7, origin, exit, 1000, &[(1400, exit)]);
        let mut stream = Snapshots(Cursor::new(replies), Vec::new());
        let mut events = Vec::new();
        let mut log = |line: &str| {
            events.push(line.to_owned());
            Ok(())
        };
        assert_eq!(
            run.leave_trap(&mut stream, origin, 0, target, &mut log)
                .unwrap(),
            exit
        );
        assert_eq!(run.route_position, Some(exit));
        run.steering.local_motion.tried.push(origin);
        assert_eq!(stream.1.len(), 1);
        let nav = run.navigator.as_mut().unwrap();
        let next = nav.small_exit(exit, &[exit, origin]).unwrap().unwrap();
        assert!(nav.can_walk(next, exit).unwrap());
        assert_ne!(next, origin);
        let mut replies = Vec::new();
        write_frame(&mut replies, 0x53, 9, &hall_snapshot(exit, 9)).unwrap();
        hall_movement(&mut replies, 10, exit, next, 2000, &[(2400, next)]);
        let mut stream = Snapshots(Cursor::new(replies), Vec::new());
        assert_eq!(
            run.leave_trap(&mut stream, exit, 1, target, &mut log),
            Ok(next)
        );
        assert_eq!(stream.1.len(), 1);
        assert_eq!(run.city.unwrap().sectors, [goal]);
        assert!(events
            .iter()
            .any(|line| line.starts_with("event=route_escape_confirmed")));
    }

    #[test]
    fn sacks_of_0_2_64_recognize_the_loop_before_the_short_step_times_out() {
        use super::super::{LegOutcome, LegSample, ReplanReason, RouteLeg, CLIENT_REPORT};

        let mut run = super::super::tests::flat_navigation();
        run.city = Some(Survey::new(GLUDIN, Vec::new()));
        let goal = [-84408, 154216, -3168];
        let sector = ActorSummary {
            position: goal,
            ..actor(0, 0, 0)
        };
        let leg = RouteLeg {
            origin: [-84086, 154193, -3178],
            waypoint: [-84104, 154200, -3168],
            next: Some([-84216, 154120, -3168]),
            source: WalkMode::Route,
        };
        let sample = || LegSample {
            position: leg.origin,
            source: CLIENT_REPORT,

            stalled: false,
            turn_distance: 24,
        };
        assert!(run
            .evaluate_position(&leg, sector, sector, SECTOR_RADIUS, sample())
            .unwrap()
            .is_none());
        let nav = run.navigator.as_mut().unwrap();
        nav.avoid_after_retreat([-84146, 154204, -3168]);
        // Уже на третьей попытке Pawn вернулся к тому же препятствию без продвижения.
        assert!(nav.repeated_stall([-84081, 154185, -3178], goal));
        assert!(!nav.repeated_stall([-84200, 154204, -3178], goal));
        assert!(!nav.repeated_stall([-84146, 154204, -3100], goal));
        assert!(matches!(
            run.evaluate_position(&leg, sector, sector, SECTOR_RADIUS, sample())
                .unwrap(),
            Some(LegOutcome::Replan {
                reason: ReplanReason::NoProgress,
                ..
            })
        ));
    }

    #[test]
    #[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
    fn sacks_of_0_2_64_keep_both_sides_blocked_for_the_backup() {
        let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        let start = [-84152, 154200, -3160];
        let first = [-84146, 154204, -3168];
        let second = [-84081, 154185, -3178];
        let back = [-83998, 154200, -3178];
        let goal = [-84408, 154216, -3168];
        nav.city_sectors(start, GLUDIN).unwrap();
        nav.avoid_after_retreat(first);
        nav.avoid_after_retreat(second);
        assert!(nav.can_walk(second, back).unwrap());
        let backup = nav.take_sector_backup(goal).unwrap();
        nav.reset_obstacles();
        nav.begin_sector(backup);
        assert!(!nav.actors_clear(back, second));
        assert!(!nav.actors_clear([-84250, 154204, -3168], first));
        let Route::Found(path) = nav
            .route_with_passages(back, backup, SECTOR_RADIUS, &mut |_| Ok(()))
            .unwrap()
        else {
            panic!("нет маршрута к резерву {backup:?}");
        };
        let mut last = back;
        for point in path {
            assert!(nav.actors_clear(last, point));
            last = point;
        }
        assert!(distance_squared(last, backup) <= u128::from(SECTOR_RADIUS).pow(2));
    }

    #[test]
    #[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
    fn sacks_of_0_2_63_allow_an_alternative_sector_after_retreat() {
        let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        let start = [-84151, 154221, -3178];
        let center = [-84152, 154200, -3160];
        let goal = [-84408, 154216, -3168];
        let back = [-84098, 154250, -3178];
        nav.city_sectors([-83144, 150664, -3120], GLUDIN).unwrap();
        nav.avoid_after_retreat([-84116, 154221, -3178]);
        nav.avoid_obstruction(center, true);
        let mut survey = Survey::new(GLUDIN, Vec::new());
        for point in [
            back,
            [-84116, 154221, -3178],
            [-84130, 154219, -3178],
            start,
            start,
        ] {
            survey.reports.push_back((point, Instant::now()));
        }
        assert_eq!(survey.retreat_point(start, &mut nav).unwrap(), Some(back));
        nav.block_exit(start, [-84184, 154136, -3168]).unwrap();
        let backup = nav.take_sector_backup(goal).unwrap();
        nav.reset_obstacles();
        nav.begin_sector(goal);
        assert!(nav.actors_clear(back, start));
        nav.begin_sector(backup);
        let route = nav
            .route_with_passages(back, backup, SECTOR_RADIUS, &mut |_| Ok(()))
            .unwrap();
        let Route::Found(path) = route else {
            panic!("резерв {backup:?}, результат {route:?}")
        };
        assert!(!nav.actors_clear(back, start));
        let mut last = back;
        for point in path {
            assert!(nav.actors_clear(last, point));
            last = point;
        }
        assert!(distance_squared(last, backup) <= u128::from(SECTOR_RADIUS).pow(2));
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
            source: WalkMode::Route,
        };
        let sector = ActorSummary {
            position: old_goal,
            ..actor(0, 0, 0)
        };
        let actual = [-82536, 149982, -3129];
        let sample = LegSample {
            position: actual,
            source: CLIENT_REPORT,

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
