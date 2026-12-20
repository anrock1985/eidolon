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

mod coverage;
mod districts;
mod planning;
mod players;
pub(super) mod rollback;
pub(super) const NPC_FOUND: &str = "city_npc_found";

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
pub(super) const LEG_EXPIRED: &str =
    "ERR-IG-025: отрезок к точке не подтверждён, подробности в route_leg_timeout";

pub(super) struct TargetBudget {
    started: Instant,
    improved: Instant,
    goal: Position,
    closest: f64,
    sector: bool,
    planning: Duration,
}

impl TargetBudget {
    pub(super) fn new(origin: Position, goal: Position, now: Instant, sector: bool) -> Self {
        Self {
            started: now,
            improved: now,
            goal,
            closest: (distance_squared(origin, goal) as f64).sqrt(),
            sector,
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

#[derive(Default)]
enum AreaRefresh {
    #[default]
    Idle,
    Expired(Vec<(Position, Position)>),
    Full,
}

impl AreaRefresh {
    fn request(&mut self, expired: Option<Vec<(Position, Position)>>) {
        let Some(bounds) = expired else {
            *self = Self::Full;
            return;
        };
        match self {
            Self::Idle => *self = Self::Expired(bounds),
            Self::Expired(previous) => {
                for area in bounds {
                    if !previous.contains(&area) {
                        previous.push(area);
                    }
                }
            }
            Self::Full => {}
        }
    }
}

struct LostNpc {
    lost_at: Position,
    previous: Position,
    first_visible: Option<u32>,
    stable: bool,
}

impl LostNpc {
    fn new(lost_at: Position, previous: Position) -> Self {
        Self {
            lost_at,
            previous,
            first_visible: None,
            stable: false,
        }
    }

    fn observe(&mut self, revision: u32, visible: bool) {
        if visible {
            self.stable |= *self.first_visible.get_or_insert(revision) != revision;
        } else {
            self.first_visible = None;
            self.stable = false;
        }
    }
}

pub(super) struct Survey {
    pub(super) metrics: super::movement::MotionStats,
    bounds: CityBounds,
    deadline: Instant,
    initial_exit: Option<Passage>,
    previous_timeout: Option<(u32, Passage)>,
    seen: HashSet<u32>,
    npc_positions: HashMap<u32, Position>,
    visited: HashSet<u32>,
    players: players::Encounters,
    attempts: HashMap<u32, u8>,
    expiry_retries: HashSet<(u32, u32)>,
    inaccessible: HashMap<u32, u32>,
    failed_approaches: HashMap<u32, (Position, Position, &'static str)>,
    missing_npc: Option<u32>,
    lost_npcs: HashMap<u32, LostNpc>,
    pub(super) moved_npcs: HashSet<u32>,
    pub(super) dialog_deadline: Option<Instant>,
    sectors: Vec<Position>,
    paused_at: Option<Position>,
    evaluated: HashSet<Position>,
    coverage: coverage::Coverage,
    passing_sectors: usize,
    direct_sectors: usize,
    relocations: planning::Relocations,
    step: usize,
    motion: Motion,
    refresh_area: AreaRefresh,
    reports: std::collections::VecDeque<(Position, Instant)>,
    deferred: Option<Position>,
    selection: Option<String>,
    last_recovery: Option<Position>,
    interrupted: Option<ActorSummary>,
    postponed: Vec<Position>,
    retrying_sectors: bool,
    districts: districts::Districts,
    rollback: rollback::Rollback,
    trace_return: Option<(Position, Position)>,
}

// Сохраняем направление между целями. Иначе потеряем разворот в момент
// перехода от посещённого NPC к контрольной точке или обратно.
#[derive(Default)]
struct Motion {
    anchor: Option<Position>,
    previous: Option<(usize, Position)>,
}

impl Motion {
    fn returns_to_trap(trap: Position, here: Position, first: Position, goal: Position) -> bool {
        let exit = Self {
            previous: Some((0, trap)),
            anchor: Some(here),
        };
        here[2].abs_diff(trap[2]) <= 64
            && exit.reverses(here, first)
            && exit.reverses(here, goal)
            && super::trail::xy(first, trap) < super::trail::xy(here, trap)
    }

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
    pub(super) fn reset_escape(&mut self) {
        self.rollback.clear_pending();
    }

    pub(super) fn extend_pause(&mut self, elapsed: Duration) {
        self.deadline += elapsed;
    }

    fn pending_actor(&self, actor: &ActorSummary, own: u32) -> bool {
        self.eligible(actor, own)
            && !self.lost_npcs.contains_key(&actor.id)
            && !self.visited.contains(&actor.id)
            && !self.inaccessible.contains_key(&actor.id)
            && self.attempts.get(&actor.id).copied().unwrap_or(0)
                < if (self.sectors.is_empty() || self.paused_at.is_some())
                    && self.interrupted.is_none()
                {
                    2
                } else {
                    1
                }
    }

    pub(super) fn yield_sector(&self, world: &WorldSnapshot) -> bool {
        self.initial_exit.is_none()
            && self.interrupted.is_some_and(|target| target.id == 0)
            && world
                .actors
                .iter()
                .any(|actor| actor.kind == 2 && self.pending_actor(actor, world.own.id))
    }

    pub(super) fn initial_exit(&self) -> Option<Passage> {
        self.initial_exit
    }

    pub(super) fn bounds(&self) -> CityBounds {
        self.bounds
    }

    pub(super) fn expired(&self, now: Instant) -> bool {
        now >= self.deadline
    }

    pub(super) fn active_destination(&self) -> bool {
        self.interrupted.is_some()
    }

    pub(super) fn retrying(&self) -> bool {
        self.retrying_sectors
    }

    pub(super) fn observe_progress(&mut self, world: &WorldSnapshot) {
        self.observe(world);
        self.coverage.observe(world, world.own.position);
    }

    pub(super) fn trace_return(&self) -> Option<(Position, Position)> {
        self.trace_return
    }

    pub(super) fn can_retry_exit(&self, current: Position, origin: Position) -> bool {
        self.last_recovery != Some(current) || current != origin
    }

    pub(super) fn begin_threshold_return(
        &mut self,
        position: Position,
        nav: &mut Navigator,
    ) -> Result<Option<Position>, String> {
        let back = self
            .threshold_return(position, nav)?
            .filter(|&point| nav.passage_to(point).is_none());
        if back.is_some() {
            self.last_recovery = Some(position);
        }
        Ok(back)
    }

    pub(super) fn reset_motion(&mut self) {
        self.reports.clear();
        self.trace_return = None;
        self.last_recovery = None;
        self.motion = Motion::default();
        self.deferred = None;
    }

    fn threshold_return(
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
        if let Some(door) = nav.door_access_recheck() {
            self.refresh_area.request(if door == 0 {
                Some(nav.doors().expired_bounds().unwrap_or_default())
            } else {
                None
            });
            let retry: Vec<_> = self
                .inaccessible
                .iter()
                .filter(|&(_, &previous)| nav.doors().should_recheck(previous))
                .map(|(&id, &previous)| (id, previous))
                .collect();
            if door != 0 {
                self.expiry_retries.clear();
            }
            for (id, previous) in retry {
                if door == 0 && self.failed_approaches.contains_key(&id) {
                    record(&format!("event=target_access_deferred id={id} previous_blocker={previous} reason=door_unknown"))?;
                    continue;
                }
                if door == 0 && !self.expiry_retries.insert((id, previous)) {
                    continue;
                }
                self.failed_approaches.remove(&id);
                self.inaccessible.remove(&id);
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
            metrics: Default::default(),
            initial_exit: None,
            previous_timeout: None,
            seen: HashSet::new(),
            npc_positions: HashMap::new(),
            visited: HashSet::new(),
            players: players::Encounters::default(),
            attempts: HashMap::new(),
            expiry_retries: HashSet::new(),
            inaccessible: HashMap::new(),
            failed_approaches: HashMap::new(),
            missing_npc: None,
            lost_npcs: HashMap::new(),
            moved_npcs: HashSet::new(),
            dialog_deadline: None,
            sectors,
            paused_at: None,
            evaluated: HashSet::new(),
            coverage: Default::default(),
            passing_sectors: 0,
            direct_sectors: 0,
            relocations: Default::default(),
            step: 0,
            motion: Motion::default(),
            refresh_area: AreaRefresh::Idle,
            reports: std::collections::VecDeque::with_capacity(12),
            deferred: None,
            selection: None,
            last_recovery: None,
            interrupted: None,
            postponed: Vec::new(),
            retrying_sectors: false,
            districts: Default::default(),
            rollback: Default::default(),
            trace_return: None,
        }
    }

    pub(super) fn track_motion(
        &mut self,
        position: Position,
        target: ActorSummary,
        waypoint: Position,
        trace: Option<(Position, Position)>,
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
        self.trace_return = trace.filter(|(point, _)| *point == position);
        Ok(())
    }

    fn eligible(&self, actor: &ActorSummary, own: u32) -> bool {
        actor.id != 0
            && actor.id != own
            && !actor.dead
            && matches!(actor.kind, 1 | 2)
            && !(actor.kind == 1 && self.players.ignored(actor.id))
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
                self.districts.reached(point);
                self.passing_sectors += 1;
                record(&format!(
                    "event=city_sector_reached point={point:?} source=passing position={position:?} remaining_sectors={}",
                    self.sectors.len()
                ))?;
            } else {
                index += 1;
            }
        }
        self.cover_deferred(position, navigator, record)?;
        self.passing_sectors += self.coverage.passing(position, navigator, record)?;
        self.coverage.scan(position, &mut self.sectors, record)
    }

    fn observe(&mut self, world: &WorldSnapshot) {
        self.observe_players(world);
        for (&id, lost) in &mut self.lost_npcs {
            if self.attempts.get(&id) == Some(&1) {
                let visible = world.actors.iter().any(|actor| {
                    actor.id == id
                        && actor.kind == 2
                        && !actor.dead
                        && self.bounds.contains(actor.position)
                });
                lost.observe(world.revision, visible);
            }
        }
        self.missing_npc = self
            .interrupted
            .filter(|target| target.kind == 2)
            .map(|target| target.id);
        for actor in &world.actors {
            if self.missing_npc == Some(actor.id) {
                self.missing_npc = None;
            }
            if actor.kind == 2 && self.eligible(actor, world.own.id) {
                self.seen.insert(actor.id);
                self.npc_positions.insert(actor.id, actor.position);
            } else {
                self.npc_positions.remove(&actor.id);
            }
        }
    }

    // Для неподвижного NPC истечение памяти о двери не открывает путь.
    // Смена места самого NPC или доступная позиция разговора дают новые данные.
    fn reassess_blocked_npcs(
        &mut self,
        world: &WorldSnapshot,
        position: Position,
        nav: &mut Navigator,
    ) -> Result<(), String> {
        if self.inaccessible.is_empty() {
            return Ok(());
        }
        for actor in &world.actors {
            let Some(&door) = self.inaccessible.get(&actor.id) else {
                continue;
            };
            if !self.eligible(actor, world.own.id)
                || self.expiry_retries.contains(&(actor.id, door))
            {
                continue;
            }
            let Some(&(_, point, _)) = self.failed_approaches.get(&actor.id) else {
                continue;
            };
            if super::trail::xy(point, actor.position) >= 80 * 80
                || point[2].abs_diff(actor.position[2]) > 32
                || (!actor.attackable && nav.dialog_position(position, actor.position)?)
            {
                self.expiry_retries.insert((actor.id, door));
                self.inaccessible.remove(&actor.id);
                self.failed_approaches.remove(&actor.id);
                self.attempts.remove(&actor.id);
            }
        }
        Ok(())
    }

    fn new_approach(&self, actor: &ActorSummary, from: Position) -> bool {
        self.failed_approaches
            .get(&actor.id)
            .is_none_or(|&(old, point, _)| {
                super::trail::xy(old, from) >= 320 * 320
                    || super::trail::xy(point, actor.position) >= 80 * 80
                    || point[2].abs_diff(actor.position[2]) > 32
                    || old[2].abs_diff(from[2]) > 32
            })
    }

    fn note_lost_npc(&mut self, actor: ActorSummary, position: Position) {
        if actor.kind == 2 && self.missing_npc == Some(actor.id) {
            self.lost_npcs
                .insert(actor.id, LostNpc::new(position, actor.position));
        }
    }

    fn returned_closer(&self, actor: &ActorSummary, from: Position) -> bool {
        let Some(lost) = self.lost_npcs.get(&actor.id) else {
            return false;
        };
        let distance = distance_squared(from, actor.position);
        let previous = distance_squared(lost.lost_at, lost.previous);
        // На дальней границе видимости требуется выигрыш хотя бы в 1/6.
        // Сравниваем квадраты дистанций без округления на границе.
        distance <= u128::from(VISIT_RADIUS).pow(2)
            || (lost.stable
                && super::trail::xy(from, lost.lost_at) >= 320 * 320
                && distance.isqrt() + 320 <= previous.isqrt()
                && distance * 36 <= previous * 25)
    }

    // При появлении ближнего подхода используем оставшуюся попытку
    // сразу, пока NPC ещё виден. Лимит попыток при этом не сбрасываем.
    fn closer_npc(&self, actor: &ActorSummary, from: Position, own: u32) -> bool {
        if actor.kind != 2
            || !self.eligible(actor, own)
            || self.visited.contains(&actor.id)
            || self.inaccessible.contains_key(&actor.id)
            || self.attempts.get(&actor.id) != Some(&1)
        {
            return false;
        }
        if self.lost_npcs.contains_key(&actor.id) {
            return self.returned_closer(actor, from);
        }
        self.failed_approaches
            .get(&actor.id)
            .is_some_and(|&(old, point, _)| {
                let current = super::trail::xy(from, actor.position).isqrt();
                current <= 640 && current + 320 <= super::trail::xy(old, point).isqrt()
            })
    }

    fn pause_queue(
        &mut self,
        position: Position,
        primary: Position,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        self.sectors.push(primary);
        self.interrupted = None;
        self.paused_at = Some(position);
        record(&format!(
            "event=city_queue_paused origin={position:?} primary={primary:?} reason=planning_budget remaining={} postponed={} estimated={} retry={}",
            self.sectors.len(), self.postponed.len(), self.coverage.estimated(), self.retrying_sectors
        ))
    }

    fn next_actor(
        &mut self,
        world: &WorldSnapshot,
        position: Position,
        navigator: &mut Navigator,
    ) -> Result<Option<ActorSummary>, String> {
        self.reassess_blocked_npcs(world, position, navigator)?;
        // Один повтор после исследования районов: проход мог освободиться.
        let mut candidates = world
            .actors
            .iter()
            .filter(|actor| {
                (self.pending_actor(actor, world.own.id)
                    || self.closer_npc(actor, position, world.own.id))
                    && self.new_approach(actor, position)
            })
            .map(|actor| (*actor, actor.position, actor.id))
            .collect::<Vec<_>>();
        // После отхода ближайший NPC часто ведёт в ту же ловушку.
        // Даём шанс другой цели, сохраняя единственный доступный вариант.
        if let Some(id) = self.rollback.defer_actor_once.take() {
            if candidates.len() > 1 || !self.sectors.is_empty() {
                candidates.retain(|entry| entry.2 != id);
            }
        }
        if candidates.iter().any(|entry| entry.0.kind == 2) {
            candidates.retain(|entry| entry.0.kind == 2);
        }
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
        Ok(None)
    }

    fn next(
        &mut self,
        world: &WorldSnapshot,
        position: Position,
        navigator: &mut Navigator,
    ) -> Result<Option<ActorSummary>, String> {
        if let Some(actor) = self.next_actor(world, position, navigator)? {
            return Ok(Some(actor));
        }
        if self.paused_at == Some(position) {
            return Ok(None);
        }
        self.paused_at = None;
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
        && run.navigator.as_ref().unwrap().accepts_sector_end(
            origin,
            candidate.actor.position,
            radius,
        )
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
    server: u8,
    initial: WorldSnapshot,
    release: Option<PathBuf>,
    mut record: impl FnMut(&str) -> Result<(), String>,
) -> Result<&'static str, String> {
    let start = initial.own.position;
    let mut survey = Survey::new(GLUDIN, Vec::new());
    survey.observe(&initial);
    let mut run = ActionRun::new(session, initial, release, &mut record)?;
    if let Some(nav) = &mut run.navigator {
        match nav.take_passage_timeout(server, run.own_id) {
            Ok(hint) => survey.previous_timeout = hint,
            Err(error) => record(&format!(
                "event=city_passage_hint_failed stage=load error={error:?}"
            ))?,
        }
        match nav.load_positions(server, run.own_id, start) {
            Ok(points) => {
                record(&format!(
                    "event=city_exit_hints_loaded count={}",
                    points.len()
                ))?;
                run.steering.trail.hints = points;
            }
            Err(error) => record(&format!(
                "event=city_exit_hints_failed stage=load error={error:?}"
            ))?,
        }
    }
    run.city = Some(survey);
    let mut origin = start;
    let mut progress = None;
    let result = loop {
        let result = run.with_override(stream, &mut record, |run, io, log| {
            let start = run.route_position.unwrap_or(origin);
            visit_city(run, io, start, &mut progress, log)
        });
        if !matches!(&result, Err(error) if error == TELEPORTED) {
            break result;
        }
        match run.resume_transfer(&mut record) {
            Ok(point) => origin = point,
            Err(error) => break Err(error),
        }
    };
    if let Err(error) = &result {
        record(&format!(
            "event=city_interrupted position={:?} tick={:?} error={error:?}",
            run.route_position, run.client_tick
        ))?;
    }
    if let Some(nav) = run.navigator.as_mut() {
        if let Some((id, link)) = run
            .city
            .as_ref()
            .and_then(|city| city.rollback.timed_out_passage)
        {
            match nav.save_passage_timeout(server, run.own_id, id, link) {
                Ok(saved) => record(&format!(
                    "event=city_passage_hint_saved id={id} saved={saved}"
                ))?,
                Err(error) => record(&format!(
                    "event=city_passage_hint_failed stage=save error={error:?}"
                ))?,
            }
        }
        let samples = run.steering.trail.samples.iter().map(|&(_, p)| p);
        match nav.save_positions(server, run.own_id, samples) {
            Ok(count) => record(&format!("event=city_exit_hints_saved count={count}"))?,
            Err(error) => record(&format!(
                "event=city_exit_hints_failed stage=save error={error:?}"
            ))?,
        }
        nav.save_memory(&mut record)?;
    }
    if let Some(api) = &run.door_api {
        record(&api.summary(run.session_id, run.generation))?;
    }
    if result.is_err() {
        if let Some(city) = &mut run.city {
            city.players.flush(&mut record)?;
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
    fn defer_reverse_leg(&mut self, id: u32, trap: Position) {
        if self.sectors.is_empty() {
            self.release_actor(id);
            self.rollback.defer_actor_once = Some(id);
        } else {
            // Следующий NPC может вести назад по тому же ребру. Сохраняем
            // проверку до выбора другого пути, оставляя повтор на конец обхода.
            self.rollback.recent_exit = Some(trap);
        }
    }

    // Прерванный подход остаётся в статистике, но цель снова участвует
    // в общем выборе на тех же условиях, что и до начала подхода.
    fn release_actor(&mut self, id: u32) {
        if let Some(attempts) = self.attempts.get_mut(&id) {
            *attempts = attempts.saturating_sub(1);
        }
    }

    pub(super) fn after_transfer(&mut self) {
        self.npc_positions.clear();
        self.relocations.clear_anchors();
        self.paused_at = None;
        self.reset_motion();
        self.rollback.defer_actor_once = None;
        self.rollback.recent_exit = None;
        self.initial_exit = None;
        self.expiry_retries.clear();
        self.inaccessible
            .retain(|id, _| !self.failed_approaches.contains_key(id));
        self.failed_approaches.clear();
        self.lost_npcs.clear();
        self.missing_npc = None;
        self.refresh_area = AreaRefresh::Full;
        if let Some(active) = self.interrupted.take() {
            if active.id == 0 {
                self.sectors.push(active.position);
            } else {
                self.release_actor(active.id);
            }
        }
    }
}

fn navigation_stats(
    run: &ActionRun,
    record: &mut impl FnMut(&str) -> Result<(), String>,
) -> Result<(), String> {
    if let Some(city) = &run.city {
        record(&city.relocations.stats())?;
        city.metrics.log(run.steering.search_us, record)?;
        record(&city.districts.stats())?;
        record(&city.coverage.stats())?;
        city.coverage.distribution(record)?;
    }
    let stats = &run.steering;
    let hits = run.navigator.as_ref().map_or(0, Navigator::cache_hits);
    let smoothing = run
        .navigator
        .as_ref()
        .map_or(0, |nav| nav.smoothing_retries);
    record(&format!(
        "event=city_navigation_stats searches={} search_us={} previews={} cache_hits={hits} repairs={} turns={} corrections_kept={} recoveries={} smoothing_retries={smoothing}",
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
    let mut planning = planning::Planning::default();
    loop {
        run.city.as_mut().unwrap().interrupted = None;
        run.deadline = Instant::now() + ACTION_TIMEOUT;
        let mut world = run.snapshot(stream, &mut Evidence::Idle)?;
        let position = run.route_position.unwrap_or(world.own.position);
        if !GLUDIN.contains(position) {
            return Err("ERR-IG-034: персонаж за границей Gludin".into());
        }
        run.refresh_doors(stream, &mut Evidence::Idle, position, &mut record)?;
        let survey = run.city.as_mut().unwrap();
        let navigator = run.navigator.as_mut().unwrap();
        survey.players.flush(&mut record)?;
        navigator.end_sector();
        if survey.rollback.pending.is_some() {
            run.update_actors(&world, 0);
            rollback::leave_trap(run, stream, &mut record)?;
            continue;
        }
        navigator.reset_obstacles();
        // При потере стартового слоя Unreachable ничего не говорит о цели.
        // До восстановления не извлекаем из очереди ни район, ни персонажа.
        if run.route_position.is_some() && !navigator.has_start_layer(position)? {
            navigator.update_actors(super::obstacles(&world, 0));
            run.recover_threshold(stream, position, &mut record)?;
            continue;
        }
        if run.route_position.is_some() {
            survey.relocations.observe(position);
        }
        if !matches!(survey.refresh_area, AreaRefresh::Idle) && navigator.on_city_floor(position)? {
            let started = Instant::now();
            navigator.invalidate_doors(position)?;
            let cause = std::mem::take(&mut survey.refresh_area);
            survey
                .districts
                .reopen(&mut survey.sectors, &cause, &mut record)?;
            record(&format!(
                "event=city_area_refreshed elapsed_us={}",
                started.elapsed().as_micros()
            ))?;
        }
        survey
            .districts
            .reconsider(position, &mut survey.sectors, &mut record)?;
        if survey.retrying_sectors && survey.districts.needs_view(position) {
            navigator.update_actors(super::obstacles(&world, 0));
            survey.districts.reconsider_visible(
                position,
                &mut survey.sectors,
                navigator,
                &mut record,
            )?;
        }
        survey
            .coverage
            .scan(position, &mut survey.sectors, &mut record)?;
        if survey.sectors.is_empty() && survey.coverage.estimated() > 0 {
            survey.coverage.resume_estimates(&mut survey.sectors);
            record(&format!(
                "event=city_verify_estimates count={}",
                survey.sectors.len()
            ))?;
        }
        if survey.sectors.is_empty() && !survey.postponed.is_empty() {
            survey.retrying_sectors = true;
            survey.sectors.append(&mut survey.postponed);
            record(&format!(
                "event=city_resume_sectors count={}",
                survey.sectors.len()
            ))?;
            continue;
        }
        let retries_before = navigator.smoothing_retries;
        if let Some(origin) = survey.paused_at.filter(|&origin| origin != position) {
            survey.paused_at = None;
            record(&format!(
                "event=city_queue_resumed origin={origin:?} reason=movement position={position:?}"
            ))?;
        }
        let slice = Instant::now();
        // После исчерпания бюджета нужен только ориентир для безопасного
        // выхода. Полная оценка покрытия сама запускает до трёх поисков.
        let next = if planning.exhausted_at(position) && survey.paused_at.is_none() {
            match survey.next_actor(&world, position, navigator)? {
                Some(actor) => Some(actor),
                None => {
                    let nearest = survey
                        .sectors
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, point)| distance_squared(position, **point))
                        .map(|(index, _)| index);
                    nearest.map(|index| ActorSummary {
                        id: 0,
                        kind: 0,
                        position: survey.sectors.swap_remove(index),
                        dead: false,
                        attackable: false,
                    })
                }
            }
        } else {
            survey.next(&world, position, navigator)?
        };
        let Some(mut target) = next else {
            if idle {
                if survey.paused_at == Some(position) && !survey.sectors.is_empty() {
                    navigator.update_actors(super::obstacles(&world, 0));
                    let mut relocations = std::mem::take(&mut survey.relocations);
                    let relocation =
                        relocations.choose(position, survey, &planning, navigator, &mut record);
                    survey.relocations = relocations;
                    if let Some((goal, step)) = relocation? {
                        let retry_goal = survey.postponed.contains(&goal);
                        let primary = survey.begin_relocation(goal)?;
                        planning::depart(run, stream, &world, primary, (step, None), &mut record)?;
                        let actual = run.route_position.unwrap_or(position);
                        let survey = run.city.as_mut().unwrap();
                        survey
                            .relocations
                            .finish_step(position, actual, goal, &mut record)?;
                        if distance_squared(actual, position) >= 128 * 128 {
                            survey.resume_after_relocation(actual, retry_goal, &mut record)?;
                        }
                        idle = false;
                        continue;
                    }
                }
                break;
            }
            idle = true;
            thread::sleep(POLL_INTERVAL);
            continue;
        };
        idle = false;
        let id = target.id;
        let primary = target.position;
        survey.interrupted = Some(target);
        if id != 0 {
            if let Some(origin) = survey.paused_at.take() {
                record(&format!(
                    "event=city_queue_resumed origin={origin:?} reason=actor id={id}"
                ))?;
            }
            planning = planning::Planning::default();
        }
        if id == 0 {
            planning.observe(position, &world, slice);
            if distance_squared(position, primary) <= u128::from(SECTOR_RADIUS).pow(2)
                && navigator.clear_to_target(position, primary)?
            {
                survey.districts.reached(primary);
                survey.direct_sectors += 1;
                record(&format!("event=city_sector_reached point={primary:?} source=already_here position={position:?}"))?;
                continue;
            }
            navigator.update_actors(super::obstacles(&world, 0));
            if let Some(step) = planning.check(position, primary, survey, navigator, &mut record)? {
                planning::depart(run, stream, &world, target, step, &mut record)?;
                continue;
            }
            if planning.exhausted() {
                record(&format!(
                    "event=city_local_exhausted origin={position:?} reason={}",
                    planning.pause_reason(position)
                ))?;
                survey.pause_queue(position, primary, &mut record)?;
                continue;
            }
            navigator.begin_sector(primary);
            let mut tried = survey.districts.tried(primary).unwrap_or_default().to_vec();
            let mut choices = Vec::new();
            if tried.is_empty()
                || (survey.retrying_sectors && survey.districts.has_deferred_route(primary))
            {
                choices.push(primary);
                tried.push(primary);
            }
            let candidate_started = Instant::now();
            choices.extend(navigator.sector_candidates(
                position,
                primary,
                &tried,
                6 - choices.len(),
                survey.retrying_sectors,
            )?);
            let candidate_us = candidate_started.elapsed().as_micros();
            if planning.exhausted() {
                navigator.save_sector_obstacles(primary);
                survey.sectors.push(primary);
                continue;
            }
            let before = choices.len();
            if !survey.retrying_sectors {
                planning.filter(&mut choices);
            }
            let rating_started = Instant::now();
            let choice = navigator.rated_sector(
                position,
                primary,
                &choices,
                &survey.sectors,
                survey.retrying_sectors,
                &mut record,
            )?;
            record(&format!(
                "event=city_site_evaluation primary={primary:?} candidates={} filtered={} retry={} candidate_us={candidate_us} rating_us={} total_us={} selected={:?} reason={}",
                choices.len(), before - choices.len(), survey.retrying_sectors, rating_started.elapsed().as_micros(),
                slice.elapsed().as_micros(), choice.selected, if choice.selected.is_some() { "selected" } else { choice.reason }
            ))?;
            survey.evaluated.insert(primary);
            let Some((chosen, known)) = choice.selected else {
                if !survey.retrying_sectors {
                    record(&format!(
                        "event=city_sector_expand point={primary:?} next=retry"
                    ))?;
                }
                navigator.save_sector_obstacles(primary);
                let reason = if before > choices.len() {
                    "cached_approach"
                } else if choice.reason == "unsafe_site" {
                    survey
                        .districts
                        .site_failure(primary, &choices, survey.retrying_sectors)
                } else {
                    choice.reason
                };
                survey.defer_district(primary, position, reason, &mut record)?;
                continue;
            };
            if !planning.allow_search(primary, chosen, survey.retrying_sectors, known) {
                if planning.exhausted() {
                    // Дадим обычной проверке выхода свежий снимок. Попытка
                    // маршрута ещё не началась, сохраняем и запасной вариант.
                    navigator.save_sector_obstacles(primary);
                    survey.sectors.push(primary);
                    continue;
                }
                let reason = if planning.toward_bottleneck(chosen) {
                    "shared_bottleneck"
                } else {
                    "repeated_search"
                };
                record(&format!("event=city_search_deferred origin={position:?} primary={primary:?} point={chosen:?} reason={reason}"))?;
                navigator.save_sector_obstacles(primary);
                survey.defer_district(primary, position, "unconfirmed_approach", &mut record)?;
                continue;
            }
            if survey.retrying_sectors && chosen == primary {
                survey.districts.take_deferred_route(primary);
            }
            target.position = chosen;
            survey.districts.changed += usize::from(primary != chosen);
        }
        let point = target.position;
        survey.step += 1;
        let step = survey.step;
        let pass = survey.attempts.get(&id).copied().unwrap_or(1);
        let attempt = survey.rollback.start_attempt(id, primary);
        let reason = if id == 0 {
            if survey.selection.is_some() {
                "coverage_sector"
            } else {
                "nearest_sector"
            }
        } else if pass > 1 {
            "retry"
        } else if survey.sectors.is_empty() {
            "remaining_actor"
        } else {
            "nearby_actor"
        };
        let mut record = |event: &str| record(&format!("{event} city_step={step}"));
        if target.kind == 2 {
            survey.moved_npcs.remove(&id);
            if let Some(lost) = survey.lost_npcs.remove(&id) {
                record(&format!(
                    "event=city_npc_reacquired id={id} lost_at={:?} previous={:?} origin={position:?} point={point:?} attempt={attempt} stable={} previous_distance={} distance={}",
                    lost.lost_at, lost.previous, lost.stable,
                    distance_squared(lost.lost_at, lost.previous).isqrt(), distance_squared(position, point).isqrt()
                ))?;
            }
            record(&format!(
                "event=city_actor_priority id={id} remaining_sectors={}",
                survey.sectors.len()
            ))?;
        }
        if id == 0 && primary != point {
            record(&format!("event=city_sector_alternative point={primary:?} backup={point:?} origin={position:?}"))?;
        }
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
        if let Some((_, link)) = survey.previous_timeout.filter(|(target, _)| *target == id) {
            survey.previous_timeout = None;
            navigator.defer_timed_out_passage(link);
            record(&format!(
                "event=city_passage_deferred id={id} start={:?} end={:?} reason=position_stale",
                link.start, link.end
            ))?;
        }
        run.update_actors(&world, id);
        let navigator = run.navigator.as_mut().unwrap();
        let started = Instant::now();
        let mut route = navigator.route_with_passages(position, point, radius, &mut record)?;
        run.steering.searches += 1;
        let search_us = started.elapsed().as_micros();
        let slow_sector = id == 0 && search_us >= 500_000;
        if slow_sector {
            run.city.as_mut().unwrap().metrics.slow_sectors += 1;
        }
        if search_us >= 500_000 {
            let outcome = match &route {
                Route::Found(_) => "found",
                Route::Unreachable => "unreachable",
                Route::UnknownArea => "unknown_area",
                Route::BudgetExceeded => "budget_exceeded",
            };
            let retry = run.city.as_ref().unwrap().retrying_sectors;
            record(&format!("event=city_slow_search id={id} origin={position:?} goal={point:?} search_us={search_us} outcome={outcome} retry={retry}"))?;
        }
        run.steering.search_times.push(search_us as u64);
        run.steering.search_us += search_us;
        let mut poll_us = 0;
        if id == 0 && planning::refresh_due(slice) {
            record(&format!(
                "event=city_planning_poll origin={position:?} elapsed_ms={}",
                slice.elapsed().as_millis()
            ))?;
            let poll_started = Instant::now();
            let latest = run.snapshot(stream, &mut Evidence::Idle)?;
            poll_us = poll_started.elapsed().as_micros();
            let current = run.route_position.unwrap_or(latest.own.position);
            run.update_actors(&latest, 0);
            let nav = run.navigator.as_ref().unwrap();
            let blocked = match &route {
                Route::Found(points) if planning.obstacles_changed(&latest) => {
                    std::iter::once(&position)
                        .chain(points)
                        .zip(points)
                        .any(|(&from, &to)| !nav.actors_clear(from, to))
                }
                _ => false,
            };
            let survey = run.city.as_mut().unwrap();
            if survey.yield_sector(&latest)
                || current != position
                || latest.doors_revision != world.doors_revision
                || blocked
            {
                if slow_sector {
                    survey.metrics.discarded += 1;
                    survey.metrics.rejected_us += search_us;
                }
                record(&format!("event=city_plan_discarded primary={primary:?} origin={position:?} current={current:?} blocked={blocked} search_us={search_us} poll_us={poll_us}"))?;
                run.navigator
                    .as_mut()
                    .unwrap()
                    .save_sector_obstacles(primary);
                survey.sectors.push(primary);
                survey.interrupted = None;
                continue;
            }
            world = latest;
        }
        let survey = run.city.as_mut().unwrap();
        let navigator = run.navigator.as_mut().unwrap();
        if id != 0 && pass == 1 && matches!(route, Route::Found(_)) {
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
            && navigator.blocking_door_id().is_none()
        {
            route = navigator.dialog_approach(position, point, false)?;
            if let Some((_, stand)) = navigator.dialog_goal() {
                record(&format!(
                    "event=city_dialog_approach id={id} point={point:?} stand={stand:?}"
                ))?;
            }
        }
        if id != 0 && !matches!(route, Route::Unreachable) {
            survey.failed_approaches.remove(&id);
        }
        if navigator.smoothing_retries > retries_before {
            record(&format!(
                "event=city_smoothing_retry origin={position:?} point={point:?} count={} found={}",
                navigator.smoothing_retries - retries_before,
                matches!(route, Route::Found(_))
            ))?;
        }
        let mut skip_reason = "no_route";
        record(&format!(
            "event=city_search id={id} elapsed_us={} search_us={search_us} poll_us={poll_us} selection_us={} retry={}",
            started.elapsed().as_micros(), started.duration_since(slice).as_micros(), survey.retrying_sectors
        ))?;
        let mut dialog = false;
        let mut safe = true;
        if let (0, Route::Found(points)) = (id, &route) {
            let (accepted, bottleneck) = navigator.survey_path_check(
                position,
                point,
                points,
                survey.retrying_sectors,
                &mut record,
            )?;
            safe = accepted;
            if slow_sector && !accepted {
                survey.metrics.unsafe_sectors += 1;
                survey.metrics.rejected_us += search_us;
            }
            if let Some(narrow) = bottleneck {
                planning.note_bottleneck(narrow);
            }
        }
        let reached = match route {
            Route::Found(_) if !safe => {
                skip_reason = "unsafe_approach";
                false
            }
            Route::Found(ref points)
                if id == 0
                    && !survey.retrying_sectors
                    && !survey.sectors.is_empty()
                    && risky_sector(position, point, points) =>
            {
                let survey = run.city.as_mut().unwrap();
                run.navigator
                    .as_mut()
                    .unwrap()
                    .save_sector_obstacles(primary);
                survey.defer_district(primary, position, "terrain_detour", &mut record)?;
                continue;
            }
            Route::Found(ref points)
                if id == 0
                    && !survey.retrying_sectors
                    && coverage::steep_rise(position, points) >= 192 =>
            {
                skip_reason = "steep_climb";
                record(&format!(
                    "event=city_steep_sector origin={position:?} point={point:?} rise={}",
                    coverage::steep_rise(position, points)
                ))?;
                false
            }
            Route::Found(ref points)
                if id == 0
                    && !survey.retrying_sectors
                    && navigator.costly_layer_detour(position, point, points) =>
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
            Route::Found(points)
                if target.kind != 1 && points.is_empty() && navigator.dialog_goal().is_none() =>
            {
                true
            }
            Route::Found(points) => {
                // Смена ID сама по себе не меняет направления первого отрезка.
                let survey = run.city.as_mut().unwrap();
                if let Some(trap) = survey.rollback.recent_exit.take() {
                    let alternative = world.actors.iter().any(|other| {
                        other.id != id
                            && other.kind == target.kind
                            && survey.pending_actor(other, world.own.id)
                            && survey.new_approach(other, position)
                    });
                    if let Some(&first) = points.first() {
                        if id != 0
                            && (alternative || !survey.sectors.is_empty())
                            && Motion::returns_to_trap(trap, position, first, point)
                        {
                            survey.defer_reverse_leg(id, trap);
                            record(&format!("event=recovery_route_deferred id={id} trap={trap:?} origin={position:?} first={first:?} next=alternate_route"))?;
                            continue;
                        }
                    }
                    record(&format!("event=recovery_route_selected id={id} trap={trap:?} origin={position:?} first={:?}",points.first()))?;
                }
                let candidate = Candidate {
                    actor: target,
                    preview: Some(points),
                };
                let kind = match target.kind {
                    1 => "игрок",
                    2 => "NPC",
                    _ => "район",
                };
                if id == 0 {
                    println!("Gludin #{step} — район {primary:?}, цель {point:?}");
                } else {
                    println!("Gludin #{step} — {kind} {id}, цель {point:?}");
                }
                let mut outcome = if target.kind == 1 {
                    players::challenge(run, stream, position, candidate, attempt, &mut record)
                        .map(|_| false)
                } else {
                    walk_to(run, stream, &world, candidate, radius, &mut record)
                };
                if target.kind == 1 && matches!(outcome, Err(NavFailure::Lost)) {
                    let reason = run.city.as_ref().unwrap().players.stop_reason(id);
                    record(&format!("event=city_chase_stopped id={id} reason={reason}"))?;
                    continue;
                }
                if matches!(&outcome, Err(NavFailure::Fatal(reason)) if reason == NPC_FOUND) {
                    let survey = run.city.as_mut().unwrap();
                    survey.sectors.push(primary);
                    survey.interrupted = None;
                    record(&format!(
                        "event=city_actor_priority interrupted_sector={primary:?}"
                    ))?;
                    continue;
                }
                if let Err(error) = &mut outcome {
                    if matches!(error, NavFailure::Fatal(reason) if reason == super::manual::PAUSED || reason == TELEPORTED)
                    {
                        return Err(String::from(error.clone()));
                    }
                    if rollback::recover(run, stream, target, "walk", error, &mut record)? {
                        continue;
                    }
                }
                match outcome {
                    Ok(_) if target.kind == 1 => continue,
                    Ok(opened) => {
                        dialog = opened;
                        true
                    }
                    Err(NavFailure::Lost) => {
                        run.city
                            .as_mut()
                            .unwrap()
                            .note_lost_npc(target, run.route_position.unwrap_or(position));
                        record(&format!(
                            "event=city_skipped id={id} reason=target_lost scope=attempt"
                        ))?;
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
                        record(&format!(
                            "event=city_skipped id={id} reason=target_timeout scope=attempt"
                        ))?;
                        continue;
                    }
                    Err(error @ (NavFailure::Unreachable(_) | NavFailure::Exhausted(_))) => {
                        skip_reason = if matches!(error, NavFailure::Exhausted(_)) {
                            "replan_limit"
                        } else {
                            "unreachable"
                        };
                        record(&format!("event=city_detour_failed id={id} error={error:?}"))?;
                        false
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            Route::Unreachable => {
                if let Some(door) = navigator.blocking_door_id().filter(|_| id != 0) {
                    run.city.as_mut().unwrap().inaccessible.insert(id, door);
                    record(&format!(
                        "event=target_access_blocked id={id} door_id={door}"
                    ))?;
                }
                let cause = navigator.city_route_failure(point)?;
                if target.kind == 2 && id != 0 {
                    run.city
                        .as_mut()
                        .unwrap()
                        .failed_approaches
                        .insert(id, (position, point, cause));
                }
                record(&format!(
                    "event=city_unreachable id={id} point={point:?} cause={cause}"
                ))?;
                false
            }
            Route::BudgetExceeded => {
                skip_reason = "search_limit";
                record(&format!("event=city_search_limit id={id}"))?;
                false
            }
            Route::UnknownArea => {
                record(&format!(
                    "event=city_route_unavailable id={id} point={point:?} reason=unknown_area"
                ))?;
                skip_reason = "unknown_area";
                false
            }
        };
        let actual = run.route_position.unwrap_or(position);
        let outside = id == 0
            && primary != point
            && reached
            && !run.navigator.as_ref().unwrap().same_sector(primary, actual);
        if outside {
            skip_reason = "outside_sector";
        }
        if !reached || outside {
            if id == 0 {
                let survey = run.city.as_mut().unwrap();
                run.navigator
                    .as_mut()
                    .unwrap()
                    .save_sector_obstacles(primary);
                if actual == position {
                    planning.reject(point, search_us);
                    if planning.slow() && !survey.retrying_sectors {
                        survey.defer_district(primary, actual, skip_reason, &mut record)?;
                        continue;
                    }
                }
                survey.retry_district(primary, point, actual, skip_reason, &mut record)?;
                continue;
            }
            record(&format!(
                "event=city_skipped id={id} point={point:?} reason={skip_reason} scope=attempt"
            ))?;
            continue;
        }
        if id == 0 {
            planning = planning::Planning::default();
            run.city.as_mut().unwrap().districts.reached(primary);
            run.city.as_mut().unwrap().direct_sectors += 1;
            record(&format!(
                "event=city_sector_reached point={point:?} primary={primary:?}"
            ))?;
            continue;
        }
        let dialog_required = target.kind == 2 && !target.attackable;
        let opened = if dialog {
            true
        } else if target.kind == 2 && !target.attackable {
            let mut result = if run.dialog_only() {
                run.counter_dialog(stream, id, radius, WalkMode::Route, &mut record)
            } else {
                run.city_dialog(stream, target, radius, slice, &mut record)
            };
            if matches!(result, Err(NavFailure::TargetTimeout))
                && run.city.as_ref().unwrap().moved_npcs.contains(&id)
            {
                record(&format!("event=city_skipped id={id} reason=npc_moved_out_of_range limit=target_timeout scope=attempt"))?;
                continue;
            }
            if let Err(error) = &mut result {
                if rollback::recover(run, stream, target, "dialog", error, &mut record)? {
                    continue;
                }
            }
            match result {
                Err(
                    NavFailure::TargetTimeout
                    | NavFailure::Unreachable(_)
                    | NavFailure::Exhausted(_),
                ) => {
                    record(&format!(
                        "event=city_skipped id={id} reason=dialog_approach_failed scope=attempt"
                    ))?;
                    continue;
                }
                Err(NavFailure::Lost) => {
                    let survey = run.city.as_mut().unwrap();
                    survey.note_lost_npc(target, run.route_position.unwrap_or(position));
                    let reason =
                        if survey.moved_npcs.contains(&id) && !survey.lost_npcs.contains_key(&id) {
                            "npc_moved_out_of_range"
                        } else {
                            "target_lost"
                        };
                    record(&format!(
                        "event=city_skipped id={id} reason={reason} scope=attempt"
                    ))?;
                    continue;
                }
                result => result?,
            }
        } else {
            false
        };
        if !opened && dialog_required {
            record(&format!(
                "event=city_skipped id={id} reason=dialog_required scope=attempt confirmed=false position={actual:?}"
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
            "event=city_visited id={id} kind={} result={result} visited={} attempt={attempt}",
            target.kind,
            survey.visited.len()
        ))?;
    }
    run.city.as_mut().unwrap().coverage.flush(&mut record)?;
    run.city.as_mut().unwrap().players.flush(&mut record)?;
    navigation_stats(run, &mut record)?;
    let mut survey = run.city.take().unwrap();
    let seen = survey.seen.len();
    let visited = survey.visited.len();
    let skipped = seen - visited;
    survey.report_unvisited(&mut record)?;
    let estimated = survey.coverage.estimated();
    let queued = survey.report_queue(&mut record)?;
    let missed = survey.districts.report(&mut record)? + queued;
    let unavailable = survey.districts.unavailable();
    let passing = survey.passing_sectors;
    let exploration = if queued > 0 {
        "interrupted"
    } else {
        "exhausted"
    };
    let reached = passing + survey.direct_sectors;
    let summary = format!(
        "seen={seen} visited={visited} skipped={skipped} sectors={total} missed_sectors={missed} passing_sectors={passing} estimated_sectors={estimated} unavailable_sectors={unavailable} ignored_players={} queued_sectors={queued} exploration={exploration} reached_sectors={reached}",
        survey.players.ignored_count()
    );
    run.steering.log_latency(&mut record)?;
    if queued > 0 {
        println!("Обследование прервано. В очереди осталось районов: {queued}.");
    } else {
        println!("Очередь районов обработана полностью.");
    }
    println!("Gludin — посещено {visited} из {seen} обнаруженных персонажей. Районов без подтверждения {missed} из {total}, без безопасной площадки {unavailable}, обследовано по пути {passing}, осталось проверить по оценке видимости {estimated}.");
    if visited == 0 {
        record(&format!("event=city_incomplete reason=no_visits {summary}"))?;
        return Err("ERR-IG-035: в городе не подтверждено ни одного посещения".into());
    }
    record(&format!("event=city_finished {summary}"))?;
    Ok(
        if outside && skipped == 0 && missed == 0 && estimated == 0 {
            "city_tour=completed"
        } else {
            "city_tour=partial"
        },
    )
}

impl Survey {
    fn begin_relocation(&mut self, goal: Position) -> Result<ActorSummary, String> {
        // Переносим только выбранный район. Общий исполнитель вернёт
        // его в активную очередь и при прерывании шага ради NPC.
        if let Some(index) = self.sectors.iter().position(|&point| point == goal) {
            self.sectors.swap_remove(index);
        } else if let Some(index) = self.postponed.iter().position(|&point| point == goal) {
            self.postponed.swap_remove(index);
        } else if !self.coverage.take_estimate(goal) {
            return Err("ERR-IG-035: выбранный район отсутствует в очереди обхода".into());
        }
        let primary = ActorSummary {
            id: 0,
            kind: 0,
            position: goal,
            dead: false,
            attackable: false,
        };
        self.interrupted = Some(primary);
        Ok(primary)
    }

    fn resume_after_relocation(
        &mut self,
        position: Position,
        retry_goal: bool,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        self.paused_at = None;
        let estimates = self.coverage.estimated();
        self.coverage.resume_estimates(&mut self.sectors);
        let postponed = self.postponed.len() + usize::from(retry_goal);
        if postponed > 0 {
            self.retrying_sectors = true;
            self.sectors.append(&mut self.postponed);
            record(&format!(
                "event=city_resume_sectors count={postponed} reason=relocation"
            ))?;
        }
        record(&format!("event=city_queue_resumed reason=relocation position={position:?} estimates={estimates} postponed={postponed} remaining={}", self.sectors.len()))
    }

    fn report_queue(
        &mut self,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<usize, String> {
        let Some(origin) = self.paused_at else {
            return Ok(0);
        };
        let mut estimates = Vec::new();
        self.coverage.resume_estimates(&mut estimates);
        let mut unchecked = 0;
        for &point in self.sectors.iter().chain(&self.postponed).chain(&estimates) {
            let state = if self.evaluated.contains(&point) {
                "deferred"
            } else {
                unchecked += 1;
                "unchecked"
            };
            record(&format!("event=city_sector_unresolved point={point:?} origin={origin:?} reason=planning_budget state={state}"))?;
        }
        let queued = self.sectors.len() + self.postponed.len() + estimates.len();
        record(&format!("event=city_queue_remaining queued={queued} unchecked={unchecked} deferred={} estimates={}", queued - unchecked, estimates.len()))?;
        Ok(queued)
    }

    fn report_unvisited(
        &self,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut counts = std::collections::BTreeMap::new();
        for id in self.seen.difference(&self.visited) {
            let attempts = self.rollback.actor_attempts(*id);
            let cause = if let Some(&(origin, point, cause)) = self.failed_approaches.get(id) {
                record(&format!("event=city_npc_route_failure id={id} origin={origin:?} point={point:?} cause={cause}"))?;
                cause
            } else if self.lost_npcs.contains_key(id) {
                "visibility_lost"
            } else if self.moved_npcs.contains(id) {
                "npc_moved_out_of_range"
            } else {
                "unconfirmed"
            };
            *counts.entry(cause).or_insert(0usize) += 1;
            record(&format!(
                "event=city_unvisited id={id} attempts={attempts} cause={cause}"
            ))?;
        }
        let lost = counts.get("visibility_lost").copied().unwrap_or_default();
        let unconfirmed = counts.get("unconfirmed").copied().unwrap_or_default();
        let moved = counts
            .get("npc_moved_out_of_range")
            .copied()
            .unwrap_or_default();
        let route_failed = self.seen.len() - self.visited.len() - lost - unconfirmed - moved;
        record(&format!(
            "event=city_visit_summary visited={} route_failed={route_failed} visibility_lost={lost} unconfirmed={unconfirmed} moved_out_of_range={moved}",
            self.visited.len()
        ))?;
        for (cause, count) in counts {
            record(&format!(
                "event=city_unvisited_total cause={cause} count={count}"
            ))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod dialog_tests;

#[cfg(test)]
#[test]
fn final_reasons_count_only_unvisited_ids_once() {
    let mut city = Survey::new(GLUDIN, vec![]);
    city.seen.extend([1, 2, 3, 4, 5, 6, 7]);
    city.moved_npcs.insert(7);
    city.lost_npcs.insert(6, LostNpc::new([0; 3], [3; 3]));
    city.visited.insert(1);
    for id in 1..=3 {
        city.failed_approaches
            .insert(id, ([0; 3], [1; 3], "outside_return_area"));
    }
    city.failed_approaches
        .insert(4, ([0; 3], [2; 3], "no_passable_route"));
    let mut totals = Vec::new();
    city.report_unvisited(&mut |line| {
        if line.starts_with("event=city_unvisited_total ")
            || line.starts_with("event=city_visit_summary ")
        {
            totals.push(line.to_owned());
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(
        totals,
        [
            "event=city_visit_summary visited=1 route_failed=3 visibility_lost=1 unconfirmed=1 moved_out_of_range=1",
            "event=city_unvisited_total cause=no_passable_route count=1",
            "event=city_unvisited_total cause=npc_moved_out_of_range count=1",
            "event=city_unvisited_total cause=outside_return_area count=2",
            "event=city_unvisited_total cause=unconfirmed count=1",
            "event=city_unvisited_total cause=visibility_lost count=1",
        ]
    );
}
