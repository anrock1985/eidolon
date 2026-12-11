use super::live_state::{
    read_actor, request_with_events, world_snapshot, ActorSummary, WorldSnapshot,
};
use super::protocol::{put_string, take, take_string, Session, INVALID_FRAME};
use crate::world::{distance_squared, Position};
use std::io::{Read, Write};
use std::thread;
use std::time::{Duration, Instant};

pub(super) const ACTION_TIMEOUT: Duration = Duration::from_secs(15);
#[cfg(windows)]
pub(super) const CLIENT_MOVEMENT_CAPABILITY: u32 = 0x0200;
const CHAT_TIMEOUT: Duration = Duration::from_secs(5);
const ROUTE_TARGETS: usize = 3;
const CHAT_TEXT: &str = "Eidolon: route check complete.";
const MAX_APPROACH_DISTANCE: u128 = 600;
const POLL_INTERVAL: Duration = Duration::from_millis(250);
const TIMEOUT: &str = "ERR-IG-025: Ghostline не подтвердил выбор или прибытие в срок";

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
    mut record: impl FnMut(&str) -> Result<(), String>,
) -> Result<(), String> {
    let mut run = ActionRun::new(session, initial);
    let mut visited = Vec::new();
    for step in 1..=ROUTE_TARGETS {
        record(&format!(
            "event=route_step_started step={step} total={ROUTE_TARGETS}"
        ))?;
        let target = run.approach(stream, radius, Some(&visited), &mut record)?;
        visited.push(target);
        record(&format!(
            "event=route_step_confirmed step={step} target_id={target}"
        ))?;
    }
    run.say_in_general_chat(stream, record)
}

#[cfg(windows)]
pub(super) fn route_timeout() -> Duration {
    ACTION_TIMEOUT * ROUTE_TARGETS as u32 + CHAT_TIMEOUT
}

fn check_distance(squared: u128) -> Result<(), String> {
    if squared > MAX_APPROACH_DISTANCE.pow(2) {
        return Err(format!(
            "ERR-IG-025: ближайшая цель дальше {MAX_APPROACH_DISTANCE} единиц; движение не запрашивалось"
        ));
    }
    Ok(())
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
        }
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
                    "ERR-IG-025: Ghostline не передал свежую фактическую позицию после MoveTo"
                        .into(),
                );
            }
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
                "ERR-IG-022: Ghostline отклонил команду {kind}, status={status}"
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
                    "ERR-IG-023: ошибка Ghostline во время сценария, status={status}"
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
