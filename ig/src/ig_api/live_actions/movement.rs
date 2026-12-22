//! Выполнение отрезка и восстановление движения по наблюдениям текущей сессии.
use super::arrival::Arrival;
use super::{
    city, current_target, leg_timeout, ActionRun, ActorSummary, CorrectionHistory, Evidence,
    LegOutcome, LegSample, LocalMotion, MovementObservation, Progress, ReplanReason, RouteLeg,
    WalkMode, CLIENT_REPORT, INVALID_FRAME, LEG_BLOCKED, LEG_STALL, LEG_START_TIMEOUT,
    LEG_TOLERANCE, LEG_TOLERANCE_SQUARED, MAX_REPORT_PAUSE, MAX_TURN_DISTANCE, NPC_NEIGHBORHOOD,
    POLL_INTERVAL, RECOVERY_RADIUS, TRAPPED,
};
use crate::navigation::{Passage, LEG_TIMEOUT_PREFIX};
use crate::world::{distance_squared, Position};
use std::io::{Read, Write};
use std::thread;
use std::time::{Duration, Instant};

const FLOOR_PROBE_RADIUS: u32 = 16;

#[derive(Default)]
struct Travel {
    samples: u64,
    distance: f64,
    moving_ms: u64,
    still_ms: u64,
    gaps: u64,
}

impl Travel {
    fn add(&mut self, from: Position, to: Position, ms: u64) {
        let xy = (super::trail::xy(from, to) as f64).sqrt();
        if !(1..=1500).contains(&ms) || xy > 32.0 + ms as f64 / 3.0 || from[2].abs_diff(to[2]) > 64
        {
            self.gaps += 1;
        } else if xy == 0.0 {
            self.still_ms += ms;
        } else {
            self.samples += 1;
            self.distance += xy;
            self.moving_ms += ms;
        }
    }

    fn summary(&self, source: &str) -> String {
        let speed = if self.moving_ms == 0 {
            "unknown".to_owned()
        } else {
            format!("{:.1}", self.distance * 1000.0 / self.moving_ms as f64)
        };
        format!("event=city_travel source={source} speed_xy_per_s={speed} samples={} distance_xy={:.1} moving_ms={} still_ms={} excluded={}", self.samples, self.distance, self.moving_ms, self.still_ms, self.gaps)
    }
}

#[derive(Default)]
pub(super) struct MotionStats {
    client: Travel,
    world: Travel,
    leg_time: Duration,
    first_wait: Duration,
    waiting_since: Option<Instant>,
    pub(super) slow_sectors: u32,
    pub(super) unsafe_sectors: u32,
    pub(super) discarded: u32,
    pub(super) rejected_us: u128,
}

impl MotionStats {
    fn finish_wait(&mut self) {
        if let Some(started) = self.waiting_since.take() {
            self.first_wait += started.elapsed();
        }
    }

    pub(super) fn log(
        &self,
        search_us: u128,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        record(&self.client.summary("client_tick"))?;
        record(&self.world.summary("world_snapshot"))?;
        record(&format!(
            "event=city_time_stats leg_ms={} first_report_wait_ms={} search_us={search_us} slow_sectors={} slow_unsafe={} slow_discarded={} slow_rejected_us={}",
            self.leg_time.as_millis(), self.first_wait.as_millis(), self.slow_sectors,
            self.unsafe_sectors, self.discarded, self.rejected_us
        ))
    }
}

struct WorldWatch {
    revision: u32,
    changed: Instant,
}

impl WorldWatch {
    fn observe(&mut self, revision: u32, now: Instant) {
        if self.revision != revision {
            self.revision = revision;
            self.changed = now;
        }
    }

    fn diagnosis(&self, now: Instant, last_report: Instant) -> &'static str {
        if now.duration_since(last_report) < LEG_START_TIMEOUT {
            "recent_position"
        } else if now.duration_since(self.changed) < LEG_START_TIMEOUT {
            "position_stale"
        } else {
            "world_and_position_stale"
        }
    }

    fn divergent(&self, now: Instant, navigation: Position, world: Position) -> bool {
        // Одна неподвижная ревизия не доказывает разрыв связи. Досрочно
        // останавливаем только ожидание при длительном конфликте координат.
        now.duration_since(self.changed) >= Duration::from_secs(20)
            && super::trail::xy(navigation, world) > 256 * 256
    }
}

pub(super) enum Maneuver {
    ClientExit,
    Local(u32),
    Shortcut,
    ObservedReturn,
}

// В серии 0.2.77 после промежуточного Moved следующий отчёт приходил
// через 281–313 мс. Окно привязано к отчёту, а не к длительности команды.
const SETTLE: Duration = Duration::from_millis(450);

// Даже для проверки по карте нужен новый отчёт той же команды
// в одном опросе с остановкой и совпадение остановки со снимком.
fn stopped_pair(
    observation: MovementObservation,
    previous: Option<MovementObservation>,
    world: Position,
) -> Option<(Position, Position)> {
    let Some(("Stopped", stop)) = observation.actual else {
        return None;
    };
    let client = observation.client?;
    let (tick, position) = client.report?;
    let sent = client.observed_tick?;
    (observation.stale == 0
        && observation.destination.is_some()
        && previous.is_some_and(|old| {
            old.actual.is_none()
                && old.destination == observation.destination
                && old.client.is_some_and(|prior| {
                    prior.command_id == client.command_id
                        && prior.report.is_some_and(|(last, _)| tick > last)
                })
        })
        && tick > sent
        && stop == world
        && position[2].abs_diff(stop[2]) <= 16)
        .then_some((position, stop))
}

fn stop_basis(
    nav: &mut crate::navigation::Navigator,
    position: Position,
    stop: Position,
) -> Result<&'static str, String> {
    let gap = super::trail::xy(position, stop);
    if gap <= 16 * 16 {
        return Ok("strict");
    }
    if gap > 64 * 64 {
        return Ok("too_far");
    }
    let (Some((client_floor, true)), Some((server_floor, true))) =
        (nav.trail_floor(position)?, nav.trail_floor(stop)?)
    else {
        return Ok("floor_mismatch");
    };
    if client_floor.abs_diff(server_floor) > 16 {
        return Ok("floor_mismatch");
    }
    if !nav.can_walk(position, stop)? || !nav.can_walk(stop, position)? {
        return Ok("blocked");
    }
    Ok("bidirectional")
}

struct PendingEnd {
    command: u32,
    rejected_step: bool,
    since: Instant,
    settle: Duration,
    report: (u64, Position),
    end: Position,
    stale: u32,
}

impl PendingEnd {
    fn candidate(observation: MovementObservation, now: Instant) -> Option<Self> {
        let client = observation.client?;
        let report = client.report?;
        let end = observation.destination?;
        let position = report.1;
        // Короткий шаг вернулся к исходному XY, но сервер указал другую
        // высоту. Менять слой нельзя. После выдержки можно признать отказ.
        let length = super::trail::xy(client.origin, client.destination);
        let rejected_step = observation.stale == 0
            && position == client.origin
            && (32 * 32..=64 * 64).contains(&length)
            && super::trail::xy(position, end) <= 8 * 8
            && (17..=48).contains(&position[2].abs_diff(end[2]));
        // Клиент мог остановиться у препятствия или сместиться назад.
        // Здесь проверяем согласие с Moved, а не достижение исходной цели.
        if report.0 <= client.observed_tick?
            || observation.actual.is_some()
            || super::trail::xy(position, end) > 12 * 12
            || (position[2].abs_diff(end[2]) > 16 && !rejected_step)
        {
            return None;
        }
        // На большом остатке или при сносе назад назначение ещё менялось
        // через 528–532 мс в 0.2.77–78. Даём один дополнительный опрос.
        let remaining = super::trail::xy(position, client.destination);
        let settle = if rejected_step
            || remaining > 48 * 48
            || remaining > super::trail::xy(client.origin, client.destination)
        {
            SETTLE + POLL_INTERVAL
        } else {
            SETTLE
        };
        Some(Self {
            command: client.command_id,
            rejected_step,
            since: now,
            settle,
            report,
            end,
            stale: observation.stale,
        })
    }

    fn valid(&self, observation: MovementObservation, now: Instant) -> bool {
        now.duration_since(self.since) <= self.settle + POLL_INTERVAL
            && observation.client.is_some_and(|client| {
                client.command_id == self.command && client.report == Some(self.report)
            })
            && observation.destination == Some(self.end)
            && observation.actual.is_none()
            && observation.stale == self.stale
    }

    fn ready(&self, now: Instant) -> bool {
        now.duration_since(self.since) >= self.settle
    }

    fn reason(&self, leg: &RouteLeg) -> ReplanReason {
        if self.rejected_step {
            return ReplanReason::NoProgress;
        }
        if self.report.1[2].abs_diff(leg.waypoint[2]) > 48 {
            ReplanReason::HeightCorrection
        } else if super::trail::xy(self.report.1, leg.waypoint)
            >= super::trail::xy(leg.origin, leg.waypoint)
        {
            ReplanReason::NoProgress
        } else {
            ReplanReason::TurnClearance
        }
    }
}

