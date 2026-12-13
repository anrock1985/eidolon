use super::live_state::{
    read_actor, request_with_events, world_snapshot, ActorSummary, WorldSnapshot,
};
use super::protocol::{put_string, take, take_string, Session, INVALID_FRAME};
use crate::navigation::{Navigator, Route};
use crate::world::{distance_squared, Position};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

pub(super) const ACTION_TIMEOUT: Duration = Duration::from_secs(15);
#[cfg(windows)]
pub(super) const CLIENT_MOVEMENT_CAPABILITY: u32 = 0x0200;
const CHAT_TIMEOUT: Duration = Duration::from_secs(5);
/// Маршрут с обходом длиннее одиночного подхода: несколько отрезков и пересчёт.
const NAVIGATION_TIMEOUT: Duration = Duration::from_secs(30);
/// Отрезок считается пройденным, когда клиент подошёл к точке настолько.
const LEG_TOLERANCE: u32 = 24;
const LEG_TOLERANCE_SQUARED: u128 = (LEG_TOLERANCE as u128) * (LEG_TOLERANCE as u128);
/// Клиент присылает позицию во время движения примерно раз в полсекунды.
/// Более долгое молчание означает, что персонаж остановился.
const LEG_STALL: Duration = Duration::from_millis(1500);
const LEG_START_TIMEOUT: Duration = Duration::from_secs(5);
/// Сколько раз маршрут пересчитывается от фактической точки остановки.
const MAX_REPLANS: u32 = 3;
const ROUTE_TARGETS: usize = 3;
const CHAT_TEXT: &str = "Eidolon: route check complete.";
const MAX_APPROACH_DISTANCE: u128 = 600;
const POLL_INTERVAL: Duration = Duration::from_millis(250);
const TIMEOUT: &str = "ERR-IG-025: сервис IG не подтвердил выбор или прибытие в срок";

pub(super) fn approach_nearest(
    stream: &mut (impl Read + Write),
    session: &Session,
    initial: WorldSnapshot,
    radius: u32,
    record: impl FnMut(&str) -> Result<(), String>,
) -> Result<(), String> {
    ActionRun::new(session, initial)
        .approach(stream, radius, None, record)
        .map(|_| ())
}

