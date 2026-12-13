use super::live_state::{
    read_actor, request_with_events, world_snapshot, ActorSummary, WorldSnapshot,
};
use super::protocol::{put_string, take, take_string, Session, INVALID_FRAME};
use crate::navigation::{Navigator, Route, LEG_TIMEOUT_PREFIX};
use crate::world::{distance_squared, Position};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

pub(super) const ACTION_TIMEOUT: Duration = Duration::from_secs(15);
#[cfg(windows)]
pub(super) const CLIENT_MOVEMENT_CAPABILITY: u32 = 0x0200;
const CHAT_TIMEOUT: Duration = Duration::from_secs(5);
/// До Martin по прямой 962 единицы, но по карте путь занимает почти 4000.
/// Общий запас на длинный обход не продлевает ожидание первого наблюдения.
pub(super) const NAVIGATION_TIMEOUT: Duration = Duration::from_secs(60);
/// Отрезок считается пройденным, когда клиент подошёл к точке настолько.
const LEG_TOLERANCE: u32 = 24;
const LEG_TOLERANCE_SQUARED: u128 = (LEG_TOLERANCE as u128) * (LEG_TOLERANCE as u128);
/// Застревание подтверждают только новые наблюдения без приближения к точке.
const LEG_STALL: Duration = Duration::from_millis(1500);
const LEG_START_TIMEOUT: Duration = Duration::from_secs(5);
/// Сколько раз маршрут пересчитывается от фактической точки остановки.
const MAX_REPLANS: u32 = 3;
const ROUTE_TARGETS: usize = 3;
const CHAT_TEXT: &str = "Eidolon: route check complete.";
const DIRECT_DISTANCE: u128 = 600;
const MAPPED_DISTANCE: u128 = 1_200;
const POLL_INTERVAL: Duration = Duration::from_millis(250);
const TIMEOUT: &str = "ERR-IG-025: сервис IG не подтвердил выбор или прибытие в срок";

pub(super) fn approach_nearest(
    stream: &mut (impl Read + Write),
    session: &Session,
    initial: WorldSnapshot,
    radius: u32,
    release: Option<PathBuf>,
    mut record: impl FnMut(&str) -> Result<(), String>,
) -> Result<(), String> {
    let mut run = ActionRun::new(session, initial, release, &mut record)?;
    run.approach(stream, radius, None, record).map(|_| ())
}

pub(super) fn route_then_chat(
    stream: &mut (impl Read + Write),
    session: &Session,
    initial: WorldSnapshot,
    radius: u32,
    settle: Duration,
    release: Option<PathBuf>,
    mut record: impl FnMut(&str) -> Result<(), String>,
) -> Result<(), String> {
    let mut run = ActionRun::new(session, initial, release, &mut record)?;
    let mut visited = Vec::new();
    for step in 1..=ROUTE_TARGETS {
        record(&format!(
            "event=route_step_started step={step} total={ROUTE_TARGETS}"
        ))?;
        let target = run.approach(stream, radius, Some(&visited), &mut record)?;
        visited.push(target);
        record(&format!(
            "event=route_step_confirmed step={step} target_id={target} radius={radius}"
        ))?;
        // Пауза у цели нужна, чтобы наблюдать персонажа на месте и не
        // переходить к следующему отрезку в момент прибытия.
        record(&format!(
            "event=route_step_hold step={step} target_id={target} pause_ms={}",
            settle.as_millis()
        ))?;
        if !settle.is_zero() {
            thread::sleep(settle);
        }
    }
    run.say_in_general_chat(stream, record)
}

#[cfg(windows)]
pub(super) fn route_timeout(settle: Duration) -> Duration {
    (ACTION_TIMEOUT + NAVIGATION_TIMEOUT + settle) * ROUTE_TARGETS as u32 + CHAT_TIMEOUT
}

fn load_navigation(
    release: &Path,
    position: Position,
    record: &mut impl FnMut(&str) -> Result<(), String>,
) -> Result<Navigator, String> {
    // Наборы разных версий клиента не смешиваем. Повреждение файла не скрываем.
    for root in std::iter::once(release).chain(release.parent()) {
        let directory = root.join("geodata");
        record(&format!(
            "event=geodata_probe directory={directory:?} position={position:?}"
        ))?;
        let mut navigator = Navigator::new(directory);
        if navigator.covers(position)? {
            record(&format!(
                "event=geodata_ready directory={:?}",
                navigator.directory()
            ))?;
            return Ok(navigator);
        }
    }
    Err(format!(
        "ERR-IG-034: нет геодаты XX_YY.l2j для {position:?} в geodata рядом с программой или уровнем выше ({})",
        release.display()
    ))
}

fn check_distance(squared: u128, limit: u128) -> Result<(), String> {
    if squared > limit.pow(2) {
        return Err(format!(
            "ERR-IG-025: цель дальше {limit} единиц, новое движение не запрашивалось"
        ));
    }
    Ok(())
}

/// Предел времени отрезка с запасом относительно скорости персонажа.
fn leg_timeout(origin: Position, waypoint: Position) -> Duration {
    let distance = (distance_squared(origin, waypoint) as f64).sqrt() as u64;
    (Duration::from_secs(6) + Duration::from_millis(distance.saturating_mul(10)))
        .min(Duration::from_secs(20))
}

fn current_target(snapshot: &WorldSnapshot, id: u32) -> Result<ActorSummary, String> {
    snapshot
        .actors
        .iter()
        .copied()
        .find(|actor| actor.id == id && !actor.dead && matches!(actor.kind, 1 | 2))
        .ok_or_else(|| "ERR-IG-022: цель больше не видна или недоступна".into())
}

enum Evidence {
    Idle,
    Movement(MovementObservation),
    Chat { confirmed: bool },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PositionSource {
    Server,
    Client,
}

const CLIENT_REPORT: &str = "ClientPositionReported";

struct Candidate {
    actor: ActorSummary,
    preview: Option<Vec<Position>>,
}

fn obstacles(world: &WorldSnapshot, target_id: u32) -> impl Iterator<Item = Position> + '_ {
    world
        .actors
        .iter()
        .filter(move |actor| actor.id != 0 && actor.id != world.own.id && actor.id != target_id)
        .filter(|actor| !actor.dead && matches!(actor.kind, 1 | 2))
        .map(|actor| actor.position)
}

impl Candidate {
    fn confirm(&mut self, before: &WorldSnapshot, after: &WorldSnapshot) -> Result<(), String> {
        let current = current_target(after, self.actor.id)?;
        // Сам выбор меняет ревизию. Сверяем входы расчёта, а не номер снимка.
        if before.own.position != after.own.position
            || self.actor.position != current.position
            || !obstacles(before, current.id).eq(obstacles(after, current.id))
        {
            self.preview = None;
        }
        self.actor = current;
        Ok(())
    }
}

struct RouteLeg {
    origin: Position,
    waypoint: Position,
    next: Option<Position>,
    source: PositionSource,
}

