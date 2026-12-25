//! Одна попытка в уже проверенной сессии. Снимки и ответы читает один владелец канала.
use super::live_state::{ActorSummary, PositionStamp, WorldSnapshot};
use super::protocol::{take, take_string, Session, INVALID_FRAME};
use crate::navigation::Navigator;
use crate::sessions::Watch;
use crate::world::{distance_squared, Position};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const DEADLINE: Duration = Duration::from_secs(15);
const QUIET: Duration = Duration::from_secs(30);

#[path = "formation.rs"]
mod formation;

enum Decision {
    Wait,
    Send(u16, Vec<u8>),
    Finish(String),
}

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    Ready,
    Moving {
        from: Position,
        to: Position,
        before: u32,
    },
    Arrived(Position),
    Selecting {
        id: u32,
        before: u32,
        kind: u8,
    },
}

#[derive(Default)]
pub(super) struct Trial {
    phase: Phase,
    started: Option<Instant>,
    manual: Option<Instant>,
    position: Option<(u32, Position, &'static str)>,
    interrupted: Option<&'static str>,
    move_command: Option<u32>,
    move_tick: Option<u64>,
    destination: Option<Position>,
    confirmed_origin: Option<(PositionStamp, Position)>,
    current_stamp: Option<PositionStamp>,
    move_stamp: Option<PositionStamp>,
    stopping: Option<(u32, Option<PositionStamp>)>,
    following: bool,
    formation: formation::Planner,
    generation: u32,
}

fn number(bytes: &mut &[u8]) -> Result<u32, String> {
    Ok(u32::from_le_bytes(take(bytes)?))
}

fn point(bytes: &mut &[u8]) -> Result<Position, String> {
    Ok([
        number(bytes)? as i32,
        number(bytes)? as i32,
        number(bytes)? as i32,
    ])
}

fn nearest(world: &WorldSnapshot, from: Position) -> Result<Option<ActorSummary>, String> {
    let eligible = |a: &ActorSummary| !a.dead && a.id != 0 && a.id != world.own.id;
    let rank = |a: &ActorSummary| (distance_squared(from, a.position), a.id);
    let known = world
        .actors
        .iter()
        .filter(|a| eligible(a) && (a.kind == 1 || a.kind == 2 && world.excluded.is_some()))
        .min_by_key(|a| rank(a));
    let ambiguous = world
        .actors
        .iter()
        .filter(|a| a.kind == 2 && world.excluded.is_none())
        .chain(
            world
                .excluded
                .iter()
                .flatten()
                .filter(|(_, tag)| *tag == 4)
                .map(|(a, _)| a),
        )
        .any(|a| eligible(a) && known.is_none_or(|winner| rank(a) <= rank(winner)));
    if ambiguous {
        return Err("ERR-IG-022: вид ближайшего объекта не подтверждён. Проверьте поддержку классификации NPC.".into());
    }
    Ok(known.copied())
}

fn waypoint(
    world: &WorldSnapshot,
    session: &Session,
    record: &mut impl FnMut(&str) -> Result<(), String>,
) -> Result<Position, String> {
    let mut nav = navigator(world, session, record)?;
    let from = world.own.position;
    short_step(&mut nav, from)
}

fn navigator(
    world: &WorldSnapshot,
    session: &Session,
    record: &mut impl FnMut(&str) -> Result<(), String>,
) -> Result<Navigator, String> {
    let (run, _) = world
        .run_dir
        .as_ref()
        .ok_or("ERR-IG-034: нет каталога попытки.")?;
    let root = run
        .parent()
        .and_then(|logs| logs.parent())
        .ok_or("ERR-IG-034: не найден каталог комплекта.")?;
    let (path, db) = crate::geodata::database(root)
        .map_err(|e| format!("ERR-IG-034: {e}"))?
        .ok_or("ERR-IG-034: нет геодаты. Остановите сессии, откройте «Настройки…» и нажмите «Геодата».")?;
    record(&format!("event=geodata_database_loaded path={path:?}"))?;
    let mut nav = Navigator::from_database(&path, db);
    nav.bind_doors(crate::doors::Doors::load(
        run,
        run,
        session.id,
        session.pid,
        record,
    )?);
    let from = world.own.position;
    if !nav.covers(from)? || !nav.has_start_layer(from)? {
        return Err("ERR-IG-034: карта не подтверждает начальный слой.".into());
    }
    nav.update_actors(super::live_actions::obstacles(world, 0));
    Ok(nav)
}

fn short_step(nav: &mut Navigator, from: Position) -> Result<Position, String> {
    // Не пересекаем даже открытую створку. Для короткого шага достаточно соседнего направления.
    for (dx, dy) in [
        (64, 0),
        (0, 64),
        (-64, 0),
        (0, -64),
        (45, 45),
        (-45, 45),
        (-45, -45),
        (45, -45),
    ] {
        let mut to = [
            from[0].saturating_add(dx),
            from[1].saturating_add(dy),
            from[2],
        ];
        let Some(z) = nav.nearest_height(to)? else {
            continue;
        };
        to[2] = z;
        if z.abs_diff(from[2]) <= 24
            && nav.doors().crossing(from, to, false).is_none()
            && nav.can_walk(from, to)?
        {
            return Ok(to);
        }
    }
    Err("ERR-IG-035: нет безопасного направления для шага. Смените место.".into())
}

pub(super) fn check_ack(mut data: &[u8], session: u32, command: u32) -> Result<u32, String> {
    if number(&mut data)? != session || number(&mut data)? != command {
        return Err(INVALID_FRAME.into());
    }
    let code = number(&mut data)?;
    take_string(&mut data)?;
    if !data.is_empty() {
        return Err(INVALID_FRAME.into());
    }
    Ok(code)
}

impl Trial {
    pub(super) fn new(generation: u32, after_gap: bool) -> Self {
        // Пока канал молчал, игрок мог начать движение.
        Self {
            generation,
            manual: after_gap.then(Instant::now),
            ..Self::default()
        }
    }
    pub(super) fn track_position(&mut self, stamp: Option<PositionStamp>) {
        if self.current_stamp != stamp {
            self.confirmed_origin = None;
        }
        self.current_stamp = stamp;
        if let (Some(initial), Some(current)) = (self.move_stamp, stamp) {
            if current.incarnation != initial.incarnation {
                self.interrupted = Some("Изменился экземпляр персонажа. Шаг отменён.");
            }
        }
    }

