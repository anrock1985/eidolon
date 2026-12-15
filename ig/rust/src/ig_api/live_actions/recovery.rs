//! Решения о продолжении движения принимаются по исходу команды.
use super::movement::Maneuver;
use super::*;

pub(super) const ROLLBACK_STEP: usize = 5;
pub(super) const MAX_ROLLBACK: usize = 30;

const STEP_UNCONFIRMED: &str = "ERR-IG-025: нет свежей позиции после короткого шага";
const MANEUVER_UNCONFIRMED: &str = "ERR-IG-025: нет согласованной позиции после манёвра";
pub(super) const TRAIL_INTERRUPTED: &str =
    "ERR-IG-025: история возврата прервана при обновлении мира";
pub(super) const RETURN_UNCONFIRMED: &str = "ERR-IG-025: нет свежей позиции на обратном пути";

pub(super) fn needs_client_report(reason: &str) -> bool {
    matches!(
        reason,
        city::LEG_EXPIRED
            | STEP_UNCONFIRMED
            | MANEUVER_UNCONFIRMED
            | TRAIL_INTERRUPTED
            | RETURN_UNCONFIRMED
    )
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum NavFailure {
    Unreachable(String),
    Exhausted(String),
    Lost,
    TargetTimeout,
    SectorTimeout,
    SectorEscaped,
    PositionLost,
    Fatal(String),
}

// На границе со старым API сохраняем точные причины и исходный текст для оператора.
impl From<String> for NavFailure {
    fn from(error: String) -> Self {
        match error.as_str() {
            city::TARGET_LOST => Self::Lost,
            city::TARGET_TIMEOUT => Self::TargetTimeout,
            city::SECTOR_TIMEOUT => Self::SectorTimeout,
            city::LEG_EXPIRED => Self::PositionLost,
            DOOR_BLOCKED | LEG_BLOCKED => Self::Unreachable(error),
            _ => Self::Fatal(error),
        }
    }
}

impl From<&str> for NavFailure {
    fn from(error: &str) -> Self {
        error.to_owned().into()
    }
}

impl From<NavFailure> for String {
    fn from(reason: NavFailure) -> Self {
        match reason {
            NavFailure::Unreachable(e) | NavFailure::Exhausted(e) | NavFailure::Fatal(e) => e,
            NavFailure::Lost => city::TARGET_LOST.into(),
            NavFailure::TargetTimeout => city::TARGET_TIMEOUT.into(),
            NavFailure::SectorTimeout => city::SECTOR_TIMEOUT.into(),
            NavFailure::PositionLost => city::LEG_EXPIRED.into(),
            NavFailure::SectorEscaped => {
                "ERR-IG-035: после выхода из ловушки нужен новый подход к району".into()
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Recovery {
    anchor: Option<Position>,
    serial: u32,
    started: Option<Instant>,
    progress: Option<Position>,
    pub(super) goal: Option<Position>,
    tried: Vec<Position>,
    small_steps: Vec<Position>,
    retried: bool,
    return_depth: usize,
}

impl Recovery {
    pub(super) fn trap_origin(&self) -> Option<Position> {
        self.anchor
    }

    // Успех самого отхода не сбрасывает глубину. Нужен прогресс по маршруту.
    pub(super) fn next_return_depth(&self, minimum: usize) -> usize {
        (self.return_depth + ROLLBACK_STEP)
            .max(minimum)
            .min(MAX_ROLLBACK)
    }

    pub(super) fn id(&self) -> u32 {
        self.serial
    }

    pub(super) fn repeating(&self, here: Position) -> bool {
        self.anchor
            .is_some_and(|start| distance_squared(start, here) <= 48 * 48)
            && (!self.tried.is_empty() || !self.small_steps.is_empty() || self.return_depth > 0)
    }

    pub(super) fn begin(
        &mut self,
        position: Position,
        reason: &str,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        if self.anchor.is_none() {
            self.serial += 1;
            self.started = Some(Instant::now());
            self.anchor = Some(position);
        }
        self.progress = None;
        record(&format!("event=recovery_episode episode={} reason={reason} origin={position:?} goal={:?} attempts={}",
            self.serial, self.goal, self.tried.len() + self.small_steps.len()))
    }

    // Подтверждение манёвра ещё не означает, что новая попытка удалась.
    pub(super) fn advance(
        &mut self,
        position: Position,
        waypoint: Position,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        let Some(anchor) = self.anchor else {
            return Ok(());
        };
        if trail::xy(anchor, position) <= trail::EXIT_CLEARANCE.pow(2) {
            self.progress = None;
        } else if self.progress.is_some_and(|p| {
            trail::advanced(p, position, waypoint)
                && trail::xy(anchor, position) > trail::xy(anchor, p)
        }) {
            record(&format!(
                "event=recovery_progress episode={} position={position:?} goal={:?} elapsed_ms={}",
                self.serial,
                self.goal,
                self.started.unwrap().elapsed().as_millis()
            ))?;
            self.reset();
        } else {
            self.progress = Some(position);
        }
        Ok(())
    }

    pub(super) fn reset(&mut self) {
        *self = Self {
            serial: self.serial,
            ..Self::default()
        };
    }
}

impl ActionRun {
    fn observe_recovery_floor(
        &mut self,
        here: Position,
        latest: Position,
        tick: Option<u64>,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        if tick.is_some()
            && self.client_tick > tick
            && here[2].abs_diff(latest[2]) <= 16
            && (12 * 12..=192 * 192).contains(&trail::xy(here, latest))
            && self
                .navigator
                .as_mut()
                .unwrap()
                .observe_floor(here, latest)?
        {
            record(&format!(
                "event=recovery_floor_updated from={here:?} position={latest:?}"
            ))?;
        }
        Ok(())
    }

    pub(super) fn small_steps(
        &mut self,
        stream: &mut (impl Read + Write),
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Position, String> {
        if self.city.is_none() || self.client_tick.is_none() {
            return Err(TRAPPED.into());
        }
        for _ in 0..=8 {
            let here = self.route_position.ok_or(TRAPPED)?;
            let tick = self.client_tick;
            let world = self.snapshot(stream, &mut Evidence::Idle)?;
            self.update_actors(&world, 0);
            self.refresh_doors(stream, &mut Evidence::Idle, here, record)?;
            if let Some(latest) = self.route_position.filter(|&p| p != here) {
                self.observe_recovery_floor(here, latest, tick, record)?;
                continue;
            }
            let history = &mut self.steering.recovery;
            let episode = history.id();
            if history.small_steps.len() >= 8 {
                break;
            }
            let excluded = history
                .tried
                .iter()
                .chain(&history.small_steps)
                .chain(&self.steering.local_motion.tried)
                .copied()
                .collect::<Vec<_>>();
            let nav = self.navigator.as_mut().unwrap();
            let point = match nav.small_exit(here, &excluded)? {
                Some(point) => point,
                None if !history.retried => {
                    history.retried = true;
                    record(&format!(
                        "event=recovery_refresh episode={episode} position={here:?}"
                    ))?;
                    thread::sleep(POLL_INTERVAL);
                    continue;
                }
                None => {
                    let choice = match nav.recheck_exit(here, &excluded)? {
                        Some(point) => {
                            record(&format!("event=recovery_exit_rechecked episode={episode} position={here:?} point={point:?}"))?;
                            Some(point)
                        }
                        None => nav.level_step(here, &excluded)?,
                    };
                    let Some(point) = choice else {
                        record(&format!("event=recovery_no_exit episode={episode} position={here:?} reason=no_reversible_direction"))?;
                        break;
                    };
                    point
                }
            };
            history.small_steps.push(point);
            record(&format!(
                "event=recovery_small_step origin={here:?} point={point:?} episode={episode}"
            ))?;
            let before = self.steering.fresh_samples;
            let result = self.maneuver(stream, here, point, Maneuver::Local(8), record)?;
            let actual = match result {
                LegOutcome::Arrived(p, ..) | LegOutcome::Replan { position: p, .. }
                    if self.steering.fresh_samples > before && self.route_position == Some(p) =>
                {
                    p
                }
                _ => return Err(STEP_UNCONFIRMED.into()),
            };
            let nav = self.navigator.as_mut().unwrap();
            if actual[2].abs_diff(here[2]) > 32 || !nav.has_start_layer(actual)? {
                return Err(TRAPPED.into());
            }
            if trail::advanced(here, actual, point) && nav.can_walk(here, actual)? {
                nav.penalize_approach(actual, here)?;
                record(&format!(
                    "event=recovery_small_step_confirmed position={actual:?} episode={episode}"
                ))?;
                return Ok(actual);
            }
            nav.block_exit(actual, point)?;
        }
        Err(TRAPPED.into())
    }

    pub(super) fn probe_before_walk(
        &mut self,
        stream: &mut (impl Read + Write),
        origin: Position,
        candidate: &mut Candidate,
        selected: u32,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<bool, String> {
        let npc = candidate.actor;
        if npc.kind != 2
            || npc.attackable
            || npc.dead
            || selected != npc.id
            || self.dialog_only()
            || candidate.preview.as_ref().is_some_and(Vec::is_empty)
        {
            return Ok(false);
        }
        let Some(nav) = self.navigator.as_mut() else {
            return Ok(false);
        };
        if !nav.begin_dialog_probe(origin, npc.position)? {
            return Ok(false);
        }
        let result = record(&format!(
            "event=npc_dialog_probe target_id={} origin={origin:?} target={:?}",
            npc.id, npc.position
        ))
        .and_then(|()| {
            self.route_position = Some(origin);
            self.try_dialog(stream, npc.id, 80, Some(npc.position), record)
        });
        self.navigator.as_mut().unwrap().clear_dialog_goal();
        if result? {
            return Ok(true);
        }
        self.deadline = Instant::now() + ACTION_TIMEOUT;
        let world = self.snapshot(stream, &mut Evidence::Idle)?;
        let current = current_target(&world, npc.id).map_err(|_| city::TARGET_LOST)?;
        if current.position != npc.position
            || current.kind != 2
            || current.attackable
            || world.target_id != npc.id
            || self.route_position != Some(origin)
        {
            return Err(city::TARGET_LOST.into());
        }
        self.update_actors(&world, npc.id);
        self.refresh_doors(stream, &mut Evidence::Idle, origin, record)?;
        candidate.preview = None;
        Ok(false)
    }

    // Обязательный возврат через порог нельзя заменить соседней точкой.
    pub(super) fn walk_back(
        &mut self,
        stream: &mut (impl Read + Write),
        origin: Position,
        back: Position,
        radius: u32,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Position, String> {
        match self.maneuver(stream, origin, back, Maneuver::Local(radius), record)? {
            LegOutcome::Arrived(actual, ..) => Ok(actual),
            _ => Err(TRAPPED.into()),
        }
    }

    pub(super) fn recover(
        &mut self,
        stream: &mut (impl Read + Write),
        mut here: Position,
        mut preferred: Option<Position>,
        failed: Option<Position>,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Position, String> {
        if (self.steering.recovery.repeating(here) || self.steering.local_motion.failures >= 2)
            && self.steering.trail.has_return(here)
        {
            self.steering.trail.repeated += 1;
            return self.return_or_step(stream, here, record);
        }
        self.steering.recovery.begin(here, "maneuver", record)?;
        let episode = self.steering.recovery.id();
        for attempt in 1..=4 {
            let history = &self.steering.recovery.tried;
            if history.len() >= 4 || (history.len() >= 2 && self.steering.trail.has_return(here)) {
                break;
            }
            let tick = self.client_tick;
            let world = self.snapshot(stream, &mut Evidence::Idle)?;
            self.update_actors(&world, 0);
            self.refresh_doors(stream, &mut Evidence::Idle, here, record)?;
            if let Some(latest) = self.route_position.filter(|&p| p != here) {
                self.observe_recovery_floor(here, latest, tick, record)?;
                here = latest;
                preferred = None;
                continue;
            }
            let nav = self.navigator.as_mut().unwrap();
            let history = &self.steering.recovery.tried;
            let excluded = failed.iter().chain(history).copied().collect::<Vec<_>>();
            let mut choice = None;
            if let Some(point) = preferred.take() {
                // Боковой шаг уже проверен lateral_exit, включая выход с просадки.
                if excluded
                    .iter()
                    .all(|&p| !crate::navigation::same_heading(here, p, point))
                    && nav.actors_clear(here, point)
                    && (failed.is_none() || nav.can_walk(here, point)?)
                {
                    choice = Some((point, 0));
                }
            }
            if choice.is_none() {
                choice = nav.escape_step(here, &excluded)?;
            }
            let Some((point, radius)) = choice else { break };
            self.steering.recovery.tried.push(point);
            record(&format!("event=recovery_attempt attempt={attempt} origin={here:?} point={point:?} radius={radius} episode={episode}"))?;
            let reports = self.steering.fresh_samples;
            match self.maneuver(
                stream,
                here,
                point,
                Maneuver::Local(RECOVERY_RADIUS),
                record,
            )? {
                LegOutcome::Arrived(p, ..)
                    if p[..2] != here[..2] && p[2].abs_diff(point[2]) <= 32 =>
                {
                    self.route_position = Some(p);
                    self.navigator
                        .as_mut()
                        .unwrap()
                        .penalize_approach(p, here)?;

                    record(&format!(
                        "event=recovery_arrived position={p:?} episode={episode}"
                    ))?;
                    return Ok(p);
                }
                LegOutcome::Replan {
                    position, reason, ..
                } if self.city.is_some()
                    && self.steering.fresh_samples > reports
                    && self.route_position == Some(position)
                    && position[2].abs_diff(here[2]) > 32
                    && self.navigator.as_mut().unwrap().has_start_layer(position)? =>
                {
                    record(&format!(
                        "event=recovery_floor_recheck position={position:?} reason={reason:?}"
                    ))?;
                    here = position;
                    preferred = None;
                    continue;
                }
                LegOutcome::Replan {
                    position, reason, ..
                } if self.steering.fresh_samples > reports
                    && (self.city.is_none() || self.route_position == Some(position))
                    && position[2].abs_diff(here[2]) <= 32 =>
                {
                    self.route_position = Some(position);
                    record(&format!("event=recovery_blocked reason={reason:?} position={position:?} point={point:?} episode={episode}"))?;
                    let nav = self.navigator.as_mut().unwrap();
                    if trail::advanced(here, position, point)
                        && distance_squared(here, position) >= 32 * 32
                        && nav.can_walk(here, position)?
                    {
                        nav.penalize_approach(position, here)?;
                        record(&format!(
                            "event=recovery_partial position={position:?} episode={episode}"
                        ))?;
                        return Ok(position);
                    }
                    nav.observe_blockage(position, point)?;
                    nav.block_exit(position, point)?;
                    here = position;
                }
                _ => return Err(MANEUVER_UNCONFIRMED.into()),
            }
        }
        record(&format!(
            "event=recovery_fallback position={here:?} strategy=trail episode={episode}"
        ))?;
        self.return_or_step(stream, here, record)
    }

    pub(super) fn return_or_step(
        &mut self,
        stream: &mut (impl Read + Write),
        here: Position,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Position, String> {
        let steps = if self.city.is_some() {
            self.steering.recovery.next_return_depth(1)
        } else {
            1
        };
        let actual = self.return_by_or_step(stream, here, steps, record)?;
        if self.city.is_none() {
            return Ok(actual);
        }
        let goal = trail::ReturnGoal {
            trap: self.steering.recovery.trap_origin().unwrap_or(here),
            origin: here,
            steps,
        };
        city::rollback::finish_inline(self, stream, goal, record)
    }

    pub(super) fn return_by_or_step(
        &mut self,
        stream: &mut (impl Read + Write),
        here: Position,
        steps: usize,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Position, String> {
        self.steering.recovery.begin(here, "return", record)?;
        self.steering.recovery.return_depth = steps;
        self.steering.returning = true;
        let result = self.backtrack_by(stream, here, steps, record);
        self.steering.returning = false;
        match result {
            Ok(actual)
                if self.city.is_some()
                    && trail::xy(here, actual) >= trail::EXIT_CLEARANCE.pow(2) =>
            {
                let nav = self.navigator.as_mut().unwrap();
                let (_, event) = nav.avoid_obstruction(here, true);
                record(&event)?;
                Ok(actual)
            }
            Err(error) if error == TRAPPED => {
                let actual = self.route_position.unwrap_or(here);
                if self.navigator.as_mut().unwrap().has_start_layer(actual)? {
                    let result = self.small_steps(stream, record);
                    if matches!(&result, Err(e) if e == TRAPPED) {
                        let history = &self.steering.recovery;
                        record(&format!("event=recovery_exhausted episode={} position={:?} tick={:?} reason=no_progress attempts={} small_steps={}",
                            history.id(), self.route_position, self.client_tick, history.tried.len(), history.small_steps.len()))?;
                    }
                    result
                } else {
                    Err(error)
                }
            }
            result => result,
        }
    }
}