struct LegSample {
    position: Position,
    source: &'static str,
    destination: Option<Position>,
    stalled: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReplanReason {
    TargetMoved,
    ActorBlocking,
    ServerCorrection,
    NoProgress,
}

impl ReplanReason {
    fn label(self) -> &'static str {
        match self {
            Self::TargetMoved => "target_moved",
            Self::ActorBlocking => "actor_blocking",
            Self::ServerCorrection => "server_correction",
            Self::NoProgress => "no_progress",
        }
    }
}

enum LegOutcome {
    Turn(Position),
    Arrived(Position, &'static str, Position),
    Replan {
        position: Position,
        target: ActorSummary,
        reason: ReplanReason,
    },
}

struct Progress {
    best_distance: u128,
    last_progress: Instant,
    last_report: Option<Position>,
}

impl Progress {
    fn new(leg: &RouteLeg, now: Instant) -> Self {
        Self {
            best_distance: distance_squared(leg.origin, leg.waypoint),
            last_progress: now,
            last_report: None,
        }
    }

    fn observe(&mut self, position: Position, waypoint: Position, now: Instant) {
        let distance = distance_squared(position, waypoint);
        if self.last_report.is_none() || distance < self.best_distance {
            self.last_progress = now;
            self.best_distance = self.best_distance.min(distance);
        }
        self.last_report = Some(position);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct MovementObservation {
    before_command: u32,
    latest_revision: u32,
    destination: Option<Position>,
    actual: Option<(&'static str, Position)>,
    stale: u32,
    client: Option<ClientMovement>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ClientMovement {
    command_id: u32,
    origin: Position,
    destination: Position,
    requested_tick: Option<u64>,
    observed_tick: Option<u64>,
    report: Option<(u64, Position)>,
}

impl ClientMovement {
    fn observe(&mut self, event: u16, tick: u64, mut payload: &[u8]) -> Result<(), String> {
        match event {
            8 => self.requested_tick = Some(tick),
            9 => {
                let synthetic = take::<1>(&mut payload)? == [1];
                let destination = read_position(&mut payload)?;
                let origin = read_position(&mut payload)?;
                if self
                    .requested_tick
                    .is_some_and(|requested| tick >= requested)
                {
                    if !synthetic
                        || destination != self.destination
                        || origin != self.origin
                        || self.observed_tick.is_some_and(|observed| tick != observed)
                    {
                        return Err(
                            "ERR-IG-022: обнаружена другая команда движения персонажа".into()
                        );
                    }
                    self.observed_tick = Some(tick);
                }
            }
            10 => {
                let position = read_position(&mut payload)?;
                take::<4>(&mut payload)?; // Направление.
                if self.observed_tick.is_some_and(|observed| tick > observed)
                    && self.report.is_none_or(|(latest, _)| tick > latest)
                {
                    self.report = Some((tick, position));
                }
            }
            _ => unreachable!(),
        }
        if !payload.is_empty() {
            return Err(INVALID_FRAME.into());
        }
        Ok(())
    }
}

fn read_position(payload: &mut &[u8]) -> Result<Position, String> {
    let mut position = [0; 3];
    for coordinate in &mut position {
        *coordinate = i32::from_le_bytes(take(payload)?);
    }
    Ok(position)
}

impl MovementObservation {
    // После наблюдения исходящей команды даём запоздалой позиции
    // оставшееся время отрезка. Саму команду не повторяем.
    fn position_timeout(&self, waiting_for_start: bool, leg_limit: Duration) -> Duration {
        let sent = self
            .client
            .is_some_and(|client| client.observed_tick.is_some());
        if waiting_for_start && !sent {
            LEG_START_TIMEOUT.min(leg_limit)
        } else {
            leg_limit
        }
    }

    fn for_leg(revision: u32, command_id: u32, leg: &RouteLeg, mapped: bool) -> Self {
        let mut observation = Self::new(revision);
        if mapped || leg.source == PositionSource::Client {
            observation.client = Some(ClientMovement {
                command_id,
                origin: leg.origin,
                destination: leg.waypoint,
                requested_tick: None,
                observed_tick: None,
                report: None,
            });
        }
        observation
    }

    // Ревизия сервера и время клиента принадлежат разным шкалам. Сравниваем
    // каждый источник только с его прошлым значением, включая отчёты до ACK.
    fn fresh_sample(
        &self,
        previous: Option<Self>,
        source: PositionSource,
    ) -> Option<(&'static str, Position)> {
        if source == PositionSource::Server {
            if let Some((name, position)) = self.actual {
                if previous.is_none_or(|old| {
                    old.latest_revision != self.latest_revision || old.actual != self.actual
                }) {
                    return Some((name, position));
                }
            }
        }
        let (tick, position) = self.client?.report?;
        let last = previous.and_then(|old| old.client?.report);
        last.is_none_or(|(old_tick, _)| tick > old_tick)
            .then_some((CLIENT_REPORT, position))
    }

    fn new(revision: u32) -> Self {
        Self {
            before_command: revision,
            latest_revision: revision,
            destination: None,
            actual: None,
            stale: 0,
            client: None,
        }
    }

    fn accept(&mut self, revision: u32) -> bool {
        // Снимок не содержит источник позиции и не заменяет подтверждение движения.
        if revision <= self.before_command || revision < self.latest_revision {
            self.stale += 1;
            return false;
        }
        self.latest_revision = revision;
        true
    }

    fn log_zero_distance(
        &self,
        target_id: u32,
        origin: Position,
        requested: Position,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        record(&format!(
            "event=move_zero_distance target_id={target_id} origin={origin:?} requested={requested:?} revision={}",
            self.latest_revision
        ))
    }
}

struct ActionRun {
    session_id: u32,
    own_id: u32,
    own_name: String,
    generation: u32,
    oldest_revision: u32,
    next_seq: u32,
    deadline: Instant,
    route_position: Option<Position>,
    client_origin: bool,
    navigator: Option<Navigator>,
}

impl ActionRun {
    fn new(
        session: &Session,
        initial: WorldSnapshot,
        release: Option<PathBuf>,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Self, String> {
        let navigator = release
            .map(|directory| load_navigation(&directory, initial.own.position, record))
            .transpose()?;
        Ok(Self {
            session_id: session.id,
            own_id: initial.own.id,
            own_name: initial.own_name,
            generation: initial.generation,
            oldest_revision: initial.revision,
            next_seq: 6,
            deadline: Instant::now() + ACTION_TIMEOUT,
            route_position: None,
            client_origin: false,
            navigator,
        })
    }

    fn distance_limit(&self) -> u128 {
        if self.navigator.is_some() {
            MAPPED_DISTANCE
        } else {
            DIRECT_DISTANCE
        }
    }

    fn nearest_reachable(
        &mut self,
        world: &WorldSnapshot,
        radius: u32,
        visited: Option<&[u32]>,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Option<Candidate>, String> {
        let origin = self.route_position.unwrap_or(world.own.position);
        let limit = self.distance_limit();
        let mut candidates = Vec::new();
        for &actor in &world.actors {
            if actor.id == world.own.id
                || actor.id == 0
                || actor.dead
                || !matches!(actor.kind, 1 | 2)
            {
                continue;
            }
            let squared = distance_squared(origin, actor.position);
            if visited.is_some_and(|ids| {
                ids.contains(&actor.id)
                    || squared <= u128::from(radius).pow(2)
                    || squared > limit.pow(2)
            }) {
                continue;
            }
            candidates.push((squared, actor));
        }
        let key = |(squared, actor): &(u128, ActorSummary)| (*squared, actor.id);
        if self.navigator.is_none() {
            return Ok(candidates
                .into_iter()
                .min_by_key(key)
                .map(|(_, actor)| Candidate {
                    actor,
                    preview: None,
                }));
        }

        candidates.sort_unstable_by_key(key);
        let mut skipped = 0;
        for (squared, actor) in candidates {
            if squared > limit.pow(2) {
                if skipped == 0 {
                    check_distance(squared, limit)?;
                }
                break;
            }
            if Instant::now() >= self.deadline {
                return Err(TIMEOUT.into());
            }
            self.update_actors(world, actor.id);
            if let Some(points) = self.search_route(origin, actor, radius, 0, record)? {
                return Ok(Some(Candidate {
                    actor,
                    preview: Some(points),
                }));
            }
            skipped += 1;
            record(&format!(
                "event=target_skipped target_id={} distance_squared={squared} reason=unreachable",
                actor.id
            ))?;
        }
        if skipped > 0 {
            return Err(format!(
                "ERR-IG-035: нет достижимой цели в пределах {limit} единиц, проверено целей: {skipped}"
            ));
        }
        Ok(None)
    }

    fn approach(
        &mut self,
        stream: &mut (impl Read + Write),
        radius: u32,
        visited: Option<&[u32]>,
        mut record: impl FnMut(&str) -> Result<(), String>,
    ) -> Result<u32, String> {
        self.deadline = Instant::now() + ACTION_TIMEOUT;
        self.client_origin = false;
        let radius_squared = u128::from(radius).pow(2);
        if let Some(navigator) = self.navigator.as_mut() {
            navigator.reset_obstacles();
        }
        // Даём сцене короткое время на первичное появление объектов после InGame.
        thread::sleep(POLL_INTERVAL);
        let (world, mut candidate) = loop {
            let world = self.snapshot(stream, &mut Evidence::Idle)?;
            if let Some(target) = self.nearest_reachable(&world, radius, visited, &mut record)? {
                break (world, target);
            }
            thread::sleep(POLL_INTERVAL);
        };
        let target = candidate.actor;
        let squared = distance_squared(
            self.route_position.unwrap_or(world.own.position),
            target.position,
        );
        record(&format!(
            "event=nearest_target own_id={} target_id={} distance_squared={squared} revision={}",
            world.own.id, target.id, world.revision
        ))?;
        check_distance(squared, self.distance_limit())?;
        if world.target_id != target.id {
            self.command(stream, 6, &target.id.to_le_bytes(), &mut Evidence::Idle)?;
        }

        let selected = loop {
            let snapshot = self.snapshot(stream, &mut Evidence::Idle)?;
            if snapshot.target_id == target.id {
                candidate.confirm(&world, &snapshot)?;
                break snapshot;
            }
            current_target(&snapshot, target.id)?;
            thread::sleep(POLL_INTERVAL);
        };
        let target = candidate.actor;
        record(&format!("event=target_confirmed id={}", target.id))?;
        let origin = self.route_position.unwrap_or(selected.own.position);
        let destination = target.position;
        let squared = distance_squared(origin, destination);
        if candidate.preview.is_none() {
            self.update_actors(&selected, target.id);
        }
        if squared <= radius_squared && self.clear_to_target(origin, destination)? {
            if visited.is_some() {
                return Err("ERR-IG-022: цель оказалась в радиусе до команды движения".into());
            }
            record(&format!(
                "event=approach_confirmed target_id={} distance_squared={squared} radius={radius} moved=false",
                target.id
            ))?;
            return Ok(target.id);
        }
        check_distance(squared, self.distance_limit())?;

        let source = if visited.is_some() {
            PositionSource::Client
        } else {
            PositionSource::Server
        };
        self.navigate(stream, origin, candidate, radius, source, &mut record)
    }

    fn update_actors(&mut self, snapshot: &WorldSnapshot, target_id: u32) {
        if let Some(navigator) = &mut self.navigator {
            navigator.update_actors(obstacles(snapshot, target_id));
        }
    }

    fn clear_to_target(&mut self, from: Position, to: Position) -> Result<bool, String> {
        match self.navigator.as_mut() {
            Some(navigator) => navigator.clear_to_target(from, to),
            None => Ok(true),
        }
    }

    fn search_route(
        &mut self,
        position: Position,
        target: ActorSummary,
        radius: u32,
        attempt: u32,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Option<Vec<Position>>, String> {
        let Some(navigator) = self.navigator.as_mut() else {
            // Прямой подход пункта 3 и протокольные тесты с заданной траекторией.
            return Ok(Some(vec![target.position]));
        };
        let started = Instant::now();
        let route = navigator.route(position, target.position, radius)?;
        record(&format!(
            "event=route_search target_id={} attempt={attempt} origin={position:?} target={:?} elapsed_us={} result={}",
            target.id, target.position, started.elapsed().as_micros(), match &route {
                Route::Found(_) => "found",
                Route::UnknownArea => "unknown_area",
                Route::Unreachable => "unreachable",
                Route::BudgetExceeded => "budget_exceeded",
            }
        ))?;
        match route {
            Route::Found(points) => Ok(Some(points)),
            Route::Unreachable => Ok(None),
            Route::UnknownArea => Err(format!(
                "ERR-IG-034: геодата не покрывает точку {position:?} на маршруте к цели {}; проверьте файлы XX_YY.l2j",
                target.id
            )),
            Route::BudgetExceeded => Err(format!(
                "ERR-IG-035: поиск пути к цели {} исчерпал предел раскрытых точек",
                target.id
            )),
        }
    }

    fn plan_route(
        &mut self,
        position: Position,
        target: ActorSummary,
        radius: u32,
        attempt: u32,
        preview: Option<Vec<Position>>,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Vec<Position>, String> {
        let route = if preview.is_some() {
            record(&format!(
                "event=route_reused target_id={} attempt={attempt} origin={position:?}",
                target.id
            ))?;
            preview
        } else {
            self.search_route(position, target, radius, attempt, record)?
        };
        let Some(waypoints) = route else {
            return Err(format!(
                "ERR-IG-035: путь к цели {} не найден с учётом геодаты и занятых участков",
                target.id
            ));
        };
        record(&format!(
            "event=route_planned target_id={} attempt={attempt} origin={position:?} points={}",
            target.id,
            waypoints.len()
        ))?;
        if waypoints.is_empty() {
            return Err("ERR-IG-035: персонаж вне радиуса, но навигатор вернул пустой путь".into());
        }
        Ok(waypoints)
    }

    fn navigate(
        &mut self,
        stream: &mut (impl Read + Write),
        origin: Position,
        candidate: Candidate,
        radius: u32,
        source: PositionSource,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<u32, String> {
        if self.navigator.is_some() || source == PositionSource::Client {
            self.deadline = Instant::now() + NAVIGATION_TIMEOUT;
        }
        let mut position = origin;
        let mut target = candidate.actor;
        let mut preview = candidate.preview;
        'plan: for attempt in 1..=MAX_REPLANS + 1 {
            let waypoints =
                self.plan_route(position, target, radius, attempt, preview.take(), record)?;
            for (index, &waypoint) in waypoints.iter().enumerate() {
                let leg = RouteLeg {
                    origin: position,
                    waypoint,
                    next: waypoints.get(index + 1).copied(),
                    source,
                };
                match self.walk_leg(stream, &leg, target, radius, record)? {
                    LegOutcome::Turn(turn) => position = turn,
                    LegOutcome::Arrived(arrived, evidence, current_target) => {
                        let squared = distance_squared(arrived, current_target);
                        record(&format!(
                            "event=approach_confirmed target_id={} position={arrived:?} source={evidence} distance_squared={squared} radius={radius} moved=true",
                            target.id
                        ))?;
                        self.route_position = Some(arrived);
                        return Ok(target.id);
                    }
                    LegOutcome::Replan {
                        position: observed,
                        target: updated,
                        reason,
                    } => {
                        let blocked_exit = matches!(
                            reason,
                            ReplanReason::ServerCorrection | ReplanReason::NoProgress
                        );
                        if blocked_exit {
                            record(&format!(
                                "event=route_stalled target_id={} attempt={attempt} position={observed:?} reason={}",
                                target.id, reason.label()
                            ))?;
                        }
                        if attempt > MAX_REPLANS {
                            break 'plan;
                        }
                        // На обходе неподвижная цель может временно оказаться дальше
                        // радиуса выбора. Повторно ограничиваем только погоню за целью.
                        if reason == ReplanReason::TargetMoved {
                            check_distance(
                                distance_squared(observed, updated.position),
                                self.distance_limit(),
                            )?;
                        } else if let Some(navigator) = &mut self.navigator {
                            if blocked_exit && !navigator.block_exit(observed, waypoint)? {
                                return Err(format!(
                                    "ERR-IG-036: нет нового направления обхода из точки {observed:?}"
                                ));
                            }
                        }
                        record(&format!(
                            "event=route_replan target_id={} attempt={attempt} position={observed:?} reason={}",
                            target.id, reason.label()
                        ))?;
                        position = observed;
                        target = updated;
                        continue 'plan;
                    }
                }
            }
        }
        Err(format!(
            "ERR-IG-036: маршрут к цели {} не пройден, предел пересчётов {MAX_REPLANS}",
            target.id
        ))
    }

    fn start_leg(
        &mut self,
        stream: &mut (impl Read + Write),
        leg: &RouteLeg,
        target_id: u32,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Evidence, String> {
        let observation = MovementObservation::for_leg(
            self.oldest_revision,
            self.next_seq,
            leg,
            self.navigator.is_some(),
        );
        let mut movement = Vec::with_capacity(24);
        let explicit_origin = leg.source == PositionSource::Client || self.client_origin;
        let kind = if explicit_origin {
            // Снимок мира не обновляется по отчётам клиента. После такого
            // поворота передаём фактическое начало следующего отрезка сами.
            for coordinate in leg.origin {
                movement.extend(coordinate.to_le_bytes());
            }
            24
        } else {
            1
        };
        let ack = match leg.source {
            PositionSource::Server => {
                record(&format!(
                    "event=move_requested target_id={target_id} origin={:?} destination={:?} explicit_origin={explicit_origin}",
                    leg.origin, leg.waypoint
                ))?;
                "move_ack"
            }
            PositionSource::Client => {
                record(&format!(
                    "event=route_leg_requested target_id={target_id} origin={:?} waypoint={:?} final={}",
                    leg.origin, leg.waypoint, leg.next.is_none()
                ))?;
                "route_leg_ack"
            }
        };
        for coordinate in leg.waypoint {
            movement.extend(coordinate.to_le_bytes());
        }
        let mut evidence = Evidence::Movement(observation);
        self.command(stream, kind, &movement, &mut evidence)?;
        record(&format!("event={ack} target_id={target_id} status=0"))?;
        Ok(evidence)
    }

    fn walk_leg(
        &mut self,
        stream: &mut (impl Read + Write),
        leg: &RouteLeg,
        target: ActorSummary,
        radius: u32,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<LegOutcome, String> {
        let mut evidence = self.start_leg(stream, leg, target.id, record)?;
        let started = Instant::now();
        let mut progress = Progress::new(leg, started);
        let mut previous: Option<(Position, MovementObservation)> = None;
        let mut zero_since = None;
        let mut delay_logged = false;
        let timeout = leg_timeout(leg.origin, leg.waypoint);
        loop {
            let snapshot = self.snapshot(stream, &mut evidence)?;
            let Evidence::Movement(observation) = evidence else {
                return Err(INVALID_FRAME.into());
            };
            let actor = current_target(&snapshot, target.id)?;
            if snapshot.target_id != target.id {
                return Err("ERR-IG-022: цель сменилась во время подхода".into());
            }
            let state = (snapshot.own.position, observation);
            let sample = observation.fresh_sample(previous.map(|(_, old)| old), leg.source);
            if previous != Some(state) {
                record(&format!(
                    "event=movement_observation snapshot_position={:?} destination={:?} actual={:?} stale={} revision={} client={:?}",
                    snapshot.own.position, observation.destination, observation.actual,
                    observation.stale, snapshot.revision, observation.client
                ))?;
                previous = Some(state);
            }
            let now = Instant::now();
            if observation.destination == Some(leg.origin) {
                if zero_since.is_none() {
                    observation.log_zero_distance(target.id, leg.origin, leg.waypoint, record)?;
                    zero_since = Some(now);
                }
            } else {
                zero_since = None;
            }

            if let Some((source, position)) = sample {
                progress.observe(position, leg.waypoint, now);
                self.update_actors(&snapshot, target.id);
                let report = LegSample {
                    position,
                    source,
                    destination: observation.destination,
                    stalled: now.duration_since(progress.last_progress) >= LEG_STALL,
                };
                if let Some(outcome) = self.evaluate_position(leg, target, actor, radius, report)? {
                    self.client_origin = source == CLIENT_REPORT;
                    if matches!(outcome, LegOutcome::Turn(_) | LegOutcome::Arrived(..)) {
                        record(&format!("event=route_leg_confirmed target_id={} position={position:?} source={source}", target.id))?;
                    }
                    return Ok(outcome);
                }
            }
            if zero_since.is_some_and(|since| since.elapsed() >= LEG_START_TIMEOUT)
                && progress
                    .last_report
                    .is_none_or(|position| position == leg.origin)
            {
                return Err(format!("ERR-IG-025: сервер вернул исходную точку {:?} вместо {:?}, смещение не подтверждено", leg.origin, leg.waypoint));
            }
            let waiting_for_start = progress.last_report.is_none() && zero_since.is_none();
            let elapsed = started.elapsed();
            if self.navigator.is_some()
                && elapsed >= observation.position_timeout(waiting_for_start, timeout)
            {
                return Err(format!(
                    "{LEG_TIMEOUT_PREFIX} {:?} не подтверждён, последняя позиция {:?}",
                    leg.waypoint, progress.last_report
                ));
            }
            if self.navigator.is_some()
                && waiting_for_start
                && elapsed >= LEG_START_TIMEOUT
                && !delay_logged
            {
                record(&format!(
                    "event=route_observation_delayed target_id={} timeout_ms={}",
                    target.id,
                    timeout.as_millis()
                ))?;
                delay_logged = true;
            }
            thread::sleep(POLL_INTERVAL);
        }
    }

    fn evaluate_position(
        &mut self,
        leg: &RouteLeg,
        target: ActorSummary,
        actor: ActorSummary,
        radius: u32,
        sample: LegSample,
    ) -> Result<Option<LegOutcome>, String> {
        let LegSample {
            position,
            source,
            destination,
            stalled,
        } = sample;
        let moved = actor.position != target.position;
        if moved && self.navigator.is_none() {
            return Err("ERR-IG-022: цель переместилась во время подхода".into());
        }
        let in_range = distance_squared(position, actor.position) <= u128::from(radius).pow(2);
        if in_range && self.clear_to_target(position, actor.position)? {
            if leg.source == PositionSource::Server && source == CLIENT_REPORT {
                // Пока сервер не подтвердил финиш, ожидание в радиусе
                // не является ни успехом, ни застреванием.
                return Ok(None);
            }
            if position != leg.origin {
                return Ok(Some(LegOutcome::Arrived(position, source, actor.position)));
            }
            if moved {
                return Err(
                    "ERR-IG-022: цель приблизилась без подтверждения движения персонажа".into(),
                );
            }
        }
        if moved {
            return Ok(Some(LegOutcome::Replan {
                position,
                target: actor,
                reason: ReplanReason::TargetMoved,
            }));
        }
        let near_turn = position != leg.origin
            && distance_squared(position, leg.waypoint) <= LEG_TOLERANCE_SQUARED;
        if let Some(navigator) = self.navigator.as_mut() {
            if let Some(next) = leg.next.filter(|_| near_turn) {
                if navigator.can_turn(position, leg.waypoint, next)? {
                    return Ok(Some(LegOutcome::Turn(position)));
                }
            }
            // Если занят только ранний срез, можно дойти до самого поворота.
            let blocked_after_turn = near_turn
                && leg
                    .next
                    .is_some_and(|next| !navigator.actors_clear(leg.waypoint, next));
            if blocked_after_turn || !navigator.actors_clear(position, leg.waypoint) {
                return Ok(Some(LegOutcome::Replan {
                    position,
                    target: actor,
                    reason: ReplanReason::ActorBlocking,
                }));
            }
        }
        let corrected = destination.is_some_and(|point| {
            (point == leg.origin || distance_squared(point, leg.waypoint) > LEG_TOLERANCE_SQUARED)
                && distance_squared(position, point) <= LEG_TOLERANCE_SQUARED
        });
        if self.navigator.is_some() && (corrected || stalled || source == "Stopped") {
            let reason = if corrected {
                ReplanReason::ServerCorrection
            } else {
                ReplanReason::NoProgress
            };
            return Ok(Some(LegOutcome::Replan {
                position,
                target,
                reason,
            }));
        }
        Ok(None)
    }

    fn say_in_general_chat(
        &mut self,
        stream: &mut (impl Read + Write),
        mut record: impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        self.deadline = Instant::now() + CHAT_TIMEOUT;
        // Проверяем, что после подхода персонаж всё ещё в той же сцене.
        self.snapshot(stream, &mut Evidence::Idle)?;
        let mut payload = 0i32.to_le_bytes().to_vec(); // Общий чат.
        put_string(&mut payload, CHAT_TEXT)?;
        put_string(&mut payload, "")?; // Адресат нужен только для шёпота.
        record(&format!(
            "event=chat_requested channel=general text={CHAT_TEXT:?}"
        ))?;
        let mut evidence = Evidence::Chat { confirmed: false };
        self.command(stream, 4, &payload, &mut evidence)?;
        record("event=chat_ack channel=general")?;
        while !matches!(evidence, Evidence::Chat { confirmed: true }) {
            if Instant::now() >= self.deadline {
                return Err("ERR-IG-025: сервер не подтвердил сообщение в общем чате".into());
            }
            self.snapshot(stream, &mut evidence)?;
            if !matches!(evidence, Evidence::Chat { confirmed: true }) {
                thread::sleep(POLL_INTERVAL);
            }
        }
        record("event=chat_confirmed channel=general")
    }

    fn next_seq(&mut self) -> Result<u32, String> {
        if Instant::now() >= self.deadline {
            return Err(TIMEOUT.into());
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        Ok(seq)
    }

    fn snapshot(
        &mut self,
        stream: &mut (impl Read + Write),
        evidence: &mut Evidence,
    ) -> Result<WorldSnapshot, String> {
        let seq = self.next_seq()?;
        let reply = request_with_events(
            stream,
            0x0052,
            0x0053,
            seq,
            &self.session_id.to_le_bytes(),
            |event| self.observe(event, evidence),
        )?;
        let snapshot = world_snapshot(&reply, self.session_id)?;
        if snapshot.own.id != self.own_id
            || !snapshot.own_name.eq_ignore_ascii_case(&self.own_name)
            || snapshot.generation != self.generation
            || snapshot.revision < self.oldest_revision
            || snapshot.own.dead
        {
            return Err("ERR-IG-022: персонаж больше не готов действовать в этом мире".into());
        }
        self.oldest_revision = snapshot.revision;
        Ok(snapshot)
    }

    fn command(
        &mut self,
        stream: &mut (impl Read + Write),
        kind: u16,
        fields: &[u8],
        evidence: &mut Evidence,
    ) -> Result<(), String> {
        let seq = self.next_seq()?;
        let mut command = self.session_id.to_le_bytes().to_vec();
        command.extend(seq.to_le_bytes());
        command.extend(kind.to_le_bytes());
        command.extend(fields);
        let reply = request_with_events(stream, 0x0030, 0x0031, seq, &command, |event| {
            self.observe(event, evidence)
        })?;
        let mut reply = reply.as_slice();
        let session_id = u32::from_le_bytes(take(&mut reply)?);
        let command_id = u32::from_le_bytes(take(&mut reply)?);
        let status = u32::from_le_bytes(take(&mut reply)?);
        take_string(&mut reply)?; // Не пересылаем произвольный текст агента.
        if !reply.is_empty() || session_id != self.session_id || command_id != seq {
            return Err(INVALID_FRAME.into());
        }
        if status != 0 {
            return Err(format!(
                "ERR-IG-022: сервис IG отклонил команду {kind}, status={status}"
            ));
        }
        Ok(())
    }

    fn observe(&self, mut payload: &[u8], evidence: &mut Evidence) -> Result<(), String> {
        if u32::from_le_bytes(take(&mut payload)?) != self.session_id {
            return Ok(());
        }
        let revision = u32::from_le_bytes(take(&mut payload)?);
        let event = u16::from_le_bytes(take(&mut payload)?);
        match event {
            3 => {
                let status = u32::from_le_bytes(take(&mut payload)?);
                return Err(format!(
                    "ERR-IG-023: ошибка сервиса IG во время сценария, status={status}"
                ));
            }
            1 if revision > self.oldest_revision && take::<1>(&mut payload)? != [3] => {
                return Err("ERR-IG-023: персонаж вышел из мира".into());
            }
            2 => {}
            8..=10 => {
                let Evidence::Movement(observation) = evidence else {
                    return Ok(());
                };
                let Some(client) = &mut observation.client else {
                    return Ok(());
                };
                if event == 8 && u32::from_le_bytes(take(&mut payload)?) != client.command_id {
                    return Ok(());
                }
                let generation = u32::from_le_bytes(take(&mut payload)?);
                let object_id = u32::from_le_bytes(take(&mut payload)?);
                let tick = u64::from_le_bytes(take(&mut payload)?);
                if generation == self.generation && object_id == self.own_id {
                    client.observe(event, tick, payload)?;
                }
                return Ok(());
            }
            _ => return Ok(()),
        }
        let kind = u16::from_le_bytes(take(&mut payload)?);
        match (kind, evidence) {
            (1 | 2, Evidence::Movement(observation)) => {
                let (actor, _) = read_actor(&mut payload)?;
                if actor.id == self.own_id && !actor.dead && observation.accept(revision) {
                    let source = if kind == 1 {
                        "CharacterInfo"
                    } else {
                        "UserInfo"
                    };
                    observation.actual = Some((source, actor.position));
                }
            }
            (5, Evidence::Movement(observation))
                if u32::from_le_bytes(take(&mut payload)?) == self.own_id =>
            {
                let destination = read_position(&mut payload)?;
                if observation.accept(revision) {
                    observation.destination = Some(destination);
                    observation.actual = None;
                }
            }
            (6 | 25, Evidence::Movement(observation)) => {
                let actor = u32::from_le_bytes(take(&mut payload)?);
                let position = read_position(&mut payload)?;
                take::<4>(&mut payload)?; // heading.
                if !payload.is_empty() {
                    return Err(INVALID_FRAME.into());
                }
                if actor == self.own_id && observation.accept(revision) {
                    let source = if kind == 6 {
                        "Stopped"
                    } else {
                        "PositionValidated"
                    };
                    observation.actual = Some((source, position));
                }
            }
            (7, Evidence::Movement(observation)) => {
                let actor = u32::from_le_bytes(take(&mut payload)?);
                if actor == self.own_id && observation.accept(revision) {
                    return Err("ERR-IG-022: персонаж переместился телепортом".into());
                }
            }
            (18, Evidence::Chat { confirmed }) if revision > self.oldest_revision => {
                let actor = u32::from_le_bytes(take(&mut payload)?);
                let channel = i32::from_le_bytes(take(&mut payload)?);
                take_string(&mut payload)?; // Имя отправителя не нужно для сопоставления.
                let text = take_string(&mut payload)?;
                if !payload.is_empty() {
                    return Err(INVALID_FRAME.into());
                }
                if actor == self.own_id && channel == 0 && text == CHAT_TEXT {
                    *confirmed = true;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat_navigation() -> ActionRun {
        let root =
            crate::run_log::create_run_directory(&std::env::temp_dir(), "eidolon-actors").unwrap();
        std::fs::write(root.join("20_18.l2j"), vec![0; 256 * 256 * 3]).unwrap();
        let mut navigator = Navigator::new(&root);
        assert!(navigator.covers([152, 152, 0]).unwrap());
        std::fs::remove_dir_all(&root).unwrap();
        ActionRun {
            session_id: 1,
            own_id: 1,
            own_name: String::new(),
            generation: 1,
            oldest_revision: 1,
            next_seq: 6,
            deadline: Instant::now() + ACTION_TIMEOUT,
            route_position: None,
            client_origin: false,
            navigator: Some(navigator),
        }
    }

    #[test]
    fn mapped_progress_replays_the_first_leg_of_0_2_38() {
        let leg = RouteLeg {
            origin: [-84984, 150760, -3104],
            waypoint: [-84984, 149736, -3104],
            next: None,
            source: PositionSource::Server,
        };
        let mut observation = MovementObservation::for_leg(113, 10, &leg, true);
        let limit = leg_timeout(leg.origin, leg.waypoint);
        assert_eq!(observation.position_timeout(true, limit), LEG_START_TIMEOUT);
        assert_eq!(observation.position_timeout(false, limit), limit);
        assert!(MovementObservation::for_leg(113, 10, &leg, false)
            .client
            .is_none());
        let client = observation.client.as_mut().unwrap();
        client.observe(8, 201544875, &[]).unwrap();
        let mut observed = vec![1];
        for coordinate in leg.waypoint.into_iter().chain(leg.origin) {
            observed.extend(coordinate.to_le_bytes());
        }
        client.observe(9, 201544890, &observed).unwrap();
        assert_eq!(observation.position_timeout(true, limit), limit);
        assert_eq!(observation.fresh_sample(None, leg.source), None);
        observation.destination = Some([-84984, 149736, -3120]);
        let started = Instant::now();
        let mut progress = Progress::new(&leg, started);
        for (tick, y, z) in [
            (201544890, 149736, -3104),
            (201545062, 150759, -3106),
            (201546265, 150561, -3117),
            (201547468, 150339, -3119),
            (201548671, 150115, -3120),
            (201549875, 149892, -3120),
        ] {
            let previous = observation;
            let position: Position = [-84984, y, z];
            let mut payload = Vec::new();
            for value in position.into_iter().chain([0]) {
                payload.extend(value.to_le_bytes());
            }
            observation
                .client
                .as_mut()
                .unwrap()
                .observe(10, tick, &payload)
                .unwrap();
            let sample = observation.fresh_sample(Some(previous), leg.source);
            if tick == 201544890 {
                // Отчёт с отметкой самой отправки не доказывает продвижение.
                assert!(sample.is_none());
                continue;
            }
            assert_eq!(sample, Some((CLIENT_REPORT, position)));
            assert!(observation
                .fresh_sample(Some(observation), leg.source)
                .is_none());
            progress.observe(
                position,
                leg.waypoint,
                started + Duration::from_millis(tick - 201544875),
            );
        }
        assert_eq!(progress.last_report, Some([-84984, 149892, -3120]));
        assert_eq!(progress.last_progress, started + LEG_START_TIMEOUT);
        assert!(leg_timeout(leg.origin, leg.waypoint) > LEG_START_TIMEOUT);
        let previous = observation;
        observation.actual = Some(("Stopped", leg.waypoint));
        assert_eq!(
            observation.fresh_sample(Some(previous), leg.source),
            observation.actual
        );
    }

    #[test]
    fn preview_survives_selection_only_when_route_inputs_match() {
        let mut run = flat_navigation();
        let before = test_scene([152, 152, 0], &[[552, 152, 0], [552, 552, 0]]);
        for change in 0..=3 {
            let mut candidate = run
                .nearest_reachable(&before, 80, None, &mut |_| Ok(()))
                .unwrap()
                .unwrap();
            let mut after = test_scene(before.own.position, &[[552, 152, 0], [552, 552, 0]]);
            after.target_id = candidate.actor.id;
            after.revision += 1;
            match change {
                1 => after.own.position[0] += 16,
                2 => after.actors[0].position[0] += 16,
                3 => after.actors[1].position = [352, 152, 0],
                _ => {}
            }
            candidate.confirm(&before, &after).unwrap();
            assert_eq!(candidate.preview.is_some(), change == 0);
            if change == 0 {
                let mut log = Vec::new();
                run.plan_route(
                    after.own.position,
                    candidate.actor,
                    80,
                    1,
                    candidate.preview,
                    &mut |line| {
                        log.push(line.to_owned());
                        Ok(())
                    },
                )
                .unwrap();
                assert!(log[0].starts_with("event=route_reused "));
                assert!(!log
                    .iter()
                    .any(|entry| entry.starts_with("event=route_search ")));
            }
        }
    }

    #[test]
    fn client_at_the_goal_does_not_finish_a_server_approach() {
        let mut run = flat_navigation();
        let target = test_scene([152, 152, 0], &[[552, 152, 0]]).actors[0];
        let leg = RouteLeg {
            origin: [152, 152, 0],
            waypoint: [488, 152, 0],
            next: None,
            source: PositionSource::Server,
        };
        let report = |source| LegSample {
            position: leg.waypoint,
            source,
            destination: Some(leg.waypoint),
            stalled: true,
        };
        assert!(run
            .evaluate_position(&leg, target, target, 80, report("ClientPositionReported"))
            .unwrap()
            .is_none());
        assert!(matches!(
            run.evaluate_position(&leg, target, target, 80, report("PositionValidated"))
                .unwrap(),
            Some(LegOutcome::Arrived(_, "PositionValidated", _))
        ));
    }

    #[test]
    fn selection_skips_unreachable_targets_before_sending_commands() {
        let mut run = flat_navigation();
        let mut world = test_scene(
            [152, 152, 0],
            &[[352, 152, 256], [152, 552, 0], [552, 152, 0]],
        );
        world.actors.reverse();
        let mut log = Vec::new();
        let chosen = run
            .nearest_reachable(&world, 80, None, &mut |event| {
                log.push(event.to_owned());
                Ok(())
            })
            .unwrap()
            .unwrap();
        assert_eq!(chosen.actor.id, 3);
        assert!(log
            .iter()
            .any(|entry| entry.starts_with("event=target_skipped target_id=2 ")));
        let next = run
            .nearest_reachable(&world, 30, Some(&[3]), &mut |_| Ok(()))
            .unwrap()
            .unwrap();
        assert_eq!(next.actor.id, 4);
        run.navigator = None;
        let direct = run
            .nearest_reachable(&world, 80, None, &mut |_| Ok(()))
            .unwrap()
            .unwrap();
        assert_eq!(direct.actor.id, 2);
    }

    fn test_scene(origin: Position, positions: &[Position]) -> WorldSnapshot {
        let own = ActorSummary {
            id: 1,
            kind: 1,
            position: origin,
            dead: false,
        };
        WorldSnapshot {
            generation: 1,
            revision: 1,
            own,
            own_name: String::new(),
            target_id: 0,
            actors: positions
                .iter()
                .enumerate()
                .map(|(index, &position)| ActorSummary {
                    id: index as u32 + 2,
                    kind: 2,
                    position,
                    dead: false,
                })
                .collect(),
        }
    }

    #[test]
    #[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
    fn pawn_turn_has_room_before_the_long_leg_of_0_2_39() {
        let mut navigator = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        let start = [-85016, 150760, -3104];
        let target = [-84816, 151008, -3127];
        let Route::Found(points) = navigator.route(start, target, 80).unwrap() else {
            panic!("Не найден обход стены");
        };
        let turn = points[1];
        let next = points[2];
        assert!(turn[1] <= 149320, "{points:?}");
        let old_position = [-84921, 149342, -3125];
        assert!(navigator.can_walk(old_position, next).unwrap());
        assert!(!navigator.can_turn(old_position, turn, next).unwrap());
        assert!(navigator
            .can_turn([-84921, 149326, -3125], turn, next)
            .unwrap());
        for offset in [-16, 16] {
            assert!(navigator
                .can_walk([turn[0], turn[1] + offset, turn[2]], next)
                .unwrap());
        }
        let mut previous = start;
        for point in points {
            assert!(navigator.can_walk(previous, point).unwrap());
            previous = point;
        }
        assert!(navigator.block_exit(old_position, next).unwrap());
        let Route::Found(detour) = navigator.route(old_position, target, 80).unwrap() else {
            panic!("Не найден выход от стены");
        };
        assert!(detour[0][1] <= 149320);
        assert!(navigator.can_walk(old_position, detour[0]).unwrap());
        assert!(!navigator.can_walk(old_position, next).unwrap());
    }

    #[test]
    fn narrow_turn_waits_for_the_planned_cell() {
        let mut run = flat_navigation();
        let navigator = run.navigator.as_mut().unwrap();
        let waypoint = [152, 152, 0];
        let next = [320, 152, 0];
        for y in [136, 152] {
            assert!(navigator.block_exit([152, y, 0], [152, y - 16, 0]).unwrap());
        }
        assert!(!navigator.can_turn([152, 136, 0], waypoint, next).unwrap());
        assert!(navigator.can_turn([152, 150, 0], waypoint, next).unwrap());
    }

    #[test]
    #[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
    fn selection_replays_the_isolated_npcs_of_0_2_37() {
        let mut run = flat_navigation();
        run.navigator = Some(Navigator::new(
            std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap(),
        ));
        let world = test_scene(
            [-84904, 149912, -3120],
            &[
                [-84401, 149606, -3127],
                [-84642, 149630, -3127],
                [-84661, 149989, -3127],
                [-84400, 149872, -3129],
            ],
        );
        let mut skipped = Vec::new();
        let result = run.nearest_reachable(&world, 80, None, &mut |entry| {
            if entry.starts_with("event=target_skipped ") {
                skipped.push(entry.to_owned());
            }
            Ok(())
        });
        assert!(matches!(result, Err(error) if error.starts_with("ERR-IG-035")));
        assert_eq!(skipped.len(), 4);
        assert!(skipped[0].contains("target_id=4 "));

        // Остальные NPC в пределах 1200 единиц и два соседних с поворотом.
        // ID тестовые. У Martin (шаблон 30731) проверяем именно координаты.
        let martin = [-84624, 150832, -3129];
        let mut scene = world;
        for position in [
            [-84816, 151056, -3127],
            [-84816, 151008, -3127],
            [-84664, 150904, -3120],
            [-83520, 149262, -3120],
            [-83524, 149488, -3127],
            martin,
        ] {
            scene.actors.push(ActorSummary {
                id: scene.actors.len() as u32 + 2,
                kind: 2,
                position,
                dead: false,
            });
        }
        for (radius, visited) in [(80, None), (30, Some(&[][..]))] {
            let target = run
                .nearest_reachable(&scene, radius, visited, &mut |_| Ok(()))
                .unwrap()
                .unwrap();
            assert_eq!(target.actor.position, martin);
            let mut start = scene.own.position;
            let path = run
                .plan_route(start, target.actor, radius, 1, target.preview, &mut |_| {
                    Ok(())
                })
                .unwrap();
            assert!(path.len() > 1);
            let navigator = run.navigator.as_mut().unwrap();
            assert!(!navigator.can_walk(start, martin).unwrap());
            for point in path {
                assert!(navigator.can_walk(start, point).unwrap());
                start = point;
            }
            assert!(distance_squared(start, martin) <= u128::from(radius).pow(2));
            assert!(navigator.clear_to_target(start, martin).unwrap());
        }
    }

    #[test]
    fn mapped_distance_limit_is_inclusive_and_only_applies_with_geodata() {
        let mut run = flat_navigation();
        let mut world = test_scene([152, 152, 0], &[[1352, 152, 0]]);
        assert!(run
            .nearest_reachable(&world, 80, None, &mut |_| Ok(()))
            .unwrap()
            .is_some());
        world.actors[0].position[0] += 1;
        assert!(
            matches!(run.nearest_reachable(&world, 80, None, &mut |_| Ok(())),
            Err(error) if error.starts_with("ERR-IG-025"))
        );
        run.navigator = None;
        assert!(check_distance(600 * 600, run.distance_limit()).is_ok());
        assert!(check_distance(601 * 601, run.distance_limit()).is_err());
    }

    #[test]
    fn actor_crossing_a_live_leg_forces_a_detour_only_while_present() {
        let mut run = flat_navigation();
        let origin = [152, 152, 0];
        let target = ActorSummary {
            id: 2,
            kind: 2,
            position: [552, 152, 0],
            dead: false,
        };
        let blocker = ActorSummary {
            id: 3,
            position: [360, 152, 0],
            ..target
        };
        let mut world = WorldSnapshot {
            generation: 1,
            revision: 1,
            own: ActorSummary {
                id: 1,
                kind: 1,
                position: origin,
                ..target
            },
            own_name: String::new(),
            target_id: target.id,
            actors: vec![
                target,
                ActorSummary {
                    id: 1,
                    kind: 1,
                    ..blocker
                },
                ActorSummary {
                    id: 4,
                    dead: true,
                    ..blocker
                },
                ActorSummary {
                    id: 5,
                    kind: 3,
                    ..blocker
                },
                ActorSummary {
                    id: 6,
                    position: [360, 152, 128],
                    ..blocker
                },
            ],
        };
        run.update_actors(&world, target.id);
        let direct = run
            .plan_route(origin, target, 30, 1, None, &mut |_| Ok(()))
            .unwrap();
        assert_eq!(direct.len(), 1);
        let position = [200, 152, 0];
        for (kind, source) in [(1, PositionSource::Server), (2, PositionSource::Client)] {
            world.actors.push(ActorSummary { kind, ..blocker });
            run.update_actors(&world, target.id);
            let leg = RouteLeg {
                origin,
                waypoint: direct[0],
                next: None,
                source,
            };
            let sample = LegSample {
                position,
                source: if source == PositionSource::Server {
                    "PositionValidated"
                } else {
                    "ClientPositionReported"
                },
                destination: Some(leg.waypoint),
                stalled: false,
            };
            assert!(matches!(
                run.evaluate_position(&leg, target, target, 30, sample).unwrap(),
                Some(LegOutcome::Replan { reason: ReplanReason::ActorBlocking, position: observed, .. }) if observed == position
            ));
            let detour = run
                .plan_route(position, target, 30, 2, None, &mut |_| Ok(()))
                .unwrap();
            assert!(detour.len() > 1);
            let mut start = position;
            for end in detour {
                // Независимая проверка минимальной дистанции на всём отрезке.
                for step in 0..=1000 {
                    let distance: f64 = (0..2)
                        .map(|axis| {
                            let offset = f64::from(start[axis] - blocker.position[axis]);
                            let delta = f64::from(end[axis] - start[axis]);
                            (offset + delta * f64::from(step) / 1000.0).powi(2)
                        })
                        .sum();
                    assert!(distance >= 32.0 * 32.0 - 1e-8);
                }
                start = end;
            }
            assert!(distance_squared(start, target.position) <= 30 * 30);
            world.actors.pop();
            run.update_actors(&world, target.id);
            assert_eq!(
                run.plan_route(origin, target, 30, 3, None, &mut |_| Ok(()))
                    .unwrap(),
                direct
            );
        }
    }

    #[test]
    fn surrounded_character_does_not_get_a_path_through_actors() {
        let mut run = flat_navigation();
        let navigator = run.navigator.as_mut().unwrap();
        let start = [152, 152, 0];
        let goal = [552, 152, 0];
        let ring = [[192, 152, 0], [112, 152, 0], [152, 192, 0], [152, 112, 0]];
        navigator.update_actors(ring.into_iter());
        assert_eq!(
            navigator.route(start, goal, 80).unwrap(),
            Route::Unreachable
        );
        navigator.update_actors(ring.into_iter().skip(1));
        assert!(matches!(
            navigator.route(start, goal, 80).unwrap(),
            Route::Found(_)
        ));
    }

    #[test]
    fn actor_clearance_allows_escape_but_prevents_cutting_the_turn() {
        let mut run = flat_navigation();
        let navigator = run.navigator.as_mut().unwrap();
        let start = [152, 152, 0];
        let end = [312, 152, 0];
        navigator.update_actors([[232, 183, 0]].into_iter());
        assert!(!navigator.can_walk(start, end).unwrap());
        navigator.update_actors([[232, 184, 0]].into_iter());
        assert!(navigator.can_walk(start, end).unwrap());
        navigator.update_actors([[160, 152, 0]].into_iter());
        assert!(!navigator.can_walk(start, end).unwrap());
        assert!(navigator.can_walk(start, [88, 152, 0]).unwrap());
    }

    #[test]
    fn returns_to_the_same_point_do_not_reset_progress() {
        let leg = RouteLeg {
            origin: [0; 3],
            waypoint: [100, 0, 0],
            next: None,
            source: PositionSource::Client,
        };
        let start = Instant::now();
        let mut progress = Progress::new(&leg, start);
        progress.observe([20, 0, 0], leg.waypoint, start);
        let later = start + LEG_STALL;
        progress.observe([20, 0, 0], leg.waypoint, later);
        progress.observe(leg.origin, leg.waypoint, later);
        progress.observe([20, 0, 0], leg.waypoint, later);
        assert_eq!(progress.last_progress, start);
        progress.observe([50, 0, 0], leg.waypoint, later);
        assert_eq!(progress.last_progress, later);
    }

    #[test]
    fn early_turn_requires_clearance_from_the_reported_position() {
        let mut run = flat_navigation();
        let navigator = run.navigator.as_mut().unwrap();
        let position = [152, 152, 0];
        let next = [320, 152, 0];
        assert!(navigator.block_exit(position, next).unwrap());
        let actor = ActorSummary {
            id: 2,
            kind: 2,
            position: [400, 152, 0],
            dead: false,
        };
        let leg = RouteLeg {
            origin: [152, 64, 0],
            waypoint: [152, 168, 0],
            next: Some(next),
            source: PositionSource::Client,
        };
        let sample = |position| LegSample {
            position,
            source: "ClientPositionReported",
            destination: None,
            stalled: false,
        };
        assert!(run
            .evaluate_position(&leg, actor, actor, 30, sample(position))
            .unwrap()
            .is_none());
        assert!(matches!(
            run.evaluate_position(&leg, actor, actor, 30, sample([152, 170, 0]))
                .unwrap(),
            Some(LegOutcome::Turn(_))
        ));
    }
}