pub(super) fn route_then_chat(
    stream: &mut (impl Read + Write),
    session: &Session,
    initial: WorldSnapshot,
    radius: u32,
    settle: Duration,
    geodata: Option<PathBuf>,
    mut record: impl FnMut(&str) -> Result<(), String>,
) -> Result<(), String> {
    let mut run = match geodata {
        Some(directory) => {
            let mut navigator = Navigator::new(directory);
            if !navigator.covers(initial.own.position)? {
                return Err(format!(
                    "ERR-IG-034: нет файлов геодаты для региона персонажа {:?}; положите файлы XX_YY.l2j в {}",
                    initial.own.position,
                    navigator.directory().display()
                ));
            }
            record(&format!(
                "event=geodata_ready directory={:?}",
                navigator.directory()
            ))?;
            ActionRun::new(session, initial).with_navigation(navigator)
        }
        // Без геодаты маршрут не строится: так проверяются только сценарии
        // протокола с заранее заданной траекторией.
        None => ActionRun::new(session, initial),
    };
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

fn check_distance(squared: u128) -> Result<(), String> {
    if squared > MAX_APPROACH_DISTANCE.pow(2) {
        return Err(format!(
            "ERR-IG-025: ближайшая цель дальше {MAX_APPROACH_DISTANCE} единиц; движение не запрашивалось"
        ));
    }
    Ok(())
}

/// Достигнута ли точка отрезка. Промежуточная проверяется с допуском сегмента,
/// последняя — по радиусу вокруг самой цели.
fn reached(
    position: Position,
    waypoint: Position,
    target: Position,
    radius: u32,
    final_leg: bool,
) -> bool {
    let (goal, limit) = if final_leg {
        (target, u128::from(radius) * u128::from(radius))
    } else {
        (waypoint, LEG_TOLERANCE_SQUARED)
    };
    distance_squared(position, goal) <= limit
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

/// Параметры одного отрезка маршрута.
struct RouteLeg {
    origin: Position,
    waypoint: Position,
    final_leg: bool,
}

/// Итог одного отрезка: точка достигнута или персонаж остановился.
enum LegOutcome {
    Reached(Position),
    Stalled(Position),
}

/// Итог маршрута: все точки пройдены или нужен пересчёт.
enum WalkOutcome {
    Arrived(Position),
    Stalled(Position),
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
    navigator: Option<Navigator>,
}

impl ActionRun {
    fn new(session: &Session, initial: WorldSnapshot) -> Self {
        Self {
            session_id: session.id,
            own_id: initial.own.id,
            own_name: initial.own_name,
            generation: initial.generation,
            oldest_revision: initial.revision,
            next_seq: 6,
            deadline: Instant::now() + ACTION_TIMEOUT,
            route_position: None,
            navigator: None,
        }
    }

    fn with_navigation(mut self, navigator: Navigator) -> Self {
        self.navigator = Some(navigator);
        self
    }

    fn approach(
        &mut self,
        stream: &mut (impl Read + Write),
        radius: u32,
        visited: Option<&[u32]>,
        mut record: impl FnMut(&str) -> Result<(), String>,
    ) -> Result<u32, String> {
        self.deadline = Instant::now() + ACTION_TIMEOUT;
        let radius_squared = u128::from(radius).pow(2);
        // Даём сцене короткое время на первичное появление объектов после InGame.
        thread::sleep(POLL_INTERVAL);
        let (world, target) = loop {
            let world = self.snapshot(stream, &mut Evidence::Idle)?;
            let origin = self.route_position.unwrap_or(world.own.position);
            let closest = world
                .actors
                .iter()
                .filter(|actor| actor.id != world.own.id && actor.id != 0 && !actor.dead)
                .filter(|actor| matches!(actor.kind, 1 | 2))
                .filter(|actor| {
                    if let Some(visited) = visited {
                        let squared = distance_squared(origin, actor.position);
                        !visited.contains(&actor.id)
                            && squared > radius_squared
                            && squared <= MAX_APPROACH_DISTANCE.pow(2)
                    } else {
                        true
                    }
                })
                .min_by_key(|actor| (distance_squared(origin, actor.position), actor.id))
                .copied();
            if let Some(target) = closest {
                break (world, target);
            }
            thread::sleep(POLL_INTERVAL);
        };
        let squared = distance_squared(
            self.route_position.unwrap_or(world.own.position),
            target.position,
        );
        record(&format!(
            "event=nearest_target own_id={} target_id={} distance_squared={squared} revision={}",
            world.own.id, target.id, world.revision
        ))?;
        check_distance(squared)?;
        if world.target_id != target.id {
            self.command(stream, 6, &target.id.to_le_bytes(), &mut Evidence::Idle)?;
        }

        let (selected, target) = loop {
            let snapshot = self.snapshot(stream, &mut Evidence::Idle)?;
            let actor = current_target(&snapshot, target.id)?;
            if snapshot.target_id == target.id {
                break (snapshot, actor);
            }
            thread::sleep(POLL_INTERVAL);
        };
        record(&format!("event=target_confirmed id={}", target.id))?;
        let origin = self.route_position.unwrap_or(selected.own.position);
        let destination = target.position;
        let squared = distance_squared(origin, destination);
        if squared <= radius_squared {
            if visited.is_some() {
                return Err("ERR-IG-022: цель оказалась в радиусе до команды движения".into());
            }
            record(&format!(
            "event=approach_confirmed target_id={} distance_squared={squared} radius={radius} moved=false",
            target.id
        ))?;
            return Ok(target.id);
        }
        check_distance(squared)?;

        if visited.is_some() && self.navigator.is_some() {
            return self.navigate(stream, origin, target, radius, &mut record);
        }

        let mut observation = MovementObservation::new(selected.revision);
        let mut movement = Vec::new();
        let command_kind = if visited.is_some() {
            observation.client = Some(ClientMovement {
                command_id: self.next_seq,
                origin,
                destination,
                requested_tick: None,
                observed_tick: None,
                report: None,
            });
            for coordinate in origin {
                movement.extend(coordinate.to_le_bytes());
            }
            24
        } else {
            1
        };
        for coordinate in destination {
            movement.extend(coordinate.to_le_bytes());
        }
        record(&format!(
            "event=move_requested target_id={} origin={origin:?} destination={destination:?}",
            target.id
        ))?;
        let mut evidence = Evidence::Movement(observation);
        self.command(stream, command_kind, &movement, &mut evidence)?;
        record(&format!("event=move_ack target_id={} status=0", target.id))?;
        let mut previous_observation = None;
        loop {
            let snapshot = self.snapshot(stream, &mut evidence)?;
            let Evidence::Movement(observation) = evidence else {
                return Err(INVALID_FRAME.into());
            };
            let state = (snapshot.own.position, observation);
            if previous_observation != Some(state) {
                record(&format!(
                    "event=movement_observation snapshot_position={:?} destination={:?} actual={:?} stale={} revision={} client={:?}",
                    snapshot.own.position, observation.destination, observation.actual,
                    observation.stale, snapshot.revision, observation.client
                ))?;
                previous_observation = Some(state);
            }
            let actor = current_target(&snapshot, target.id)?;
            if snapshot.target_id != target.id || actor.position != destination {
                return Err("ERR-IG-022: цель сменилась или переместилась во время подхода".into());
            }
            // Снимок может содержать позицию, наблюдавшуюся до команды.
            // Для подтверждения подхода нужно свежее наблюдение.
            let position_evidence = match observation.client {
                Some(client) => client
                    .report
                    .map(|(_, position)| ("ClientPositionReported", position)),
                None => observation.actual,
            };
            if let Some((source, position)) = position_evidence {
                let squared = distance_squared(position, actor.position);
                if position != origin && squared <= radius_squared {
                    record(&format!(
                    "event=approach_confirmed target_id={} position={position:?} source={source} distance_squared={squared} radius={radius} moved=true",
                    target.id
                    ))?;
                    if observation.client.is_some() {
                        self.route_position = Some(position);
                    }
                    return Ok(target.id);
                }
            }
            thread::sleep(POLL_INTERVAL);
            if Instant::now() >= self.deadline && position_evidence.is_none() {
                if observation.client.is_some() {
                    return Err(
                        "ERR-IG-025: не получена клиентская позиция после наблюдаемого MoveToFrom"
                            .into(),
                    );
                }
                return Err(
                    "ERR-IG-025: сервис IG не передал свежую фактическую позицию после MoveTo"
                        .into(),
                );
            }
        }
    }

    /// Ведёт персонажа по точкам маршрута, пересчитывая путь после остановки.
    fn navigate(
        &mut self,
        stream: &mut (impl Read + Write),
        origin: Position,
        target: ActorSummary,
        radius: u32,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<u32, String> {
        self.deadline = Instant::now() + NAVIGATION_TIMEOUT;
        let mut position = origin;
        for attempt in 1..=MAX_REPLANS + 1 {
            let navigator = self
                .navigator
                .as_mut()
                .ok_or("ERR-IG-034: маршрут запрошен без геодаты")?;
            let route = navigator.route(position, target.position, radius)?;
            let waypoints = match route {
                Route::Found(waypoints) => waypoints,
                Route::UnknownArea => {
                    return Err(format!(
                        "ERR-IG-034: геодата не покрывает точку {position:?} на маршруте к цели {}; проверьте файлы XX_YY.l2j",
                        target.id
                    ))
                }
                Route::Unreachable => {
                    return Err(format!(
                        "ERR-IG-035: путь к цели {} не найден в области поиска; цель отделена стеной, обрывом или этажом",
                        target.id
                    ))
                }
                Route::BudgetExceeded => {
                    return Err(format!(
                        "ERR-IG-035: поиск пути к цели {} исчерпал предел раскрытых точек",
                        target.id
                    ))
                }
            };
            record(&format!(
                "event=route_planned target_id={} attempt={attempt} origin={position:?} points={}",
                target.id,
                waypoints.len()
            ))?;
            match self.walk(stream, position, &waypoints, target, radius, record)? {
                WalkOutcome::Arrived(arrived) => {
                    self.route_position = Some(arrived);
                    let squared = distance_squared(arrived, target.position);
                    record(&format!(
                        "event=approach_confirmed target_id={} position={arrived:?} source=ClientPositionReported distance_squared={squared} radius={radius} moved=true",
                        target.id
                    ))?;
                    return Ok(target.id);
                }
                WalkOutcome::Stalled(stopped) => {
                    record(&format!(
                        "event=route_stalled target_id={} attempt={attempt} position={stopped:?}",
                        target.id
                    ))?;
                    position = stopped;
                }
            }
        }
        Err(format!(
            "ERR-IG-036: маршрут к цели {} не пройден за {MAX_REPLANS} пересчёта",
            target.id
        ))
    }

    /// Проходит все точки маршрута по порядку.
    fn walk(
        &mut self,
        stream: &mut (impl Read + Write),
        mut position: Position,
        waypoints: &[Position],
        target: ActorSummary,
        radius: u32,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<WalkOutcome, String> {
        for (index, waypoint) in waypoints.iter().enumerate() {
            let final_leg = index + 1 == waypoints.len();
            if reached(position, *waypoint, target.position, radius, final_leg) {
                // Предыдущий отрезок закончился прямо у этой точки.
                continue;
            }
            let leg = RouteLeg {
                origin: position,
                waypoint: *waypoint,
                final_leg,
            };
            match self.walk_leg(stream, leg, target, radius, record)? {
                LegOutcome::Reached(arrived) => position = arrived,
                LegOutcome::Stalled(stopped) => return Ok(WalkOutcome::Stalled(stopped)),
            }
        }
        Ok(WalkOutcome::Arrived(position))
    }

    /// Выполняет один отрезок маршрута и ждёт фактическую позицию клиента.
    fn walk_leg(
        &mut self,
        stream: &mut (impl Read + Write),
        leg: RouteLeg,
        target: ActorSummary,
        radius: u32,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<LegOutcome, String> {
        let RouteLeg {
            origin,
            waypoint,
            final_leg,
        } = leg;
        record(&format!(
            "event=route_leg_requested target_id={} origin={origin:?} waypoint={waypoint:?} final={final_leg}",
            target.id
        ))?;
        let mut movement = Vec::with_capacity(24);
        for coordinate in origin {
            movement.extend(coordinate.to_le_bytes());
        }
        for coordinate in waypoint {
            movement.extend(coordinate.to_le_bytes());
        }
        let mut evidence = Evidence::Movement(MovementObservation::new(self.oldest_revision));
        let Evidence::Movement(observation) = &mut evidence else {
            unreachable!("движение создано выше");
        };
        observation.client = Some(ClientMovement {
            command_id: self.next_seq,
            origin,
            destination: waypoint,
            requested_tick: None,
            observed_tick: None,
            report: None,
        });
        self.command(stream, 24, &movement, &mut evidence)?;
        record(&format!(
            "event=route_leg_ack target_id={} status=0",
            target.id
        ))?;

        let started = Instant::now();
        let timeout = leg_timeout(origin, waypoint);
        let mut latest: Option<(u64, Position)> = None;
        let mut last_progress = started;
        // Сервер может заменить недоступную точку на ближайшую доступную.
        let mut clamp_point: Option<Position> = None;
        loop {
            let snapshot = self.snapshot(stream, &mut evidence)?;
            let Evidence::Movement(observation) = evidence else {
                return Err(INVALID_FRAME.into());
            };
            let actor = current_target(&snapshot, target.id)?;
            if snapshot.target_id != target.id || actor.position != target.position {
                return Err("ERR-IG-022: цель сменилась или переместилась во время подхода".into());
            }
            if let Some(destination) = observation.destination {
                if distance_squared(destination, waypoint) > LEG_TOLERANCE_SQUARED {
                    clamp_point = Some(destination);
                }
            }
            if let Some((tick, position)) = observation.client.and_then(|client| client.report) {
                let progressed =
                    latest.is_none_or(|(known, previous)| tick > known && previous != position);
                if progressed {
                    last_progress = Instant::now();
                }
                if latest.is_none_or(|(known, _)| tick > known) {
                    latest = Some((tick, position));
                }
                match clamp_point {
                    Some(point) => {
                        // Ждём, пока клиент дойдёт до доступной точки, и
                        // пересчитываем маршрут уже от неё.
                        if distance_squared(position, point) <= LEG_TOLERANCE_SQUARED {
                            return Ok(LegOutcome::Stalled(position));
                        }
                    }
                    None => {
                        if reached(position, waypoint, target.position, radius, final_leg) {
                            record(&format!(
                                "event=route_leg_confirmed target_id={} position={position:?}",
                                target.id
                            ))?;
                            return Ok(LegOutcome::Reached(position));
                        }
                    }
                }
            }
            if latest.is_none() && started.elapsed() >= LEG_START_TIMEOUT {
                // Клиент не прислал ни одной позиции: движение не началось.
                return Ok(LegOutcome::Stalled(origin));
            }
            if latest.is_some() && last_progress.elapsed() >= LEG_STALL {
                let stopped = latest.map(|(_, position)| position).unwrap_or(origin);
                return Ok(LegOutcome::Stalled(stopped));
            }
            if started.elapsed() >= timeout {
                return Err(format!(
                    "ERR-IG-025: отрезок к точке {waypoint:?} не пройден за {timeout:?}; последняя позиция {latest:?}"
                ));
            }
            thread::sleep(POLL_INTERVAL);
        }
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