    pub(super) fn track_move(&mut self, command: u32) {
        self.destination = None;
        self.move_command = Some(command);
        self.move_stamp = self.current_stamp;
        self.move_tick = None;
    }

    fn stop_result(
        &self,
        world: &WorldSnapshot,
        before: u32,
        stamp: Option<PositionStamp>,
    ) -> Decision {
        let Some((revision, position, "Stopped")) = self.position else {
            return Decision::Wait;
        };
        if revision <= before || revision > world.revision || position != world.own.position {
            return Decision::Wait;
        }
        if let Some(old) = stamp {
            let Some(new) = self.current_stamp else {
                return Decision::Wait;
            };
            let delta = new.revision.wrapping_sub(old.revision);
            if new.incarnation != old.incarnation
                || new.revision == 0
                || delta == 0
                || delta >= (1 << 31)
                || new.tick_ms <= old.tick_ms
            {
                return Decision::Wait;
            }
        }
        Decision::Finish("Остановка подтверждена сервером.".into())
    }

    pub(super) fn reconcile(
        &mut self,
        world: &WorldSnapshot,
        watch: &Watch,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        if let Phase::Selecting { id, before, kind } = self.phase {
            let matched = self.generation == world.generation
                && world.revision > before
                && world.target_id == id
                && world
                    .actors
                    .iter()
                    .any(|a| a.id == id && a.kind == kind && !a.dead);
            record(&format!(
                "event=step_reconciled target={id} matched={matched} repeat=false"
            ))?;
            if matched {
                watch.finish_step(format!(
                    "После восстановления выбрана цель {id}. Время выбора неизвестно."
                ));
            }
        }
        *self = Self::new(world.generation, true);
        Ok(())
    }

    pub(super) fn observe(
        &mut self,
        mut data: &[u8],
        session: u32,
        own: u32,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        if number(&mut data)? != session {
            return Ok(());
        }
        let revision = number(&mut data)?;
        match u16::from_le_bytes(take(&mut data)?) {
            event @ (8 | 11 | 12) => {
                let command = if event == 12 {
                    None
                } else {
                    Some(number(&mut data)?)
                };
                let generation = number(&mut data)?;
                let object = number(&mut data)?;
                let tick = u64::from_le_bytes(take(&mut data)?);
                if generation != self.generation || object != own {
                    return Ok(());
                }
                if event == 12 {
                    let [synthetic] = take(&mut data)?;
                    if synthetic > 1 {
                        return Err(INVALID_FRAME.into());
                    }
                    point(&mut data)?;
                    take::<4>(&mut data)?;
                    if synthetic == 0 && self.started.is_some() {
                        self.interrupted = Some("Ручная остановка прервала шаг.");
                    }
                }
                if !data.is_empty() {
                    return Err(INVALID_FRAME.into());
                }
                if event == 8 && self.move_command.is_some() {
                    self.move_tick = (command == self.move_command && tick != 0).then_some(tick);
                }
                record(&format!(
                    "event=panel_motion kind={event} command={command:?} generation={generation} object={object} tick={tick}"
                ))?;
            }
            event @ (9 | 10) => {
                let report = event == 10;
                let generation = number(&mut data)?;
                if number(&mut data)? != own || generation != self.generation {
                    return Ok(());
                }
                let tick = u64::from_le_bytes(take(&mut data)?);
                if report {
                    let position = point(&mut data)?;
                    take::<4>(&mut data)?;
                    if !data.is_empty() {
                        return Err(INVALID_FRAME.into());
                    }
                    if self.started.is_some() {
                        record(&format!(
                            "event=step_client_report tick={tick} position={position:?}"
                        ))?;
                    }
                } else {
                    let [synthetic] = take(&mut data)?;
                    if data.len() != 24 || synthetic > 1 {
                        return Err(INVALID_FRAME.into());
                    }
                    if synthetic == 1 {
                        return Ok(());
                    }
                    self.confirmed_origin = None;
                    self.manual = Some(Instant::now());
                    if self.started.is_some() {
                        self.interrupted = Some("Ручное движение прервало проверку.");
                    }
                    record(&format!(
                        "event=panel_manual_motion tick={tick} hold_ms=30000"
                    ))?;
                }
            }
            2 => {
                let kind = u16::from_le_bytes(take(&mut data)?);
                if !matches!(kind, 5 | 6 | 7 | 25) || number(&mut data)? != own {
                    return Ok(());
                }
                let position = point(&mut data)?;
                if kind == 7 {
                    self.interrupted = Some("Телепорт. Шаг не повторяется.");
                } else if let Phase::Moving { before, .. } = self.phase {
                    if revision <= before {
                        return Ok(());
                    }
                    let source = match kind {
                        5 => "Moved",
                        6 => "Stopped",
                        _ => "PositionValidated",
                    };
                    if kind == 5 {
                        self.destination = Some(position);
                    } else {
                        take::<4>(&mut data)?;
                        if !data.is_empty() {
                            return Err(INVALID_FRAME.into());
                        }
                        if self.position.is_none_or(|(last, ..)| revision > last) {
                            self.position = Some((revision, position, source));
                        }
                    }
                    record(&format!("event=step_position source={source} revision={revision} position={position:?}"))?;
                }
            }
            3 => {
                let code = number(&mut data)?;
                self.interrupted = Some("Пропуск событий. Сверьте позицию перед новым шагом.");
                record(&format!("event=panel_session_error code={code}"))?;
            }
            _ => (),
        }
        Ok(())
    }