impl ActionRun {
    pub(super) fn leave_trap(
        &mut self,
        stream: &mut (impl Read + Write),
        origin: Position,
        axis: usize,
        target: ActorSummary,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Position, String> {
        let attempts = self.steering.local_motion.tried.len();
        record(&format!(
            "event=route_trap_detected origin={origin:?} axis={axis} attempts={attempts}"
        ))?;
        if attempts >= 2 || self.steering.recovery.repeating(origin) {
            record("event=route_escape_fallback reason=lateral_limit strategy=return_or_step")?;
            return self.return_or_step(stream, origin, record);
        }
        self.refresh_doors(stream, &mut Evidence::Idle, origin, record)?;
        let nav = self.navigator.as_mut().unwrap();
        // На время отхода даже выбранная цель остаётся физическим препятствием.
        let occupied = (target.id != 0).then_some(target.position);
        let motion = &self.steering.local_motion;
        let mut candidate = nav.lateral_exit(origin, axis, &motion.tried, occupied)?;
        // Если Pawn совсем не сдвинулся, направление неудачной команды
        // не определяет ось прохода. Проверяем вторую ось до отправки команды.
        if candidate.is_none() && motion.span == [0, 0] {
            candidate = nav.lateral_exit(origin, 1 - axis, &motion.tried, occupied)?;
        }
        if let Some(point) = candidate {
            self.steering.local_motion.tried.push(point);
        }
        record(&format!(
            "event=route_escape_attempt origin={origin:?} exit={candidate:?} target_id={}",
            target.id
        ))?;
        let actual = match self.recover(stream, origin, candidate, None, record) {
            Ok(actual) => actual,
            Err(error) if error == TRAPPED => return Err(error),
            Err(error) => {
                record(&format!(
                    "event=route_escape_failed reason=unconfirmed error={error:?}"
                ))?;
                return Err(error);
            }
        };
        let nav = self.navigator.as_mut().unwrap();
        if actual[..2] == origin[..2]
            || actual[2].abs_diff(origin[2]) > 32
            || nav.trail_floor(actual)?.is_none()
        {
            record("event=route_escape_failed reason=wrong_floor")?;
            return Err(TRAPPED.into());
        }
        record(&nav.avoid_after_retreat(origin))?;
        self.route_position = Some(actual);

        self.steering.recoveries += 1;
        record(&format!(
            "event=route_escape_confirmed origin={origin:?} position={actual:?}"
        ))?;
        Ok(actual)
    }

    pub(super) fn recover_threshold(
        &mut self,
        stream: &mut (impl Read + Write),
        position: Position,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Position, String> {
        record(&format!("event=city_origin_lost position={position:?}"))?;
        self.steering
            .recovery
            .begin(position, "floor_lost", record)?;
        let episode = self.steering.recovery.id();
        let survey = self.city.as_mut().unwrap();
        let nav = self.navigator.as_mut().unwrap();
        let floor = nav.nearest_height(position)?;
        record(&format!(
            "event=city_floor_check position={position:?} floor={floor:?} episode={episode} tick={:?} trace={:?}", self.client_tick,
            survey.trace_return()
        ))?;
        if let Some(back) = survey.begin_threshold_return(position, nav)? {
            record(&format!(
                "event=city_threshold_return origin={position:?} back={back:?} episode={episode}"
            ))?;
            match self.probe_floor(stream, position, back, record) {
                Ok(actual) => {
                    self.navigator
                        .as_mut()
                        .unwrap()
                        .penalize_approach(actual, position)?;
                    record(&format!(
                        "event=city_origin_restored position={actual:?} episode={episode}"
                    ))?;
                    return Ok(actual);
                }
                Err(error) if error == TRAPPED => {
                    record(&format!(
                        "event=route_anchor_rejected episode={episode} reason=threshold_blocked"
                    ))?;
                }
                Err(error) => return Err(error),
            }
        }
        let here = self.route_position.unwrap_or(position);
        match self.return_or_step(stream, here, record) {
            Ok(actual) => {
                record(&format!(
                    "event=city_origin_restored position={actual:?} episode={episode}"
                ))?;
                Ok(actual)
            }
            Err(error) if error == TRAPPED => {
                // Последний снимок мог прийти уже после остановки Pawn.
                let world = self.snapshot(stream, &mut Evidence::Idle)?;
                self.update_actors(&world, 0);
                let current = self.route_position.unwrap_or(here);
                self.refresh_doors(stream, &mut Evidence::Idle, current, record)?;
                let nav = self.navigator.as_mut().unwrap();
                if nav.has_start_layer(current)? {
                    return Ok(current);
                }
                let survey = self.city.as_ref().unwrap();
                if let Some(exit) = nav.threshold_start(current, survey.bounds())? {
                    if survey.can_retry_exit(current, position) {
                        return self.probe_floor(stream, current, exit, record);
                    }
                }
                record(&format!("event=recovery_exhausted episode={episode} position={current:?} reason=no_supported_exit"))?;
                Err(format!(
                    "ERR-IG-036: в {current:?} нет опоры и проверенного пути назад, слой {floor:?}"
                ))
            }
            Err(error) => Err(error),
        }
    }

    pub(super) fn probe_floor(
        &mut self,
        stream: &mut (impl Read + Write),
        origin: Position,
        back: Position,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Position, String> {
        record(&format!(
            "event=geo_recovery_attempt origin={origin:?} destination={back:?}"
        ))?;
        let nav = self.navigator.as_mut().unwrap();
        nav.record_probe(origin, back, false);
        let actual = match self.walk_back(stream, origin, back, FLOOR_PROBE_RADIUS, record) {
            Err(error) if error == TRAPPED => {
                record(&format!("event=geo_recovery_rejected position={:?} destination={back:?} reason=unconfirmed_floor_or_path next=recover", self.route_position))?;
                return Err(error);
            }
            result => result?,
        };
        let nav = self.navigator.as_mut().unwrap();
        if !nav.has_start_layer(actual)? || actual[2].abs_diff(origin[2]) > 48 {
            record(&format!("event=geo_recovery_partial position={actual:?}"))?;
            return Err(TRAPPED.into());
        }
        nav.record_probe(origin, back, true);
        self.steering.recoveries += 1;
        record(&format!("event=geo_recovery_confirmed position={actual:?}"))?;
        Ok(actual)
    }

    pub(super) fn retreat(
        &mut self,
        stream: &mut (impl Read + Write),
        origin: Position,
        failed: Position,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Option<Position>, String> {
        let (Some(city), Some(nav)) = (&self.city, &mut self.navigator) else {
            return Ok(None);
        };
        let back = city.retreat_point(origin, nav)?;
        // Запоздалое уточнение может подтвердить движение по этому же ребру.
        // Несовпадение высот само по себе не доказывает блокировку.
        if origin[2].abs_diff(failed[2]) > 48 {
            nav.penalize_approach(origin, failed)?;
        } else {
            nav.block_exit(origin, failed)?;
        }
        record(&format!(
            "event=city_retreat origin={origin:?} back={back:?}"
        ))?;
        let actual = match self.recover(stream, origin, back, Some(failed), record) {
            Err(error)
                if error == TRAPPED
                    && self.route_position == Some(origin)
                    && self
                        .navigator
                        .as_mut()
                        .unwrap()
                        .trail_floor(origin)?
                        .is_some() =>
            {
                record("event=recovery_deferred reason=no_safe_step")?;
                return Ok(None);
            }
            result => result?,
        };
        record(&format!(
            "event=city_retreat_confirmed position={actual:?} avoided={origin:?}"
        ))?;
        Ok(Some(actual))
    }

    pub(super) fn maneuver(
        &mut self,
        stream: &mut (impl Read + Write),
        origin: Position,
        back: Position,
        mode: Maneuver,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<LegOutcome, String> {
        // Отступление выполняется вне цикла проверки плановых отрезков.
        self.check_crossing(origin, back);
        self.refresh_doors(stream, &mut Evidence::Idle, origin, record)?;
        let radius = match mode {
            Maneuver::ClientExit => {
                if self.route_position != Some(origin)
                    || !self.steering.trail.stable_height(origin)
                    || !self
                        .navigator
                        .as_mut()
                        .unwrap()
                        .client_exit_valid(origin, back)?
                {
                    return Err(TRAPPED.into());
                }
                RECOVERY_RADIUS
            }
            Maneuver::Local(radius) => radius,
            Maneuver::Shortcut | Maneuver::ObservedReturn => {
                let nav = self.navigator.as_mut().unwrap();
                let allowed = if matches!(mode, Maneuver::ObservedReturn) {
                    self.route_position == Some(origin) && nav.traced_step(origin, back)?
                } else {
                    nav.can_walk(origin, back)?
                };
                if !allowed {
                    return Err(TRAPPED.into());
                }
                RECOVERY_RADIUS
            }
        };
        let retreat = RouteLeg {
            origin,
            waypoint: back,
            next: None,
            source: WalkMode::Route,
        };
        let anchor = ActorSummary {
            id: 0,
            kind: 0,
            position: back,
            attackable: false,
            dead: false,
        };
        self.walk_leg(stream, &retreat, anchor, radius, None, record)
    }

    pub(super) fn start_leg(
        &mut self,
        stream: &mut (impl Read + Write),
        leg: &RouteLeg,
        target_id: u32,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Evidence, String> {
        if let Some(id) = self
            .navigator
            .as_ref()
            .and_then(|nav| nav.blocking_door(leg.origin, &[leg.waypoint]))
        {
            record(&format!("event=door_crossing_blocked door_id={id}"))?;
            return Err(LEG_BLOCKED.into());
        }
        let mut observation =
            MovementObservation::for_leg(self.oldest_revision, self.next_seq, leg);
        if let Some(client) = observation.client.as_mut() {
            client.return_corridor = self
                .navigator
                .as_ref()
                .and_then(|nav| nav.passage_to(leg.waypoint));
        }
        let mut movement = Vec::with_capacity(24);
        // Даже первый отрезок начинается в точке, использованной планировщиком.
        for coordinate in leg.origin {
            movement.extend(coordinate.to_le_bytes());
        }
        let ack = match leg.source {
            WalkMode::Single => {
                record(&format!(
                    "event=move_requested target_id={target_id} origin={:?} destination={:?} explicit_origin=true",
                    leg.origin, leg.waypoint
                ))?;
                "move_ack"
            }
            WalkMode::Route => {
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
        self.command(stream, 24, &movement, &mut evidence)?;
        record(&format!("event={ack} target_id={target_id} status=0"))?;
        Ok(evidence)
    }

    pub(super) fn walk_leg(
        &mut self,
        stream: &mut (impl Read + Write),
        leg: &RouteLeg,
        target: ActorSummary,
        radius: u32,
        corrections: Option<&mut CorrectionHistory>,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<LegOutcome, String> {
        let started = Instant::now();
        let outcome = self.execute_leg(stream, leg, target, radius, corrections, record);
        if let Some(city) = &mut self.city {
            city.metrics.finish_wait();
            city.metrics.leg_time += started.elapsed();
        }
        outcome
    }

    fn execute_leg(
        &mut self,
        stream: &mut (impl Read + Write),
        leg: &RouteLeg,
        target: ActorSummary,
        radius: u32,
        mut corrections: Option<&mut CorrectionHistory>,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<LegOutcome, String> {
        let crossing = self
            .navigator
            .as_ref()
            .and_then(|nav| nav.passage_to(leg.waypoint));
        if let Some(link) = crossing {
            let nav = self.navigator.as_mut().unwrap();
            if !Passage::near(leg.origin, link.start) || !nav.can_walk(leg.origin, link.start)? {
                return Ok(LegOutcome::Replan {
                    position: leg.origin,
                    target,
                    reason: ReplanReason::TurnClearance,
                });
            }
            if !nav.actors_clear(leg.origin, link.end) {
                record("event=passage_occupied")?;
                return Ok(LegOutcome::Replan {
                    position: leg.origin,
                    target,
                    reason: ReplanReason::ActorBlocking,
                });
            }
            record(&format!(
                "event=passage_requested target_id={} origin={:?} end={:?}",
                target.id, leg.origin, link.end
            ))?;
        }
        let planned = *leg;
        let mut movement = planned;
        let check_height = corrections
            .as_deref_mut()
            .is_some_and(|history| std::mem::take(&mut history.check_height));
        if check_height && crossing.is_none() {
            if let Some(nav) = self.navigator.as_mut() {
                if let Some(point) = nav.height_probe(leg.origin, leg.waypoint)? {
                    movement.waypoint = point;
                    movement.next = None;
                    record(&format!(
                        "event=route_height_probe origin={:?} point={point:?}",
                        leg.origin
                    ))?;
                }
            }
        }
        let mut arrival = Arrival::plan(
            self.navigator.as_mut(),
            planned,
            &self.steering.calibration,
            corrections.is_none() && target.id == 0 && planned.next.is_none(),
            check_height || crossing.is_some() || self.steering.returning,
        )?;
        let reserve = arrival.reserve(self.steering.reserve(&planned));
        if let (Some(nav), Some(next)) = (&mut self.navigator, planned.next) {
            let actor = (target.id != 0).then_some(target.position);
            if let Some(end) =
                nav.turn_extension(planned.origin, planned.waypoint, next, actor, reserve)?
            {
                movement.waypoint = end;
                record(&format!("event=route_lookahead pivot={:?} destination={end:?} next={next:?} reserve={reserve}", planned.waypoint))?;
            } else {
                let reason = if nav.precise() || nav.corridor_point(planned.waypoint) {
                    "corridor"
                } else if crossing.is_some() || nav.passage_to(next).is_some() {
                    "passage"
                } else if reserve < 32 {
                    "short_or_reverse"
                } else {
                    "clearance"
                };
                record(&format!(
                    "event=route_lookahead_limited pivot={:?} reason={reason}",
                    planned.waypoint
                ))?;
            }
        }
        // Подтверждение отправки, коррекция и тайм-аут относятся к реальному
        // назначению команды. Начало окна поворота остаётся привязано к плану.
        let requested = movement.waypoint;
        if let Some(nav) = self.navigator.as_mut() {
            arrival.normalize(
                nav,
                &mut movement,
                self.steering.calibration.ready(),
                (target.id != 0).then_some(target.position),
            )?;
        }
        let leg = &movement;
        let probing = check_height && planned.waypoint != leg.waypoint;
        let extension = if probing || requested == planned.waypoint {
            0
        } else {
            (distance_squared(planned.waypoint, leg.waypoint) as f64).sqrt() as u32
        };
        let command = self.next_seq;
        record(&format!(
            "event=route_arrival_plan command={command} mode={:?} clearance={} margin={} calibrated={} pivot={:?} requested={requested:?} predicted={:?} sent={:?}",
            arrival.precision, arrival.clearance, arrival.margin, self.steering.calibration.ready(),
            planned.waypoint, arrival.predicted, leg.waypoint
        ))?;
        let issued = Instant::now();
        let mut evidence = self.start_leg(stream, leg, target.id, record)?;
        if let Some(city) = &mut self.city {
            city.metrics.waiting_since = Some(issued);
        }
        let mut world_sample = None;
        let ack_ms = issued.elapsed().as_millis();
        let mut sent = false;
        let mut destination_seen = false;
        let previous_leg = corrections.as_deref().and_then(|history| history.previous);
        let mut correction_seen = false;
        let mut report_seen = false;
        let mut reset_speed = false;
        let mut last_poll = None;
        let started = Instant::now();
        let mut progress = Progress::new(leg, started);
        let mut watch = WorldWatch {
            revision: self.oldest_revision,
            changed: started,
        };
        let mut rechecked = false;
        let mut previous: Option<(Position, MovementObservation)> = None;

        let mut delay_logged = false;
        let mut silence_logged = false;
        let mut tracking_logged = false;
        let mut progress_logged = false;
        let mut resync = None;
        let mut pending_end = None;
        let mut timeout = leg_timeout(leg.origin, leg.waypoint);
        loop {
            let poll = Instant::now();
            let mut snapshot = self.snapshot(stream, &mut evidence)?;
            let query_ms = poll.elapsed().as_millis();
            if self.city.is_some()
                && target.id != 0
                && target.kind == 2
                && crossing.is_none()
                && !rechecked
                && !snapshot.actors.iter().any(|a| a.id == target.id)
                && matches!(&evidence, Evidence::Movement(obs) if obs.client.is_some_and(|c| c.report.is_some()))
            {
                rechecked = true;
                let revision = snapshot.revision;
                thread::sleep(POLL_INTERVAL);
                snapshot = self.snapshot(stream, &mut evidence)?;
                record(&format!(
                    "event=npc_visibility_recheck command={command} target_id={} before={revision} after={} visible={}",
                    target.id, snapshot.revision, current_target(&snapshot, target.id).is_ok()
                ))?;
            }
            if let Some(nav) = self.navigator.as_mut() {
                if self.steering.trail.flush(nav, crossing.is_some(), record)? {
                    self.steering.local_motion = LocalMotion::default();
                    self.steering.recovery.reset();
                    reset_speed = true;
                    if let Some(city) = &mut self.city {
                        city.reset_motion();
                    }
                }
            }
            let Evidence::Movement(observation) = evidence else {
                return Err(INVALID_FRAME.into());
            };
            let elapsed_ms = issued.elapsed().as_millis();
            if let Some(client) = observation.client {
                if let Some(tick) = client.observed_tick.filter(|_| !sent) {
                    let send_ms = client
                        .requested_tick
                        .and_then(|start| tick.checked_sub(start));
                    record(&format!("event=route_dispatch command={command} ack_ms={ack_ms} sent_tick={tick} send_ms={send_ms:?} since_command_ms={elapsed_ms}"))?;
                    sent = true;
                }
                if let Some((tick, _)) = client.report.filter(|_| !report_seen) {
                    let report_ms = client
                        .observed_tick
                        .and_then(|start| tick.checked_sub(start));
                    if let Some(ms) = report_ms {
                        self.steering.client_reports.push(ms.saturating_mul(1000));
                    }
                    record(&format!("event=route_first_position command={command} report_ms={report_ms:?} since_command_ms={elapsed_ms}"))?;
                    self.steering
                        .first_positions
                        .push(issued.elapsed().as_micros() as u64);
                    report_seen = true;
                }
            }
            if !destination_seen
                && (observation.destination.is_some() || observation.actual.is_some())
            {
                self.steering
                    .server_observations
                    .push(issued.elapsed().as_micros() as u64);
                record(&format!("event=route_server_observed command={command} since_command_ms={elapsed_ms} query_ms={query_ms} destination={:?}", observation.destination))?;
                if let (Some(server), Some(client), None) = (
                    observation.destination,
                    observation.client,
                    observation.actual,
                ) {
                    if client.observed_tick.is_some()
                        && client.destination == leg.waypoint
                        && !reset_speed
                    {
                        self.steering.calibration.observe(leg.waypoint, server);
                    }
                }
                destination_seen = true;
            }

            if query_ms >= 250 {
                record(&format!(
                    "event=route_slow_snapshot command={command} query_ms={query_ms}"
                ))?;
            }
            if let Some(traffic) = self.traffic.as_mut() {
                if last_poll.is_none_or(|last: Instant| last.elapsed() >= POLL_INTERVAL) {
                    traffic.poll(record)?;
                    last_poll = Some(Instant::now());
                }
            }
            // Опорная точка сектора или отхода не является объектом мира. Нулевой ID
            // не передаётся в игровых командах выбора и взаимодействия.
            let mut lost = false;
            let actor = if target.id == 0 {
                target
            } else if let Some(city) = &self.city {
                match current_target(&snapshot, target.id) {
                    Ok(actor)
                        if actor.kind == target.kind && city.bounds().contains(actor.position) =>
                    {
                        actor
                    }
                    _ => {
                        lost = true;
                        target
                    }
                }
            } else {
                let actor = current_target(&snapshot, target.id)?;
                if snapshot.target_id != target.id {
                    return Err("ERR-IG-022: цель сменилась во время подхода".into());
                }
                actor
            };
            let state = (snapshot.own.position, observation);
            let old = previous.map(|(_, old)| old);
            if let Some(("PositionValidated", server)) = observation.actual {
                if old.and_then(|prior| prior.actual) != observation.actual {
                    if let Some(previous_position) = progress.last_report {
                        if distance_squared(previous_position, server) > 96 * 96 {
                            reset_speed = true;
                            record(&format!(
                                "event=route_position_gap command={command} client={previous_position:?} server={server:?}"
                            ))?;
                        }
                    }
                }
            }
            let sample = observation.fresh_sample(old);
            if let Some(city) = &mut self.city {
                let metrics = &mut city.metrics;
                if sample.is_some() {
                    metrics.finish_wait();
                }
                let point = self.steering.world_position;
                let ms = issued.elapsed().as_millis() as u64;
                if let Some((last, prior)) = world_sample {
                    if point != prior && !reset_speed {
                        metrics.world.add(prior, point, ms - last);
                    }
                }
                if world_sample.is_none_or(|(_, prior)| prior != point) || reset_speed {
                    world_sample = Some((ms, point));
                }
                if sample.is_some() && !reset_speed {
                    if let (Some((last, prior)), Some((tick, point))) = (
                        old.and_then(|obs| obs.client?.report),
                        observation.client.and_then(|client| client.report),
                    ) {
                        metrics.client.add(prior, point, tick.saturating_sub(last));
                    }
                }
            }
            if previous != Some(state) {
                record(&format!(
                    "event=movement_observation navigation_position={:?} destination={:?} actual={:?} stale={} revision={} client={:?} world_position={:?}",
                    snapshot.own.position, observation.destination, observation.actual,
                    observation.stale, snapshot.revision, observation.client, self.steering.world_position
                ))?;
                previous = Some(state);
            }
            let now = Instant::now();
            watch.observe(snapshot.revision, now);
            if sample.is_some() {
                silence_logged = false;
            } else if self.city.is_some() && sent {
                let silence = now.duration_since(progress.last_report_at);
                let world = self.steering.world_position;
                let navigation = snapshot.own.position;
                let conflict = !report_seen && watch.divergent(now, navigation, world);
                if (!silence_logged && silence >= LEG_START_TIMEOUT) || conflict {
                    silence_logged = true;
                    let evidence = match observation.actual {
                        Some(("Stopped", _)) => "server_stop",
                        Some(_) => "server_correction",
                        None if !report_seen => "missing_first_report",
                        None => "reports_interrupted",
                    };
                    record(&format!(
                        "event=route_observation_health command={command} state={} revision={} unchanged_ms={} no_report_ms={} navigation={navigation:?} world={world:?} gap_xy={:.0} stop={conflict} evidence={evidence} gap_z={}",
                        watch.diagnosis(now, progress.last_report_at), snapshot.revision,
                        now.duration_since(watch.changed).as_millis(), silence.as_millis(),
                        (super::trail::xy(navigation, world) as f64).sqrt(), navigation[2].abs_diff(world[2])
                    ))?;
                }
                if conflict {
                    self.steering.arrival_stats.observe(
                        arrival.precision,
                        leg.origin,
                        observation,
                        None,
                        "timeout",
                    );
                    return Err("ERR-IG-025: нет первого отчёта клиента, мир не обновляется и координаты расходятся".into());
                }
            }

            let pending_pause = if self.navigator.is_some()
                && progress
                    .last_report
                    .is_some_and(|point| point != leg.origin)
            {
                progress.account_for_gap(now, sample.is_some(), target.id, record)?
            } else {
                Duration::ZERO
            };
            let discontinuous = reset_speed;
            if let Some((source, position)) = sample {
                self.steering.fresh_samples += 1;
                if corrections.is_some() {
                    self.steering
                        .recovery
                        .advance(position, planned.waypoint, record)?;
                }
                if delay_logged && progress.resume_after_delay(now) {
                    record(&format!(
                        "event=route_observation_resumed target_id={} wait_ms={} position={position:?}",
                        target.id, now.duration_since(started).as_millis()
                    ))?;
                }
                self.steering.local_motion.observe(position);
                self.route_position = Some(position);
                if let Some(city) = &mut self.city {
                    if !city.bounds().contains(position) {
                        return Err("ERR-IG-034: персонаж покинул границы города".into());
                    }

                    let trace = if crossing.is_none() && corrections.is_some() && !reset_speed {
                        self.steering.trail.recent_pair
                    } else {
                        None
                    };
                    city.track_motion(position, actor, leg.waypoint, trace, record)?;
                    if let Some(nav) = self.navigator.as_mut().filter(|_| corrections.is_some()) {
                        if nav.has_start_layer(position)? {
                            city.cover_nearby(position, nav, record)?;
                        }
                    }
                    // Сначала нужно выйти из разрыва на известный участок пола.
                    if lost && crossing.is_none() {
                        return Err(city::TARGET_LOST.into());
                    }
                }
                let interval = now.duration_since(progress.last_report_at);
                progress.observe(position, leg.waypoint, now);
                if reset_speed {
                    progress.reset_speed(now);
                    self.steering.travel = None;
                    reset_speed = false;
                }
                self.steering.observe(progress.speed(), interval, ack_ms);
                let turn_limit =
                    arrival.turn_limit(progress.observed_turn_distance(&planned, interval, ack_ms));
                let remaining = (distance_squared(position, planned.waypoint) as f64).sqrt();
                self.update_actors(&snapshot, target.id);
                if self.steering.trail.returning
                    && position != leg.origin
                    && distance_squared(position, leg.waypoint) <= u128::from(radius).pow(2)
                {
                    return Ok(LegOutcome::Arrived(position, source, actor.position));
                }
                if self.city.is_some()
                    && crossing.is_none()
                    && corrections.is_some()
                    && !self.navigator.as_mut().unwrap().has_start_layer(position)?
                {
                    self.update_actors(&snapshot, 0);
                    record(&format!(
                        "event=route_floor_lost command={command} position={position:?}"
                    ))?;
                    return Ok(LegOutcome::Replan {
                        position,
                        target: actor,
                        reason: ReplanReason::HeightCorrection,
                    });
                }
                if probing
                    && position != leg.origin
                    && distance_squared(position, leg.waypoint) <= 16 * 16
                {
                    return Ok(LegOutcome::Replan {
                        position,
                        target: actor,
                        reason: ReplanReason::TurnClearance,
                    });
                }
                // Пауза опроса сама по себе не подтверждает остановку.
                let clipped = if self.city.is_some()
                    && corrections.is_some()
                    && !lost
                    && actor.position == target.position
                {
                    observation.clipped_endpoint(planned.waypoint, position)
                } else {
                    None
                };
                if let Some(end) = clipped {
                    record(&format!(
                        "event=route_clip_confirmed command={command} position={position:?} end={end:?} waypoint={:?} passage={}",
                        planned.waypoint, crossing.is_some()
                    ))?;
                }
                let stationary = observation
                    .client
                    .is_some_and(|client| client.passage_stalled(LEG_STALL));
                if stationary && crossing.is_some() {
                    record(&format!(
                        "event=passage_stalled position={position:?} anchor={:?}",
                        observation.client.and_then(|client| client.progress_anchor)
                    ))?;
                }
                let unambiguous = !lost && !discontinuous && actor.position == target.position;
                let regional_turn = match self.navigator.as_mut() {
                    Some(nav) if unambiguous && self.city.is_some() && leg.next.is_some() => {
                        arrival.allows_turn(nav, leg, &observation)?
                    }
                    _ => false,
                };
                let can_check_endpoint =
                    self.city.is_some() && crossing.is_none() && !probing && unambiguous;
                let mut near_endpoint = can_check_endpoint && observation.near_endpoint();
                if can_check_endpoint
                    && !near_endpoint
                    && actor.id == 0
                    && radius == RECOVERY_RADIUS
                    && leg.next.is_none()
                    && source == CLIENT_REPORT
                    && observation
                        .recovery_endpoint(self.navigator.as_mut().unwrap(), leg.waypoint)?
                {
                    near_endpoint = true;
                    record(&format!("event=route_recovery_endpoint command={command} position={position:?} server={:?}", observation.destination))?;
                }
                if can_check_endpoint
                    && !near_endpoint
                    && actor.id == 0
                    && radius == FLOOR_PROBE_RADIUS
                    && source == CLIENT_REPORT
                {
                    if let Some(nav) = self.navigator.as_mut() {
                        near_endpoint = Arrival::floor_endpoint(nav, leg, &observation)?;
                        if near_endpoint {
                            record(&format!("event=geo_recovery_endpoint position={position:?} server={:?} waypoint={:?} action=check_path", observation.destination, leg.waypoint))?;
                        }
                    }
                }
                let report = LegSample {
                    position,
                    source,
                    near_endpoint,
                    stalled: clipped.is_some()
                        || stationary
                        || now.duration_since(progress.last_progress) >= LEG_STALL,
                    turn_distance: if remaining <= f64::from(turn_limit) {
                        turn_limit + extension
                    } else {
                        turn_limit
                    },
                };
                let outcome = if let Some(link) = crossing {
                    let mut result =
                        self.cross_passage(leg, link, actor, radius, report, record)?;
                    if let Some(LegOutcome::ReturnFromPassage { target: goal, .. }) = &mut result {
                        if lost {
                            *goal = None;
                        }
                        self.update_actors(&snapshot, 0);
                        let corridor = observation.client.and_then(|client| client.return_corridor);
                        let nav = self.navigator.as_ref().unwrap();
                        if corridor != Some(link) || !nav.actors_clear(position, leg.origin) {
                            record("event=passage_return_blocked")?;
                            return Err(
                                "ERR-IG-025: обратный путь по проходу не подтверждён".into()
                            );
                        }
                    } else if lost && result.is_some() {
                        return Err(city::TARGET_LOST.into());
                    }
                    result
                } else {
                    let stationary = self.city.is_some()
                        && source == CLIENT_REPORT
                        && actor.position == target.position;
                    if let Some(history) = corrections.as_deref_mut().filter(|_| stationary) {
                        if !correction_seen {
                            history.observe(leg.waypoint, Some(position));
                            correction_seen = true;
                        } else {
                            history.refine(leg.waypoint, Some(position));
                        }
                        let obstacle = observation.client.and_then(|client| {
                            // Оба отчёта могут прийти в одном опросе. Опора сбрасывается
                            // при продвижении и при потере непрерывности наблюдения.
                            history.obstacle(client, client.progress_anchor, Some(position))
                        });
                        // При четвёртом отказе сначала пробуем поперечный выход из ловушки.
                        if let Some(center) = obstacle.filter(|_| {
                            self.steering.local_motion.failures < 3
                                && self
                                    .navigator
                                    .as_ref()
                                    .is_some_and(|nav| nav.actors_clear(position, leg.waypoint))
                        }) {
                            record(&format!(
                                "event=route_stationary command={command} position={position:?} destination={center:?} repeated={}",
                                history.repeated
                            ))?;
                            return Ok(LegOutcome::Replan {
                                position,
                                target: actor,
                                reason: ReplanReason::BlockedArea(center),
                            });
                        }
                    }
                    let result = self.evaluate_position(leg, target, actor, radius, report)?;
                    if result.is_none()
                        && can_check_endpoint
                        && corrections.is_some()
                        && actor.kind == 2
                        && source == CLIENT_REPORT
                        && !self.steering.returning
                    {
                        if let (Some((client, stop)), Some(nav)) = (
                            stopped_pair(observation, old, self.steering.world_position),
                            self.navigator.as_mut(),
                        ) {
                            let basis = stop_basis(nav, client, stop)?;
                            let gap = (super::trail::xy(client, stop) as f64).sqrt();
                            record(&format!("event=route_stop_check command={command} basis={basis} gap_xy={gap:.1} gap_z={}", client[2].abs_diff(stop[2])))?;
                            if matches!(basis, "strict" | "bidirectional") {
                                record(&format!(
                                    "event=route_stopped_replan command={command} position={position:?} server={stop:?} waypoint={:?}",
                                    leg.waypoint
                                ))?;
                                return Ok(LegOutcome::Replan {
                                    position,
                                    target: actor,
                                    reason: ReplanReason::NoProgress,
                                });
                            }
                        }
                    }
                    // Область дополняет обычное окно поворота. Приоритет остаётся
                    // у прибытия и отказов, включая смену слоя и потерю цели.
                    let result = match result {
                        None if regional_turn => Some(LegOutcome::Turn(position)),
                        other => other,
                    };
                    let slope_mismatch = radius == crate::navigation::SECTOR_RADIUS
                        && target.id == 0
                        && corrections.is_some()
                        && observation
                            .client
                            .is_some_and(|client| client.slope_mismatch());
                    if result.is_none()
                        && stationary
                        && !lost
                        && (slope_mismatch
                            || observation.client.is_some_and(|client| {
                                client.ended_at_previous_waypoint(previous_leg)
                            }))
                        && self
                            .navigator
                            .as_ref()
                            .is_some_and(|nav| !nav.precise() && !nav.corridor_point(leg.waypoint))
                    {
                        let event = if slope_mismatch {
                            "route_slope_mismatch"
                        } else {
                            "route_short_stop"
                        };
                        record(&format!(
                            "event={event} command={command} position={position:?} waypoint={:?}",
                            leg.waypoint
                        ))?;
                        return Ok(LegOutcome::Replan {
                            position,
                            target: actor,
                            reason: ReplanReason::NoProgress,
                        });
                    }
                    if result.is_none() && leg.next.is_some() && position != leg.origin {
                        if let Some(nav) = self.navigator.as_mut() {
                            if !nav.within_corridor(leg.origin, leg.waypoint, position)?
                                && !nav.can_walk(position, leg.waypoint)?
                            {
                                record(&format!("event=route_corridor_deviation command={command} position={position:?} waypoint={:?}", leg.waypoint))?;
                                return Ok(LegOutcome::Replan {
                                    position,
                                    target: actor,
                                    reason: ReplanReason::TurnClearance,
                                });
                            }
                            if !progress_logged
                                && progress.best_distance
                                    < distance_squared(leg.origin, leg.waypoint)
                            {
                                progress_logged = true;
                                record(&format!("event=route_progress command={command} position={position:?} remaining={remaining:.1}"))?;
                            }
                        }
                    }
                    result
                };
                if outcome.is_none() && planned.next.is_some() && position != leg.origin {
                    let reason = if remaining > f64::from(turn_limit) {
                        "before_window"
                    } else if crossing.is_some() {
                        "passage"
                    } else {
                        "clearance"
                    };
                    record(&format!("event=route_turn_wait command={command} reason={reason} remaining={remaining:.1} limit={turn_limit} interval_ms={}", interval.as_millis()))?;
                }
                if !tracking_logged
                    && actor.kind == 2
                    && actor.position != target.position
                    && matches!(outcome, None | Some(LegOutcome::Turn(_)))
                {
                    record(&format!(
                        "event=npc_route_kept target_id={} anchor={:?} current={:?} position={position:?}",
                        target.id, target.position, actor.position
                    ))?;
                    tracking_logged = true;
                }
                if let Some(outcome) = outcome {
                    let action = match &outcome {
                        LegOutcome::Arrived(..) => "arrived",
                        LegOutcome::Turn(_) => "turn",
                        LegOutcome::Replan { reason, .. } => reason.label(),
                        LegOutcome::ReturnFromPassage { .. } => "return",
                    };
                    self.steering.arrival_stats.observe(
                        arrival.precision,
                        leg.origin,
                        observation,
                        Some(position),
                        if matches!(outcome, LegOutcome::Replan { .. }) {
                            "replan"
                        } else {
                            action
                        },
                    );
                    if let Some(server) = observation.destination {
                        let (along, across) = Arrival::offsets(leg.origin, server, position);
                        if unambiguous
                            && (near_endpoint || regional_turn)
                            && observation.actual.is_none()
                            && corrections.is_some()
                            && matches!(outcome, LegOutcome::Turn(_) | LegOutcome::Arrived(..))
                        {
                            self.steering.calibration.record_residual(position, server);
                        }
                        record(&format!(
                            "event=route_arrival_result command={command} mode={:?} server={server:?} actual={position:?} server_correction={:?} residual_xy={:.2} residual_z={} regional_turn={regional_turn} speed={:.1} interval_ms={} along={along:.2} across={across:.2} decision={action}",
                            arrival.precision, observation.actual, (super::trail::xy(position, server) as f64).sqrt(), position[2].abs_diff(server[2]),progress.speed(),interval.as_millis()
                        ))?;
                    }
                    if near_endpoint
                        && (remaining > f64::from(LEG_TOLERANCE) || radius == RECOVERY_RADIUS)
                    {
                        record(&format!(
                            "event=route_near_endpoint command={command} position={position:?} destination={:?} waypoint={:?} pivot={:?} remaining={remaining:.1} action={action}",
                            observation.destination, leg.waypoint, planned.waypoint
                        ))?;
                    }
                    if matches!(outcome, LegOutcome::Turn(_) | LegOutcome::Arrived(..)) {
                        if matches!(outcome, LegOutcome::Turn(_)) {
                            let command_remaining =
                                (distance_squared(position, leg.waypoint) as f64).sqrt();
                            let stats = &mut self.steering;
                            stats.turns += 1;
                            if observation
                                .destination
                                .is_some_and(|point| point != leg.waypoint)
                            {
                                stats.corrections_kept += 1;
                                record(&format!("event=route_correction_ignored command={command} position={position:?} destination={:?}", observation.destination))?;
                            }
                            if remaining > f64::from(LEG_TOLERANCE) {
                                record(&format!("event=route_waypoint_skipped command={command} position={position:?} pivot={:?}", planned.waypoint))?;
                            }
                            stats.extended += u32::from(extension > 0);
                            stats.early += u32::from(command_remaining > f64::from(LEG_TOLERANCE));
                            record(&format!(
                                "event=route_turn remaining={remaining:.1} limit={turn_limit} speed={:.1} command_remaining={command_remaining:.1} extension={extension} turns={} extended={} early={} mean_report_ms={}",
                                progress.speed(), stats.turns, stats.extended, stats.early,
                                stats.interval_ms / u64::from(stats.reports.max(1)),
                            ))?;
                        }
                        record(&format!("event=route_leg_confirmed target_id={} position={position:?} source={source}", target.id))?;
                    }
                    return Ok(outcome);
                }
            }
            // Сначала обрабатываем обычное достижение и безопасный поворот.
            // Неоднозначный остаток разрешает только пересчёт с позиции клиента.
            if sample.is_some() {
                pending_end = if self.city.is_some()
                    && crossing.is_none()
                    && !probing
                    && (corrections.is_some() || radius == RECOVERY_RADIUS || radius == 8)
                    && !discontinuous
                    && !lost
                    && actor.position == target.position
                {
                    PendingEnd::candidate(observation, now)
                } else {
                    None
                };
            }
            if let Some(end) = &pending_end {
                if !end.valid(observation, now)
                    || discontinuous
                    || self.client_tick != Some(end.report.0)
                    || self.route_position != Some(end.report.1)
                    || actor.position != target.position
                    || lost
                {
                    pending_end = None;
                } else if end.ready(now) {
                    let reason = end.reason(leg);
                    let position = end.report.1;
                    if end.rejected_step {
                        record(&format!("event=route_step_rejected command={command} position={position:?} destination={:?} reason=origin_height_conflict", end.end))?;
                    }
                    self.steering.arrival_stats.observe(
                        arrival.precision,
                        leg.origin,
                        observation,
                        Some(position),
                        "replan",
                    );
                    self.steering.trail.settled += 1;
                    record(&format!(
                        "event=route_endpoint_replan command={command} position={position:?} end={:?} waypoint={:?} reason={} wait_ms={}",
                        end.end, leg.waypoint, reason.label(), now.duration_since(end.since).as_millis()
                    ))?;
                    return Ok(LegOutcome::Replan {
                        position,
                        target: actor,
                        reason,
                    });
                }
            }
            let waiting_for_start = progress.last_report.is_none();
            let elapsed = progress.started.elapsed().saturating_sub(pending_pause);
            let limit = observation.position_timeout(waiting_for_start, timeout);
            // Продление однократное. Бюджет цели и ожидание позиции остаются общими.
            if elapsed >= limit
                && timeout == Duration::from_secs(20)
                && self.city.is_some()
                && crossing.is_none()
                && !probing
                && sent
                && !reset_speed
                && progress.advancing_on_long_leg(now)
                && elapsed < limit + progress.extension()
            {
                timeout += progress.extension();
                record(&format!(
                    "event=route_leg_extended command={command} timeout_ms={} remaining={:.0}",
                    timeout.as_millis(),
                    (progress.best_distance as f64).sqrt()
                ))?;
                continue;
            }
            if self.navigator.is_some() && elapsed >= limit {
                if sample.is_none() && !waiting_for_start && sent && self.city.is_some() {
                    let first_wait = resync.is_none();
                    let until = *resync
                        .get_or_insert(now + MAX_REPORT_PAUSE.saturating_sub(progress.pause_used));
                    if now < until {
                        if first_wait {
                            record(&format!(
                                "event=route_wait_position command={command} last={:?}",
                                progress.last_report
                            ))?;
                            self.refresh_doors(
                                stream,
                                &mut evidence,
                                self.route_position.unwrap_or(leg.origin),
                                record,
                            )?;
                        }
                        thread::sleep(POLL_INTERVAL);
                        continue;
                    }
                    record(&format!("event=route_observation_lost command={command}"))?;
                }
                self.steering.arrival_stats.observe(
                    arrival.precision,
                    leg.origin,
                    observation,
                    progress.last_report,
                    "timeout",
                );
                record(&format!("event=route_leg_timeout command={command} origin={:?} waypoint={:?} last_report={:?} tick={:?} crossing={} elapsed_ms={} state={} world_position={:?} revision={}",
                    leg.origin, leg.waypoint, progress.last_report, self.client_tick, crossing.is_some(), elapsed.as_millis(),
                    watch.diagnosis(now, progress.last_report_at), self.steering.world_position, snapshot.revision))?;
                if crossing.is_some() {
                    record("event=passage_unconfirmed")?;
                    return self.expired_leg(leg, actor, None, progress.last_report);
                }
                let result = self.expired_leg(leg, actor, sample, progress.last_report);
                if let Err(error) = &result {
                    if self
                        .city
                        .as_ref()
                        .is_some_and(|city| city.active_destination())
                        && !probing
                    {
                        record(&format!(
                            "event=route_leg_failed command={command} error={error:?}"
                        ))?;
                        return Err(city::LEG_EXPIRED.into());
                    }
                }
                return result;
            }
            if self.navigator.is_some()
                && waiting_for_start
                && elapsed >= LEG_START_TIMEOUT
                && !delay_logged
            {
                record(&format!(
                    "event=route_observation_delayed target_id={} timeout_ms={}",
                    target.id,
                    limit.as_millis()
                ))?;
                delay_logged = true;
            }
            let interval = if self.navigator.is_some() && (leg.next.is_some() || target.id != 0) {
                progress.poll_interval(&planned, now)
            } else {
                POLL_INTERVAL
            };
            let wait = pending_end.as_ref().map_or(interval, |end| {
                interval.min(end.settle.saturating_sub(end.since.elapsed()))
            });
            thread::sleep(wait);
        }
    }

    pub(super) fn expired_leg(
        &self,
        leg: &RouteLeg,
        actor: ActorSummary,
        sample: Option<(&'static str, Position)>,
        last_report: Option<Position>,
    ) -> Result<LegOutcome, String> {
        // Для обхода можно восстановить путь только по новому отчёту этого опроса.
        // Последняя известная позиция после потери связи годится лишь для журнала.
        if self.city.is_some() {
            if let Some((_, position)) = sample.filter(|(_, point)| *point != leg.origin) {
                return Ok(LegOutcome::Replan {
                    position,
                    target: actor,
                    reason: ReplanReason::LegTimeout,
                });
            }
        }
        let last =
            last_report.map_or_else(|| "нет отчёта".to_owned(), |point| format!("{point:?}"));
        Err(format!(
            "{LEG_TIMEOUT_PREFIX} {:?} не подтверждён, последняя позиция клиента {last}",
            leg.waypoint
        ))
    }

    // Только свежий отчёт о положении связывает два участка пола.
    // Пока Pawn внутри разрыва, обычный поворот по геодате невозможен.
    pub(super) fn cross_passage(
        &mut self,
        leg: &RouteLeg,
        link: Passage,
        actor: ActorSummary,
        radius: u32,
        sample: LegSample,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Option<LegOutcome>, String> {
        let nav = self.navigator.as_mut().unwrap();
        let position = sample.position;
        let replan = |reason| {
            Some(LegOutcome::Replan {
                position,
                target: actor,
                reason,
            })
        };
        let initial_exit = self.city.as_ref().and_then(city::Survey::initial_exit) == Some(link);
        if Passage::near(position, link.end)
            && nav.passage_landing(position, link.end, initial_exit)?
        {
            if initial_exit && distance_squared(position, link.end) > u128::from(radius).pow(2) {
                return Ok(None);
            }
            nav.record_passage(link, true);
            record(&format!(
                "event=passage_confirmed position={position:?} start={:?} end={:?} source={}",
                link.start, link.end, sample.source
            ))?;
            if initial_exit {
                return Ok(Some(LegOutcome::Arrived(position, sample.source, link.end)));
            }
            if let Some(next) = leg.next {
                return Ok(if nav.can_walk(position, next)? {
                    Some(LegOutcome::Turn(position))
                } else {
                    replan(ReplanReason::TurnClearance)
                });
            }
            return self.evaluate_position(leg, actor, actor, radius, sample);
        }
        if sample.stalled {
            let occupied = !nav.actors_clear(position, link.end);
            if occupied {
                record("event=passage_occupied")?;
            }
            let on_start = nav.clear_to_target(position, link.start)?;
            let on_end = nav.clear_to_target(position, link.end)?;
            if !on_start
                && !on_end
                && self.city.is_some()
                && link.contains(position)
                && position != leg.origin
            {
                return Ok(Some(LegOutcome::ReturnFromPassage {
                    position,
                    link,
                    target: Some(actor),
                    occupied,
                }));
            }
            if occupied && (on_start || on_end) {
                return Ok(replan(ReplanReason::ActorBlocking));
            }
            if on_start && !on_end {
                nav.reject_passage(link, position, true, record)?;
                record(&format!(
                    "event=passage_rejected position={position:?} start={:?} end={:?}",
                    link.start, link.end
                ))?;
                return Ok(replan(ReplanReason::PassageRejected));
            }
            if on_end {
                return Ok(replan(ReplanReason::TurnClearance));
            }
        }
        Ok(None)
    }

    pub(super) fn evaluate_position(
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
            near_endpoint,
            stalled,
            turn_distance,
        } = sample;
        let moved = actor.position != target.position;
        if moved && self.navigator.is_none() {
            return Err("ERR-IG-022: цель переместилась во время подхода".into());
        }
        let remaining = distance_squared(position, leg.waypoint);
        let near_waypoint = remaining <= LEG_TOLERANCE_SQUARED;
        let maneuver = actor.id == 0 && radius == RECOVERY_RADIUS && leg.next.is_none();
        let floor_probe = actor.id == 0 && radius == FLOOR_PROBE_RADIUS && leg.next.is_none();
        let reached = if floor_probe && near_endpoint && source == CLIENT_REPORT {
            // Отчёт уже достиг скорректированного конца. Ждать новых пакетов
            // у порога бессмысленно, если до исходной точки нет прохода.
            let nav = self.navigator.as_mut().unwrap();
            if super::trail::xy(position, leg.waypoint) > u128::from(radius).pow(2)
                || position[2].abs_diff(leg.waypoint[2]) > 16
                || !nav.has_start_layer(position)?
                || !nav.can_walk(position, leg.waypoint)?
            {
                return Err(TRAPPED.into());
            }
            true
        } else if actor.id != 0 && self.dialog_only() {
            actor.kind == 2
                && !actor.attackable
                && leg.next.is_none()
                && (near_waypoint || near_endpoint)
                && self
                    .navigator
                    .as_mut()
                    .unwrap()
                    .can_request_dialog(position, actor.position)?
        } else if maneuver && near_endpoint && remaining > u128::from(radius).pow(2) {
            // Только обычный отход и возврат по следам. Пробы пола
            // и обратный переход через разрыв сохраняют свой радиус.
            super::trail::xy(position, leg.waypoint) <= 16 * 16
                && position[2].abs_diff(leg.waypoint[2]) <= 32
                && self
                    .navigator
                    .as_mut()
                    .unwrap()
                    .can_walk(position, leg.waypoint)?
        } else {
            distance_squared(position, actor.position) <= u128::from(radius).pow(2)
                && self
                    .navigator
                    .as_ref()
                    .is_none_or(|nav| nav.accepts_sector_end(position, actor.position, radius))
                && self.clear_to_target(position, actor.position)?
        };
        if reached {
            if position != leg.origin || (moved && self.city.is_some()) {
                return Ok(Some(LegOutcome::Arrived(position, source, actor.position)));
            }
            if moved {
                return Err(
                    "ERR-IG-022: цель приблизилась без подтверждения движения персонажа".into(),
                );
            }
        }
        // Пока NPC далеко, сохраняем маршрут к исходной окрестности. Даже за
        // близкой стеной обход может быть длинным, поэтому проверяем прямую.
        let track_now = moved
            && (actor.kind != 2
                || (leg.next.is_none() && near_waypoint)
                || (distance_squared(position, target.position) <= NPC_NEIGHBORHOOD
                    && self.clear_to_target(position, target.position)?)
                || (distance_squared(position, actor.position) <= NPC_NEIGHBORHOOD
                    && self.clear_to_target(position, actor.position)?));
        if track_now {
            return Ok(Some(LegOutcome::Replan {
                position,
                target: actor,
                reason: ReplanReason::TargetMoved,
            }));
        }

        let short_sector_retry = remaining > 16 * 16
            && remaining <= LEG_TOLERANCE_SQUARED
            && position == leg.origin
            && source == CLIENT_REPORT
            && target.id == 0
            && radius == crate::navigation::SECTOR_RADIUS
            && self
                .navigator
                .as_ref()
                .is_some_and(|nav| nav.repeated_stall(position, target.position));
        let short_turn = self.city.is_some()
            && leg.next.is_some()
            && position == leg.origin
            && remaining <= 48 * 48
            && (remaining > LEG_TOLERANCE_SQUARED || short_sector_retry);
        let stopped = stalled || short_turn;
        let near_turn = position != leg.origin && near_waypoint;

        if let Some(navigator) = self.navigator.as_mut() {
            // На коротком повороте клиент иногда сообщает только исходную точку.
            if position == leg.origin
                && (remaining <= 16 * 16 || (target.id != 0 && near_waypoint))
                && source == CLIENT_REPORT
                && leg.next.is_some()
                && self.city.is_some()
            {
                return Ok(Some(LegOutcome::Replan {
                    position,
                    target: actor,
                    reason: ReplanReason::TurnClearance,
                }));
            }
            if let Some(link) = leg.next.and_then(|next| navigator.passage_to(next)) {
                if leg.waypoint == link.start
                    && Passage::near(position, link.start)
                    && navigator.can_walk(position, link.start)?
                {
                    return Ok(Some(LegOutcome::Turn(position)));
                }
            }
            // Сервер может оставить Pawn у края конечной клетки за пределами
            // радиуса. Повтор команды к центру этой клетки не даёт нового отчёта.
            // У района финишный отчёт может быть за границей радиуса.
            // На уже достигнутой точке следующего отчёта может не быть.
            if target.id == 0
                && radius == crate::navigation::SECTOR_RADIUS
                && leg.next.is_none()
                && !reached
                && position != leg.origin
                && (near_waypoint || near_endpoint || stopped)
            {
                return Ok(Some(LegOutcome::Replan {
                    position,
                    target: actor,
                    reason: ReplanReason::SectorEdge,
                }));
            }
            if leg.next.is_none()
                && target.id != 0
                && !reached
                && (near_endpoint
                    || (near_waypoint && navigator.same_cell(position, leg.waypoint)?)
                    || ((remaining <= 32 * 32 || stopped)
                        && position != leg.origin
                        && distance_squared(position, actor.position)
                            <= u128::from(radius + LEG_TOLERANCE).pow(2)))
            {
                return Ok(Some(LegOutcome::Replan {
                    position,
                    target: actor,
                    reason: ReplanReason::ApproachSide,
                }));
            }
            if let Some(next) = leg.next.filter(|_| position != leg.origin) {
                // При смещении по XY тоже проверяем этаж. После остановки
                // нового отчёта может не быть. Решаем по свежей позиции сейчас.
                if position[2].abs_diff(leg.waypoint[2]) > 48
                    && distance_squared([position[0], position[1], leg.waypoint[2]], leg.waypoint)
                        <= 48 * 48
                {
                    if position[2].abs_diff(next[2]) <= 48
                        && navigator.within_corridor(leg.origin, leg.waypoint, position)?
                        && if navigator.precise() {
                            navigator.can_enter_corridor(position, leg.waypoint, next)?
                        } else {
                            navigator.can_turn(position, leg.waypoint, next)?
                        }
                    {
                        return Ok(Some(LegOutcome::Turn(position)));
                    }
                    return Ok(Some(LegOutcome::Replan {
                        position,
                        target: actor,
                        reason: ReplanReason::HeightCorrection,
                    }));
                }
                if navigator.precise() || navigator.corridor_point(leg.waypoint) {
                    if near_turn && navigator.can_enter_corridor(position, leg.waypoint, next)? {
                        return Ok(Some(LegOutcome::Turn(position)));
                    }
                    if stopped || near_turn || near_endpoint {
                        return Ok(Some(LegOutcome::Replan {
                            position,
                            target: actor,
                            reason: if !navigator.actors_clear(position, next) {
                                ReplanReason::ActorBlocking
                            } else if stopped && !near_turn && !near_endpoint {
                                ReplanReason::NoProgress
                            } else {
                                ReplanReason::TurnClearance
                            },
                        }));
                    }
                    if !navigator.actors_clear(position, leg.waypoint) {
                        return Ok(Some(LegOutcome::Replan {
                            position,
                            target: actor,
                            reason: ReplanReason::ActorBlocking,
                        }));
                    }
                    return Ok(None);
                }
                if near_turn && navigator.can_turn(position, leg.waypoint, next)? {
                    return Ok(Some(LegOutcome::Turn(position)));
                }
                let passed_turn = remaining <= u128::from(MAX_TURN_DISTANCE).pow(2)
                    && distance_squared(position, next) < distance_squared(leg.waypoint, next);
                // В 0.2.45 у соседней клетки до поворота оставалось 23 по XY,
                // но 29 по XYZ. Для такого среза сохраняем строгую проверку.
                let horizontal = [position[0], position[1], leg.waypoint[2]];
                let beside_turn = !near_turn
                    && position[2].abs_diff(leg.waypoint[2]) <= LEG_TOLERANCE
                    && distance_squared(horizontal, leg.waypoint) <= LEG_TOLERANCE_SQUARED;
                // У двери обе погрешности укладываются в допуск по отдельности.
                // Из фактической точки всё равно нужно проверить следующий ход.
                let at_turn_end = !near_turn && remaining <= 32 * 32;
                let approaching = self.city.is_some()
                    && !stopped
                    && remaining <= 48 * 48
                    && super::trail::advanced(leg.origin, position, leg.waypoint);
                let can_skip = passed_turn
                    || near_endpoint
                    || beside_turn
                    || at_turn_end
                    || approaching
                    || remaining <= u128::from(turn_distance).pow(2);
                if !near_turn
                    && (can_skip || (stopped && remaining <= 64 * 64))
                    && position[2].abs_diff(leg.waypoint[2]) <= 48
                    && navigator.within_corridor(leg.origin, leg.waypoint, position)?
                    && navigator.can_merge(position, next)?
                {
                    return Ok(Some(LegOutcome::Turn(position)));
                }
                // У края поворота следующий ход может быть перекрыт уже из соседней клетки.
                if at_turn_end
                    || (beside_turn && stopped)
                    || (!near_turn
                        && remaining <= 48 * 48
                        && !navigator.can_walk(position, next)?)
                {
                    return Ok(Some(LegOutcome::Replan {
                        position,
                        target: actor,
                        reason: ReplanReason::TurnClearance,
                    }));
                }
            }
            // У ворот клиент может закончить движение чуть раньше центра клетки.
            // Проверяем фактический выход, пока ещё есть свежая позиция.
            let blocked_after_turn = leg.next.is_some_and(|next| {
                if near_turn {
                    return !navigator.actors_clear(position, next)
                        || !navigator.actors_clear(leg.waypoint, next);
                }
                // Пока Pawn идёт к повороту, проверяем и следующий отрезок.
                // Занятый только ранний срез не отменяет обычный маршрут.
                position != leg.origin
                    && remaining <= u128::from(turn_distance.max(64)).pow(2)
                    && navigator.passage_to(next).is_none()
                    && !navigator.actors_clear(leg.waypoint, next)
                    && !navigator.actors_clear(position, next)
            });
            if blocked_after_turn || !navigator.actors_clear(position, leg.waypoint) {
                return Ok(Some(LegOutcome::Replan {
                    position,
                    target: actor,
                    reason: ReplanReason::ActorBlocking,
                }));
            }
            // У двери движение может закончиться в соседней клетке. Если выход
            // не прошёл проверку, следующего отчёта для поворота может уже не быть.
            if near_turn
                && leg.next.is_some()
                && (stopped
                    || remaining < 16 * 16
                    || navigator.same_cell(position, leg.waypoint)?)
            {
                return Ok(Some(LegOutcome::Replan {
                    position,
                    target: actor,
                    reason: ReplanReason::TurnClearance,
                }));
            }
        }
        // Остаток нельзя пройти безопасно. Сохраняем фактическое
        // продвижение для восстановления, не штрафуя участок за коллизию.
        if near_endpoint && (maneuver || leg.next.is_some()) {
            return Ok(Some(LegOutcome::Replan {
                position,
                target: actor,
                reason: ReplanReason::TurnClearance,
            }));
        }
        if self.navigator.is_some() && stopped {
            let reason = ReplanReason::NoProgress;
            return Ok(Some(LegOutcome::Replan {
                position,
                target,
                reason,
            }));
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "Нужна локальная геодата Gludin"]
    fn gludin_098_stop_checks_the_segment_in_both_directions() {
        let mut nav =
            crate::navigation::Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        let client = [-84706, 150834, -3130];
        let stop = [-84744, 150808, -3120];
        nav.city_sectors(
            client,
            crate::navigation::CityBounds {
                center: [-82000, 151000],
                radius: 4096,
            },
        )
        .unwrap();
        assert_eq!(stop_basis(&mut nav, client, stop).unwrap(), "bidirectional");
        nav.update_actors(std::iter::once([-84725, 150821, -3120]));
        assert_eq!(stop_basis(&mut nav, client, stop).unwrap(), "blocked");
    }

    #[test]
    fn travel_excludes_jumps_pauses_and_duplicate_ticks() {
        let mut travel = Travel::default();
        let origin = [0, 0, 0];
        assert!(travel
            .summary("client_tick")
            .contains("speed_xy_per_s=unknown"));
        travel.add(origin, [30, 40, 0], 500);
        travel.add(origin, [30, 40, 0], 0);
        travel.add(origin, [30, 40, 0], 2000);
        travel.add(origin, [3500, 40, 0], 500);
        travel.add(origin, origin, 300);
        assert_eq!(
            (
                travel.samples,
                travel.moving_ms,
                travel.still_ms,
                travel.gaps
            ),
            (1, 500, 300, 3)
        );
        assert!(travel
            .summary("client_tick")
            .contains("speed_xy_per_s=100.0"));
    }

    #[test]
    fn gludin_098_short_step_can_only_replan_from_the_client() {
        let leg = RouteLeg {
            origin: [-81075, 149052, -3044],
            waypoint: [-81027, 149052, -3024],
            next: None,
            source: WalkMode::Route,
        };
        let mut obs = MovementObservation::for_leg(184, 195, &leg);
        obs.destination = Some([-81080, 149048, -3080]);
        let client = obs.client.as_mut().unwrap();
        client.observed_tick = Some(131902484);
        client.report = Some((131902656, leg.origin));
        let now = Instant::now();
        let pending = PendingEnd::candidate(obs, now).unwrap();
        assert!(!pending.ready(now + SETTLE));
        let settled = now + SETTLE + POLL_INTERVAL;
        assert!(pending.ready(settled) && pending.valid(obs, settled));
        let mut next = obs;
        next.client.as_mut().unwrap().command_id += 1;
        assert!(!pending.valid(next, settled));
        assert_eq!(pending.reason(&leg), ReplanReason::NoProgress);
        assert_eq!(pending.report.1, leg.origin);
        obs.stale = 1;
        assert!(!pending.valid(obs, now));
        assert!(PendingEnd::candidate(obs, now).is_none());
    }

    #[test]
    fn gludin_096_stop_needs_a_matching_new_client_report() {
        let leg = RouteLeg {
            origin: [-84610, 150762, -3129],
            waypoint: [-84792, 150952, -3112],
            next: None,
            source: WalkMode::Route,
        };
        let server = [-84616, 150760, -3120];
        let mut old = MovementObservation::for_leg(913, 1050, &leg);
        old.destination = Some([-84792, 150952, -3120]);
        let client = old.client.as_mut().unwrap();
        client.observed_tick = Some(85718500);
        client.report = Some((85718937, [-84612, 150775, -3119]));
        let mut current = old;
        current.actual = Some(("Stopped", server));
        assert!(stopped_pair(current, Some(old), server).is_none());
        current.client.as_mut().unwrap().report = Some((85719140, [-84612, 150775, -3130]));
        let (point, stop) = stopped_pair(current, Some(old), server).unwrap();
        let mut nav = super::super::tests::flat_navigation().navigator.unwrap();
        assert_eq!(stop_basis(&mut nav, point, stop).unwrap(), "strict");
        assert!(stopped_pair(current, Some(current), server).is_none());
        assert!(stopped_pair(current, Some(old), leg.origin).is_none());
        current.actual = Some(("PositionValidated", server));
        assert!(stopped_pair(current, Some(old), server).is_none());
        current.actual = Some(("Stopped", leg.waypoint));
        assert!(stopped_pair(current, Some(old), leg.waypoint).is_none());
        current.client.as_mut().unwrap().report = Some((85719140, [-84612, 150775, -3120]));
        let (point, stop) = stopped_pair(current, Some(old), leg.waypoint).unwrap();
        assert_eq!(stop_basis(&mut nav, point, stop).unwrap(), "too_far");
    }

    #[test]
    fn stale_world_of_0_2_89_is_distinct_from_missing_client_reports() {
        let start = Instant::now();
        let mut watch = WorldWatch {
            revision: 1447,
            changed: start,
        };
        let navigation = [-79870, 150024, -3044];
        let world = [-80584, 150280, -3040];
        let now = start + Duration::from_secs(20);
        watch.observe(1447, now);
        assert_eq!(watch.diagnosis(now, start), "world_and_position_stale");
        assert!(!watch.divergent(now - Duration::from_millis(1), navigation, world));
        assert!(watch.divergent(now, navigation, world));
        assert!(!watch.divergent(now, navigation, navigation));
        assert_eq!(watch.diagnosis(now, now), "recent_position");
        watch.observe(1448, now);
        assert!(!watch.divergent(now, navigation, world));
        assert_eq!(watch.diagnosis(now, start), "position_stale");
    }

    #[test]
    fn interrupted_legs_of_0_2_78_require_stable_matching_evidence() {
        let cases = [
            (
                1570,
                [-84710, 150270, -3129],
                [-84680, 150232, -3200],
                [-84712, 150264, -3128],
                [-84710, 150270, -3129],
                ReplanReason::HeightCorrection,
            ),
            (
                1978,
                [-81858, 153467, -3174],
                [-81811, 153491, -3174],
                [-81880, 153464, -3168],
                [-81873, 153464, -3174],
                ReplanReason::NoProgress,
            ),
            (
                4792,
                [-81189, 149004, -3096],
                [-81080, 149032, -3032],
                [-81128, 149016, -3088],
                [-81134, 149015, -3087],
                ReplanReason::HeightCorrection,
            ),
        ];
        let now = Instant::now();
        for (command, origin, waypoint, end, position, reason) in cases {
            let leg = RouteLeg {
                origin,
                waypoint,
                next: None,
                source: WalkMode::Route,
            };
            let mut obs = MovementObservation::for_leg(1, command, &leg);
            obs.destination = Some(end);
            let client = obs.client.as_mut().unwrap();
            client.observed_tick = Some(100);
            client.report = Some((100, position));
            assert!(PendingEnd::candidate(obs, now).is_none());
            obs.client.as_mut().unwrap().report = Some((300, position));
            let pending = PendingEnd::candidate(obs, now).unwrap();
            let check = now + SETTLE + POLL_INTERVAL;
            assert!(!pending.ready(now + Duration::from_millis(532)));
            assert!(pending.ready(check) && pending.valid(obs, check));
            assert!(!pending.valid(obs, now + Duration::from_secs(1)));
            assert_eq!(pending.reason(&leg), reason);
            obs.destination = Some(waypoint);
            assert!(!pending.valid(obs, now + SETTLE));
            assert!(PendingEnd::candidate(obs, now).is_none());
        }
    }

    #[test]
    fn intermediate_destination_of_0_2_78_changes_after_the_short_window() {
        let leg = RouteLeg {
            origin: [-78616, 152913, -3169],
            waypoint: [-78814, 152763, -3168],
            next: None,
            source: WalkMode::Route,
        };
        let now = Instant::now();
        let mut obs = MovementObservation::for_leg(1, 3273, &leg);
        obs.destination = Some([-78616, 152904, -3168]);
        let client = obs.client.as_mut().unwrap();
        client.observed_tick = Some(387950484);
        client.report = Some((387950718, [-78616, 152910, -3169]));
        let pending = PendingEnd::candidate(obs, now).unwrap();
        let changed = now + Duration::from_millis(528);
        assert!(!pending.ready(changed));
        obs.destination = Some([-78792, 152760, -3176]);
        assert!(!pending.valid(obs, changed));
        assert!(PendingEnd::candidate(obs, changed).is_none());
    }

    #[test]
    fn ambiguous_ends_of_0_2_77_allow_only_replanning_from_the_report() {
        let cases = [
            (
                2698,
                [-84675, 149762, -3127],
                [-84728, 149752, -3152],
                [-84696, 149768, -3120],
                [-84689, 149766, -3127],
            ),
            (
                2308,
                [-79746, 153556, -3161],
                [-79682, 153556, -3161],
                [-79688, 153560, -3160],
                [-79694, 153559, -3161],
            ),
            (
                4223,
                [-84674, 150267, -3129],
                [-84680, 150248, -3200],
                [-84680, 150264, -3128],
                [-84674, 150267, -3129],
            ),
            (
                4610,
                [-85160, 152993, -3159],
                [-85192, 153032, -3144],
                [-85160, 153016, -3152],
                [-85154, 153011, -3159],
            ),
        ];
        let now = Instant::now();
        for (command, origin, waypoint, end, position) in cases {
            let leg = RouteLeg {
                origin,
                waypoint,
                next: None,
                source: WalkMode::Route,
            };
            let mut obs = MovementObservation::for_leg(1, command, &leg);
            obs.destination = Some(end);
            assert!(PendingEnd::candidate(obs, now).is_none());
            obs.client.as_mut().unwrap().observed_tick = Some(100);
            obs.client.as_mut().unwrap().report = Some((500, position));
            let pending = PendingEnd::candidate(obs, now).unwrap();
            assert!(!pending.ready(now + Duration::from_millis(313)));
            assert!(pending.ready(now + SETTLE) && pending.valid(obs, now + SETTLE));
            assert!(!pending.valid(obs, now + Duration::from_secs(1)));
            assert_eq!(pending.report.1, position);
            assert_eq!(
                matches!(pending.reason(&leg), ReplanReason::HeightCorrection),
                command == 4223
            );
            let mut late = obs;
            late.client.as_mut().unwrap().report = Some((813, waypoint));
            assert!(!pending.valid(late, now + SETTLE));
            obs.actual = Some(("corrected", origin));
            assert!(!pending.valid(obs, now + SETTLE));
            assert!(PendingEnd::candidate(obs, now).is_none());
        }
    }
}