    pub(super) fn tick(
        &mut self,
        watch: &Watch,
        world: &WorldSnapshot,
        session: &Session,
        now: Instant,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Option<(u16, Vec<u8>)>, String> {
        let generation_changed = self.generation != world.generation;
        self.generation = world.generation;
        let interrupted = self.interrupted.take();
        if watch.step_requested.swap(false, Ordering::AcqRel) {
            self.phase = Phase::Ready;
        }
        if matches!(self.phase, Phase::Idle) {
            return Ok(None);
        }
        let result = if generation_changed || world.own.dead {
            Err("ERR-IG-022: смена мира или персонаж погиб.".into())
        } else if let Some(reason) = interrupted {
            Err(format!("ERR-IG-022: {reason}"))
        } else if watch.cancel.load(Ordering::Acquire) {
            Err("Остановлено оператором.".into())
        } else if let Some((before, stamp)) = self.stopping {
            if self
                .started
                .is_some_and(|start| now.saturating_duration_since(start) >= DEADLINE)
            {
                Err("ERR-IG-025: сервер не подтвердил остановку. Повтора нет.".into())
            } else {
                Ok(self.stop_result(world, before, stamp))
            }
        } else if watch.paused.load(Ordering::Acquire)
            || self
                .manual
                .is_some_and(|t| now.saturating_duration_since(t) < QUIET)
        {
            if self.started.is_none() {
                *watch.action.lock().unwrap() = "Ожидание окончания паузы и нового снимка.".into();
                return Ok(None);
            }
            // Пауза отменяет только собственный шаг с подтверждённой отметкой команды.
            let stamp_known = self.current_stamp.is_none_or(|stamp| {
                stamp.incarnation != 0 && stamp.revision != 0 && stamp.tick_ms != 0
            });
            if watch.paused.load(Ordering::Acquire)
                && matches!(self.phase, Phase::Moving { .. })
                && !matches!(self.position, Some((_, _, "Stopped")))
                && stamp_known
                && self
                    .started
                    .is_some_and(|start| now.saturating_duration_since(start) < DEADLINE)
            {
                if let Some(tick) = self.move_tick.take() {
                    let mut fields = world.generation.to_le_bytes().to_vec();
                    fields.extend(world.own.id.to_le_bytes());
                    fields.extend(tick.to_le_bytes());
                    self.stopping = Some((world.revision, self.current_stamp));
                    self.started = Some(now);
                    self.position = None;
                    self.move_command = None;
                    return Ok(Some((25, fields)));
                }
            }
            Err("Пауза. Отправленная команда не повторяется.".into())
        } else if self
            .started
            .is_some_and(|start| now.saturating_duration_since(start) >= DEADLINE)
        {
            let missing = match self.phase {
                Phase::Moving { .. } if self.position.is_none() => {
                    "сервер не подтвердил позицию после шага"
                }
                Phase::Moving { .. } => "позиция не совпала с ожидаемой точкой и снимком",
                Phase::Arrived(_) => "нет свежего снимка после шага",
                Phase::Selecting { .. } => "не подтверждён выбор цели",
                _ => "результат не подтверждён",
            };
            Err(format!("ERR-IG-025: за 15 с {missing}. Повтора нет."))
        } else {
            self.advance(watch, world, session, now, record)
        };
        match result {
            Ok(Decision::Wait) => Ok(None),
            Ok(Decision::Send(kind, fields)) => Ok(Some((kind, fields))),
            Ok(Decision::Finish(message)) | Err(message) => {
                if self.following {
                    if !self.formation.arrived && !watch.paused.load(Ordering::Acquire) {
                        watch.team.lock().unwrap().formation.clear_targets();
                    }
                    self.formation.arrived = false;
                    self.following = false;
                }
                let elapsed = self
                    .started
                    .map(|time| now.saturating_duration_since(time).as_millis());
                self.phase = Phase::Idle;
                self.move_command = None;
                self.move_tick = None;
                self.move_stamp = None;
                self.stopping = None;
                self.started = None;
                self.position = None;
                record(&format!(
                    "event=step_finished elapsed_ms={elapsed:?} result={message:?}"
                ))?;
                watch.finish_step(message);
                Ok(None)
            }
        }
    }

    // Снимок своего окна может остаться на старой позиции до очередного UserInfo.
    // Сверенная точка служит началом только следующего движения в этой сессии.
    fn follow_origin(&self, world: &WorldSnapshot) -> Position {
        self.confirmed_origin
            .filter(|(stamp, _)| Some(*stamp) == self.current_stamp)
            .map_or(world.own.position, |(_, point)| point)
    }

    fn confirm_follow(&mut self, observed: Position, from: Position, to: Position) -> bool {
        let Some(stamp) = self.move_stamp else {
            return false;
        };
        if !self.following
            || self.move_tick.is_none()
            || self.current_stamp != Some(stamp)
            || self.position.is_some()
            || observed == from
            || distance_squared(observed, to) > 24 * 24
            || self
                .destination
                .is_none_or(|point| distance_squared(observed, point) > 24 * 24)
        {
            return false;
        }
        self.confirmed_origin = Some((stamp, observed));
        self.formation.arrived = true;
        true
    }

    fn advance(
        &mut self,
        watch: &Watch,
        world: &WorldSnapshot,
        session: &Session,
        now: Instant,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Decision, String> {
        let actual = world.own.position;
        match self.phase {
            Phase::Idle => Ok(Decision::Wait),
            Phase::Ready => {
                let to = waypoint(world, session, record)?;
                let initial = nearest(world, actual).ok().flatten().map(|a| a.id);
                record(&format!(
                    "event=step_planned from={actual:?} to={to:?} generation={} revision={} nearest_before={initial:?}",
                    world.generation,world.revision
                ))?;
                self.phase = Phase::Moving {
                    from: actual,
                    to,
                    before: world.revision,
                };
                self.started = Some(now);
                let fields = actual
                    .into_iter()
                    .chain(to)
                    .flat_map(i32::to_le_bytes)
                    .collect();
                Ok(Decision::Send(24, fields))
            }
            Phase::Moving { from, to, .. } => {
                if self.following && self.position.is_none() && self.destination.is_some() {
                    let observed = self.started.and_then(|start| {
                        watch.witnessed_position(world.own.id, world.generation, start, now)
                    });
                    if let Some(point) = observed {
                        if self.confirm_follow(point, from, to) {
                            record(&format!(
                                "event=team_position_confirmed source=party position={point:?}"
                            ))?;
                            return Ok(Decision::Finish(formation::ARRIVED.into()));
                        }
                    }
                }
                let Some((revision, position, source)) = self.position else {
                    return Ok(Decision::Wait);
                };
                if world.revision < revision
                    || position != actual
                    || distance_squared(from, position) < if self.following { 1 } else { 32 * 32 }
                    || distance_squared(position, to) > 24 * 24
                {
                    return Ok(Decision::Wait);
                }
                if self.following {
                    self.formation.arrived = true;
                    return Ok(Decision::Finish(formation::ARRIVED.into()));
                }
                let candidate = nearest(world, position).ok().flatten().map(|a| a.id);
                record(&format!(
                    "event=step_confirmed source={source} stopped={} position={position:?} \
                     displacement_squared={} candidate={candidate:?}",
                    source == "Stopped",
                    distance_squared(from, position)
                ))?;
                self.phase = Phase::Arrived(position);
                Ok(Decision::Wait)
            }
            Phase::Arrived(position) => {
                if position != actual {
                    return Err("ERR-IG-022: позиция изменилась перед выбором.".into());
                }
                let Some(target) = nearest(world, position)? else {
                    return Ok(Decision::Finish("Нет доступной цели.".into()));
                };
                if world.target_id == target.id {
                    return Ok(Decision::Finish(format!(
                        "Цель уже выбрана · ID {}.",
                        target.id
                    )));
                }
                record(&format!(
                    "event=step_target id={} kind={} revision={} source={position:?} distance_squared={}",
                    target.id,target.kind,world.revision,distance_squared(position,target.position)
                ))?;
                self.phase = Phase::Selecting {
                    id: target.id,
                    before: world.revision,
                    kind: target.kind,
                };
                Ok(Decision::Send(6, target.id.to_le_bytes().to_vec()))
            }
            Phase::Selecting { id, before, kind } => {
                if !world
                    .actors
                    .iter()
                    .any(|a| a.id == id && a.kind == kind && !a.dead)
                {
                    return Err("ERR-IG-022: цель исчезла. Повторный выбор отменён.".into());
                }
                if world.revision > before && world.target_id == id {
                    let label = if kind == 1 { "игрок" } else { "NPC" };
                    let result = if self.formation.selection.is_some() {
                        "Выбор подтверждён"
                    } else {
                        "Шаг и выбор подтверждены"
                    };
                    return Ok(Decision::Finish(format!("{result} · {label} · ID {id}.")));
                }
                Ok(Decision::Wait)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn actor(id: u32, kind: u8, x: i32) -> ActorSummary {
        ActorSummary {
            id,
            kind,
            position: [x, 0, 0],
            dead: false,
            attackable: false,
        }
    }
    fn scene() -> WorldSnapshot {
        WorldSnapshot {
            run_dir: None,
            doors_revision: None,
            generation: 1,
            revision: 8,
            own: actor(1, 1, 64),
            own_name: "Test".into(),
            target_id: 0,
            actors: vec![
                actor(1, 1, 64),
                actor(20, 1, 16),
                actor(30, 2, 80),
                actor(2, 3, 64),
            ],
            excluded: Some(vec![(actor(3, 2, 64), 3)]),
        }
    }
    fn motion(kind: u16, id: u32, revision: u32) -> Vec<u8> {
        let mut bytes = 7u32.to_le_bytes().to_vec();
        bytes.extend(revision.to_le_bytes());
        bytes.extend(2u16.to_le_bytes());
        bytes.extend(kind.to_le_bytes());
        for v in [id, 64, 0, 0, 0] {
            bytes.extend(v.to_le_bytes());
        }
        bytes
    }
    fn moving() -> Trial {
        Trial {
            phase: Phase::Moving {
                from: [0; 3],
                to: [64, 0, 0],
                before: 7,
            },
            generation: 1,
            started: Some(Instant::now()),
            ..Trial::default()
        }
    }
    #[test]
    fn following_finishes_from_a_fresh_party_snapshot_without_an_own_stop() {
        use crate::ig_api::live_state::Details;
        use crate::profiles::Profile;
        use crate::sessions::{Actor, Heartbeat, Member, Party, Registry};

        let mut registry = Registry::default();
        let roster = [1u32, 20].map(|id| Member {
            id,
            name: format!("P{id}"),
            level: 1,
            class_id: None,
            dead: Some(false),
            vitals: Default::default(),
        });
        let mut trial = moving();
        trial.following = true;
        let stamp = PositionStamp {
            incarnation: 1,
            revision: 1,
            tick_ms: 10,
        };
        trial.track_position(Some(stamp));
        trial.track_move(42);
        trial.move_tick = Some(20);
        trial
            .observe(&motion(5, 1, 8), 7, 1, &mut |_| Ok(()))
            .unwrap();
        let now = trial.started.unwrap() + Duration::from_secs(2);
        for member in &roster {
            let profile = Profile {
                id: member.id.into(),
                version: 1,
                account: member.id.into(),
                world: "LS".into(),
                character: member.name.clone(),
                key: format!("k{}", member.id),
            };
            let watch = registry.reserve(&profile, Default::default()).unwrap();
            watch.report(Heartbeat {
                at: now,
                pid: member.id,
                session: 7,
                generation: 1,
                own: member.id,
                dead: false,
                class_id: None,
                vitals: Default::default(),
                party: Party::Active {
                    leader: 20,
                    members: roster.to_vec(),
                    distribution: 0,
                },
            });
        }
        let watch = &registry.0[&1].watch;
        {
            let mut team = watch.team.lock().unwrap();
            team.generation = Some(1);
            team.formation.leaders.push(Actor {
                id: 20,
                incarnation: 2,
                kind: 1,
            });
        }
        let peer = &registry.0[&20].watch;
        let mut observer = Trial::new(1, false);
        let mut their_world = scene();
        their_world.own = actor(20, 1, 150);
        their_world.actors = vec![actor(1, 1, 63)];
        let mut details = Details::default();
        details.positions.insert(1, stamp);
        observer.observe_team(peer, &their_world, &details, now, 10, true);
        registry.link_party_observers(now);
        let mut world = scene();
        world.own.position = [0; 3];
        let mut events = Vec::new();
        let sent = trial
            .tick(
                watch,
                &world,
                &Session { id: 7, pid: 1 },
                now,
                &mut |event| {
                    events.push(event.to_owned());
                    Ok(())
                },
            )
            .unwrap();
        assert!(sent.is_none());
        assert!(matches!(trial.phase, Phase::Idle));
        assert!(events.iter().any(|event| event.contains("source=party")));
        assert!(watch.team.lock().unwrap().formation.assigned());
        assert_eq!(trial.follow_origin(&world), [63, 0, 0]);
        let later = now + Duration::from_secs(4);
        observer.observe_team(peer, &their_world, &details, later, 10, true);
        assert_eq!(peer.team.lock().unwrap().observed[&1].at, now);
    }

    #[test]
    fn party_confirmation_needs_a_matching_move_and_never_mutates_own_snapshot() {
        let mut trial = moving();
        let mut world = scene();
        world.own.position = [0; 3];
        let stamp = PositionStamp {
            incarnation: 1,
            revision: 1,
            tick_ms: 10,
        };
        trial.track_position(Some(stamp));
        trial.track_move(42);
        trial.move_tick = Some(20);
        trial.destination = Some([63, 0, 0]);
        let arrived = [62, 0, 0];
        let to = [64, 0, 0];
        assert!(!trial.confirm_follow(arrived, [0; 3], to));
        trial.following = true;
        assert!(!trial.confirm_follow([10, 0, 0], [0; 3], to));
        assert!(trial.confirm_follow(arrived, [0; 3], to));
        assert_eq!(trial.follow_origin(&world), arrived);
        assert_eq!(world.own.position, [0; 3]);
        trial.track_position(Some(PositionStamp {
            revision: 2,
            ..stamp
        }));
        assert_eq!(trial.follow_origin(&world), world.own.position);
        assert!(!trial.confirm_follow(arrived, [0; 3], to));
    }

    #[test]
    fn pause_stops_only_our_move_once_and_requires_a_new_server_position() {
        let session = Session { id: 7, pid: 1 };
        let mut world = scene();
        let watch = Watch::default();
        watch.paused.store(true, Ordering::Release);
        let mut record = |_: &str| Ok(());
        let stamp = PositionStamp {
            incarnation: 4,
            revision: 3,
            tick_ms: 100,
        };
        let mut requested = 7u32.to_le_bytes().to_vec();
        requested.extend(8u32.to_le_bytes());
        requested.extend(8u16.to_le_bytes());
        for v in [42u32, 1, 1] {
            requested.extend(v.to_le_bytes());
        }
        requested.extend(101u64.to_le_bytes());
        let mut trial = moving();
        trial.track_position(Some(stamp));
        trial.track_move(42);
        trial.observe(&requested, 7, 1, &mut record).unwrap();
        let now = Instant::now();
        let (kind, fields) = trial
            .tick(&watch, &world, &session, now, &mut record)
            .unwrap()
            .unwrap();
        assert_eq!(kind, 25);
        assert_eq!(fields, requested[14..]);
        assert!(trial
            .tick(&watch, &world, &session, now, &mut record)
            .unwrap()
            .is_none());
        world.revision += 1;
        trial
            .observe(&motion(6, 1, world.revision), 7, 1, &mut record)
            .unwrap();
        trial
            .tick(&watch, &world, &session, now, &mut record)
            .unwrap();
        assert!(trial.stopping.is_some());
        trial.track_position(Some(PositionStamp {
            revision: 4,
            tick_ms: 103,
            ..stamp
        }));
        trial
            .tick(&watch, &world, &session, now, &mut record)
            .unwrap();
        assert!(matches!(trial.phase, Phase::Idle));
        assert!(watch.action.lock().unwrap().contains("подтверждена"));

        for case in 0..5 {
            let mut trial = moving();
            trial.track_position(Some(stamp));
            if case != 0 {
                trial.track_move(if case == 1 { 43 } else { 42 });
            }
            trial.observe(&requested, 7, 1, &mut record).unwrap();
            match case {
                2 => trial.track_position(Some(PositionStamp {
                    incarnation: 5,
                    ..stamp
                })),
                3 => {
                    let mut manual = requested[..8].to_vec();
                    manual.extend(9u16.to_le_bytes());
                    manual.extend(&requested[14..]);
                    manual.extend([0; 25]);
                    trial.observe(&manual, 7, 1, &mut record).unwrap();
                }
                4 => trial.observe(&motion(6, 1, 9), 7, 1, &mut record).unwrap(),
                _ => {}
            }
            assert!(trial
                .tick(&watch, &world, &session, now, &mut record)
                .unwrap()
                .is_none());
            assert!(matches!(trial.phase, Phase::Idle));
        }
    }

    #[test]
    fn ranking_requires_known_class_and_uses_actual_position_then_id() {
        let mut w = scene();
        assert_eq!(nearest(&w, [0; 3]).unwrap().unwrap().id, 20);
        assert_eq!(nearest(&w, w.own.position).unwrap().unwrap().id, 30);
        w.actors[1].position[0] = 48;
        assert_eq!(nearest(&w, w.own.position).unwrap().unwrap().id, 20);
        w.excluded.as_mut().unwrap()[0].1 = 4;
        assert!(nearest(&w, w.own.position).is_err());
        w.excluded = None;
        w.actors[1].dead = true;
        assert!(nearest(&w, w.own.position).is_err());
        w.actors.remove(2);
        assert!(nearest(&w, w.own.position).unwrap().is_none());
    }
    #[test]
    fn only_a_new_own_position_unlocks_one_selection_after_a_second_snapshot() {
        for kind in [6, 25] {
            let mut t = moving();
            let mut w = scene();
            let session = Session { id: 7, pid: 1 };
            let watch = Watch::default();
            let mut record = |_: &str| Ok(());
            let now = Instant::now();
            for frame in [motion(5, 1, 8), motion(kind, 2, 8), motion(kind, 1, 7)] {
                t.observe(&frame, 7, 1, &mut record).unwrap();
                assert!(t
                    .tick(&watch, &w, &session, now, &mut record)
                    .unwrap()
                    .is_none());
                assert!(matches!(t.phase, Phase::Moving { .. }));
            }
            t.observe(&motion(kind, 1, 8), 7, 1, &mut record).unwrap();
            assert!(t
                .tick(&watch, &w, &session, now, &mut record)
                .unwrap()
                .is_none());
            if kind == 6 {
                w.actors.remove(2);
            }
            let id = if kind == 6 { 20u32 } else { 30 };
            assert_eq!(
                t.tick(&watch, &w, &session, now, &mut record).unwrap(),
                Some((6, id.to_le_bytes().to_vec()))
            );
            w.target_id = id;
            t.tick(&watch, &w, &session, now, &mut record).unwrap();
            assert!(matches!(t.phase, Phase::Selecting { .. }));
            w.revision += 1;
            t.tick(&watch, &w, &session, now, &mut record).unwrap();
            assert!(watch.action.lock().unwrap().contains("подтверждены"));
            assert!(matches!(t.phase, Phase::Idle));
        }
    }
    #[test]
    fn lost_selection_ack_requires_a_newer_matching_snapshot_without_another_command() {
        for (generation, revision, id, expected) in [
            (1, 9, 30, true),
            (2, 9, 30, false),
            (1, 8, 30, false),
            (1, 9, 20, false),
        ] {
            let watch = Watch::default();
            let mut t = moving();
            t.phase = Phase::Selecting {
                id: 30,
                kind: 2,
                before: 8,
            };
            let mut w = scene();
            w.target_id = id;
            w.revision = revision;
            w.generation = generation;
            t.reconcile(&w, &watch, &mut |_| Ok(())).unwrap();
            assert_eq!(watch.action.lock().unwrap().contains("выбрана"), expected);
            assert!(matches!(t.phase, Phase::Idle));
        }
    }

    #[test]
    fn destination_and_client_report_do_not_confirm_arrival_or_allow_selection() {
        let mut trial = moving();
        let mut world = scene();
        world.own.position = [0; 3];
        let watch = Watch::default();
        let mut client = 7u32.to_le_bytes().to_vec();
        client.extend(9u32.to_le_bytes());
        client.extend(10u16.to_le_bytes());
        client.extend(1u32.to_le_bytes());
        client.extend(1u32.to_le_bytes());
        client.extend(1000u64.to_le_bytes());
        for v in [57i32, 2, -9, 0] {
            client.extend(v.to_le_bytes());
        }
        for event in [motion(5, 1, 8), client.clone(), client] {
            trial.observe(&event, 7, 1, &mut |_| Ok(())).unwrap();
        }
        let start = trial.started.unwrap();
        for elapsed in [Duration::from_secs(5), DEADLINE] {
            let command = trial
                .tick(
                    &watch,
                    &world,
                    &Session { id: 7, pid: 1 },
                    start + elapsed,
                    &mut |_| Ok(()),
                )
                .unwrap();
            assert!(command.is_none());
        }
        assert!(matches!(trial.phase, Phase::Idle));
        assert!(watch
            .action
            .lock()
            .unwrap()
            .contains("не подтвердил позицию"));
    }

    #[test]
    fn cancellation_and_world_changes_never_replay_motion() {
        for case in 0..6 {
            let mut t = moving();
            let mut w = scene();
            let watch = Watch::default();
            let mut now = Instant::now();
            match case {
                0 => w.generation += 1,
                1 => t.observe(&motion(7, 1, 8), 7, 1, &mut |_| Ok(())).unwrap(),
                2 => watch.paused.store(true, Ordering::Release),
                3 => now += DEADLINE,
                4 => watch.stop(),
                _ => {
                    w.target_id = 30;
                    t.phase = Phase::Arrived(w.own.position);
                }
            }
            for _ in 0..2 {
                assert!(t
                    .tick(&watch, &w, &Session { id: 7, pid: 1 }, now, &mut |_| Ok(()))
                    .unwrap()
                    .is_none());
                assert!(matches!(t.phase, Phase::Idle));
            }
        }
    }
    #[test]
    fn short_step_requires_a_shared_database_even_when_a_map_is_next_to_the_executable() {
        let root = crate::run_log::create_run_directory(&std::env::temp_dir(), "stage2").unwrap();
        let kit = root.join("kit");
        let run = kit.join("logs/attempt");
        std::fs::create_dir_all(&run).unwrap();
        let file = root.join("17_22.l2j");
        std::fs::write(&file, [0u8, 0, 0].repeat(65536)).unwrap();
        let db = root.join("interlude.geodata.db");
        crate::geodata::build(&root, &db, "17_22", |_| Ok(())).unwrap();
        let mut w = scene();
        w.own.position = [-97000, 132000, 0];
        w.run_dir = Some((run, false));
        let session = Session { id: 7, pid: 1 };
        let missing = waypoint(&w, &session, &mut |_| Ok(())).unwrap_err();
        assert!(missing.starts_with("ERR-IG-034:"));
        assert!(missing.contains("Геодата"));
        let bundled = kit.join("interlude.geodata.db");
        std::fs::copy(&db, &bundled).unwrap();
        assert_eq!(
            waypoint(&w, &session, &mut |_| Ok(())).unwrap_err(),
            missing
        );
        let config = root.join("eidolon-geodata.path");
        std::fs::write(&config, root.join("absent").to_str().unwrap()).unwrap();
        assert!(waypoint(&w, &session, &mut |_| Ok(())).is_err());
        std::fs::write(&config, root.to_str().unwrap()).unwrap();
        std::fs::remove_file(bundled).unwrap();
        let mut t = Trial {
            phase: Phase::Ready,
            generation: 1,
            ..Trial::default()
        };
        let watch = Watch::default();
        let now = Instant::now();
        let mut manual = 7u32.to_le_bytes().to_vec();
        manual.extend(8u32.to_le_bytes());
        manual.extend(9u16.to_le_bytes());
        manual.extend(1u32.to_le_bytes());
        manual.extend(1u32.to_le_bytes());
        manual.extend(50u64.to_le_bytes());
        manual.extend([0; 25]);
        t.manual = Some(now - Duration::from_secs(20));
        t.observe(&manual, 7, 1, &mut |_| Ok(())).unwrap();
        let now = t.manual.unwrap();
        t.observe(&motion(25, 1, 9), 7, 1, &mut |_| Ok(())).unwrap();
        assert_eq!(t.manual, Some(now));
        assert!(t
            .tick(
                &watch,
                &w,
                &session,
                now + Duration::from_secs(29),
                &mut |_| Ok(())
            )
            .unwrap()
            .is_none());
        let (kind, bytes) = t
            .tick(&watch, &w, &session, now + QUIET, &mut |_| Ok(()))
            .unwrap()
            .unwrap();
        assert_eq!(kind, 24);
        assert_eq!(bytes.len(), 24);
        assert_eq!(point(&mut &bytes[12..]).unwrap(), [-96936, 132000, 0]);
        // На той же карте следование должно дождаться позиции и завершить отрезок без автовыбора.
        use crate::sessions::{Actor, Heartbeat, Party};
        let mut follow = Trial::new(1, false);
        let follower = Watch::default();
        let anchor = Actor {
            id: 20,
            incarnation: 7,
            kind: 1,
        };
        let mut details = super::super::live_state::Details::default();
        let stamp = PositionStamp {
            incarnation: 7,
            revision: 1,
            tick_ms: 500,
        };
        details.own_position = Some(stamp);
        details.positions.insert(20, stamp);
        w.actors = vec![ActorSummary {
            position: [-96600, 132000, 0],
            ..actor(20, 1, 0)
        }];
        follower.team.lock().unwrap().formation.leaders.push(anchor);
        let h = Heartbeat {
            at: Instant::now(),
            pid: 1,
            session: 7,
            generation: 1,
            own: 1,
            dead: false,
            vitals: Default::default(),
            class_id: None,
            party: Party::Solo,
        };
        follower.report(h);
        // Ведущий давно стоит на месте. Назначение ждёт, пока его позиция обновится.
        details.positions.insert(
            20,
            PositionStamp {
                tick_ms: 1,
                ..stamp
            },
        );
        follow.observe_team(&follower, &w, &details, Instant::now(), 109_001, true);
        let mut events = Vec::new();
        assert!(follow
            .team_tick(&follower, &w, &session, &mut |event| {
                events.push(event.to_owned());
                Ok(())
            })
            .unwrap()
            .is_none());
        assert!(events
            .iter()
            .any(|line| line.contains("reason=position_stale")));
        assert!(follower
            .action
            .lock()
            .unwrap()
            .contains("Переместите ведущего"));
        assert!(!follower.paused.load(Ordering::Acquire));

        details.positions.insert(
            20,
            PositionStamp {
                revision: 2,
                tick_ms: 109_300,
                ..stamp
            },
        );
        follow.observe_team(&follower, &w, &details, Instant::now(), 109_301, true);
        let (kind, fields) = follow
            .team_tick(&follower, &w, &session, &mut |_| Ok(()))
            .unwrap()
            .unwrap_or_else(|| panic!("Нет отрезка: {:?}", follower.action.lock().unwrap()));
        assert_eq!(kind, 24);
        let dest = point(&mut &fields[12..]).unwrap();
        assert!(dest[0] > w.own.position[0]);
        assert!(distance_squared(w.own.position, dest) <= 241 * 241);
        // Пока ведомый идёт, координаты видимого ведущего перестают обновляться.
        follow.observe_team(&follower, &w, &details, Instant::now(), 112_300, true);
        assert!(follow
            .team_tick(&follower, &w, &session, &mut |_| Ok(()))
            .unwrap()
            .is_none());
        w.own.position = dest;
        w.revision += 1;
        let mut stopped = motion(6, 1, w.revision);
        for (index, coordinate) in dest.into_iter().enumerate() {
            let offset = 16 + index * 4;
            stopped[offset..offset + 4].copy_from_slice(&coordinate.to_le_bytes());
        }
        follow.observe(&stopped, 7, 1, &mut |_| Ok(())).unwrap();
        assert!(follow
            .team_tick(&follower, &w, &session, &mut |_| Ok(()))
            .unwrap()
            .is_none());
        assert_eq!(*follower.action.lock().unwrap(), formation::ARRIVED);
        assert!(!follower.step_busy.load(Ordering::Acquire));
        assert!(!follower.paused.load(Ordering::Acquire));
        assert!(follow
            .team_tick(&follower, &w, &session, &mut |_| Ok(()))
            .unwrap()
            .is_none());
        w.actors[0].position[0] += 300;
        w.revision += 1;
        details.positions.insert(
            20,
            PositionStamp {
                revision: 3,
                tick_ms: 112_900,
                ..stamp
            },
        );
        follow.observe_team(&follower, &w, &details, Instant::now(), 112_901, true);
        let (kind, fields) = follow
            .team_tick(&follower, &w, &session, &mut |_| Ok(()))
            .unwrap()
            .expect("После новой позиции следование продолжается без ручного снятия паузы");
        assert_eq!(kind, 24);
        assert_eq!(point(&mut fields.as_slice()).unwrap(), dest);
        std::fs::remove_dir_all(root).unwrap();
    }
}
