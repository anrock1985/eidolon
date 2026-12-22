//! Выход из ловушки и передача управления обычному планировщику обхода.
use super::super::recovery::{needs_client_report, MAX_ROLLBACK, ROLLBACK_STEP};
use super::super::trail::ReturnGoal;
use super::super::{DOOR_BLOCKED, LEG_BLOCKED, NAVIGATION_TIMEOUT, TIMEOUT, TRAPPED};
use super::*;

const MAX_RETURNS: usize = MAX_ROLLBACK / ROLLBACK_STEP;
const POSITION_POLLS: usize = 8;

#[derive(Default)]
pub(super) struct Rollback {
    pending_passage: Option<(u32, Passage)>,
    pub(super) timed_out_passage: Option<(u32, Passage)>,
    pub(super) pending: Option<ReturnGoal>,
    exits: Vec<Position>,
    exit_rechecked: bool,
    pub(super) recent_exit: Option<Position>,
    goals: HashMap<(u32, Position), GoalHistory>,
    pub(super) defer_actor_once: Option<u32>,
}

#[derive(Default)]
struct GoalHistory {
    attempts: usize,
    rollbacks: usize,
}

impl Survey {
    pub(in crate::ig_api::live_actions) fn observe_passage(
        &mut self,
        id: u32,
        passage: Option<Passage>,
        timed_out: bool,
    ) {
        // Свежая попытка по пути к другой цели важнее подсказки прошлого обхода.
        if self
            .previous_timeout
            .is_some_and(|(_, link)| Some(link) == passage)
        {
            self.previous_timeout = None;
        }
        self.rollback.pending_passage = passage.filter(|_| timed_out).map(|link| (id, link));
    }
}

impl Rollback {
    pub(super) fn require_exit(&mut self, goal: ReturnGoal) {
        self.recent_exit = None;
        self.pending = Some(goal);
    }

    pub(super) fn clear_pending(&mut self) {
        self.recent_exit = None;
        self.pending = None;
        self.exits.clear();
        self.exit_rechecked = false;
    }
    // Перемещение NPC и смена площадки внутри района не дают нового бюджета.
    fn history(&mut self, id: u32, primary: Position) -> &mut GoalHistory {
        let point = if id == 0 { primary } else { [0; 3] };
        self.goals.entry((id, point)).or_default()
    }

    pub(super) fn start_attempt(&mut self, id: u32, primary: Position) -> usize {
        let history = self.history(id, primary);
        history.attempts += 1;
        history.attempts
    }

    pub(super) fn actor_attempts(&self, id: u32) -> usize {
        self.goals
            .get(&(id, [0; 3]))
            .map_or(0, |history| history.attempts)
    }

    fn next_depth(&mut self, primary: ActorSummary) -> Option<usize> {
        let history = self.history(primary.id, primary.position);
        if history.rollbacks >= MAX_RETURNS {
            return None;
        }
        history.rollbacks += 1;
        Some(history.rollbacks * ROLLBACK_STEP)
    }
}

// При потере отчёта снимок сам по себе ничего не доказывает. Координаты
// собственного персонажа в нём могут оставаться прежней локальной проекцией.
fn refresh(
    run: &mut ActionRun,
    stream: &mut (impl Read + Write),
    wait_for_report: bool,
    polls: usize,
    record: &mut impl FnMut(&str) -> Result<(), String>,
) -> Result<Option<Position>, String> {
    let before = run.client_tick;
    let origin = run.route_position;
    for poll in 1..=polls {
        let world = run.snapshot(stream, &mut Evidence::Idle)?;
        if !wait_for_report || run.client_tick > before {
            let here = run.route_position.unwrap_or(world.own.position);
            run.update_actors(&world, 0);
            run.refresh_doors(stream, &mut Evidence::Idle, here, record)?;
            let actual = run.route_position.unwrap_or(here);
            if !run.city.as_ref().unwrap().bounds.contains(actual) {
                return Err("ERR-IG-034: персонаж за границей Gludin".into());
            }
            if origin.is_some_and(|point| distance_squared(point, actual) > 1024 * 1024) {
                run.steering.trail.disconnect();
                record("event=city_rollback_history_reset reason=position_gap")?;
            }
            if wait_for_report && polls > 1 {
                record(&format!(
                    "event=city_position_restored polls={poll} tick={:?} position={actual:?}",
                    run.client_tick
                ))?;
            }
            return Ok(Some(actual));
        }
        if poll < polls {
            thread::sleep(POLL_INTERVAL);
        }
    }
    Ok(None)
}

// Пока сервер отвечает, но клиент молчит, не посылаем команды из старой позиции.
fn await_position(
    run: &mut ActionRun,
    stream: &mut (impl Read + Write),
    record: &mut impl FnMut(&str) -> Result<(), String>,
) -> Result<Position, String> {
    wait_for_position(run, stream, record, Instant::now)
}

// В серии наблюдались паузы до нескольких секунд. Оставляем запас
// для запоздалого отчёта, но не ждём до конца часового обхода.
const POSITION_WAIT: Duration = Duration::from_secs(10);

fn wait_for_position(
    run: &mut ActionRun,
    stream: &mut (impl Read + Write),
    record: &mut impl FnMut(&str) -> Result<(), String>,
    mut now: impl FnMut() -> Instant,
) -> Result<Position, String> {
    let started = now();
    let deadline = started + POSITION_WAIT;
    run.deadline = deadline;
    record(&format!(
        "event=city_position_wait reason=no_fresh_position budget_ms={} tick={:?} position={:?}",
        POSITION_WAIT.as_millis(),
        run.client_tick,
        run.route_position
    ))?;
    println!("Ожидаю свежую позицию клиента. Движение приостановлено.");
    let mut snapshots = 0;
    let initial_revision = run.oldest_revision;
    let initial_tick = run.client_tick;
    let passage = run
        .city
        .as_mut()
        .and_then(|city| city.rollback.pending_passage.take());
    while now() < deadline {
        let result = refresh(run, stream, true, 1, record);
        let received = now();
        let position = match result {
            Err(error) if error == TIMEOUT && received >= deadline => break,
            other => other?,
        };
        snapshots += 1;
        if received >= deadline {
            break;
        }
        if let Some(position) = position {
            run.deadline = received + NAVIGATION_TIMEOUT;
            record(&format!(
                "event=city_position_resumed position={position:?} elapsed_ms={} snapshots={snapshots}",
                received.duration_since(started).as_millis()
            ))?;
            return Ok(position);
        }
        thread::sleep(POLL_INTERVAL.min(deadline.duration_since(received)));
    }
    let finished = now();
    let state = if snapshots == 0 {
        "no_snapshot"
    } else if run.oldest_revision == initial_revision {
        "world_and_position_stale"
    } else {
        "position_stale"
    };
    if let (Some((id, link)), "position_stale", true) =
        (passage, state, run.client_tick == initial_tick)
    {
        record(&format!(
            "event=city_passage_timeout id={id} start={:?} end={:?} state={state}",
            link.start, link.end
        ))?;
        run.city.as_mut().unwrap().rollback.timed_out_passage = Some((id, link));
    }
    let age = run
        .client_report_at
        .map(|time| finished.saturating_duration_since(time).as_millis());
    record(&format!(
        "event=city_position_timeout reason=no_fresh_position elapsed_ms={} budget_ms={} tick={:?} position={:?} report_age_ms={age:?} action=end_attempt snapshots={snapshots} state={state} initial_revision={initial_revision} revision={} world_position={:?}",
        finished.duration_since(started).as_millis(), POSITION_WAIT.as_millis(), run.client_tick,
        run.route_position, run.oldest_revision, run.steering.world_position
    ))?;
    Err("ERR-IG-025: истёк срок ожидания свежей позиции клиента".into())
}

pub(in crate::ig_api::live_actions) fn finish_inline(
    run: &mut ActionRun,
    stream: &mut (impl Read + Write),
    goal: ReturnGoal,
    record: &mut impl FnMut(&str) -> Result<(), String>,
) -> Result<Position, String> {
    run.city.as_mut().unwrap().rollback.require_exit(goal);
    while run.city.as_ref().unwrap().rollback.pending.is_some() {
        leave_trap(run, stream, record)?;
        if run.city.as_ref().unwrap().rollback.pending.is_some() {
            refresh(run, stream, false, 1, record)?;
        }
    }
    run.route_position.ok_or_else(|| TRAPPED.into())
}

// Если обычный поиск возвращает нас к ловушке, проверяем боковые
// выходы между восемью направлениями сетки. В обе стороны нужен проход.
fn wider_exit(
    nav: &mut Navigator,
    here: Position,
    goal: ReturnGoal,
    bounds: CityBounds,
    excluded: &[Position],
) -> Result<Option<Position>, String> {
    let Some(floor) = nav.nearest_height(here)? else {
        return Ok(None);
    };
    if floor.abs_diff(here[2]) > 24 {
        return Ok(None);
    }
    let mut best = None;
    let mut clearance = goal.clearance_xy(here);
    let directions = [
        (2, 1),
        (2, -1),
        (-2, 1),
        (-2, -1),
        (1, 2),
        (-1, 2),
        (1, -2),
        (-1, -2),
    ];
    for scale in [32, 16, 8] {
        for (x, y) in directions {
            let mut point = [here[0] + x * scale, here[1] + y * scale, here[2]];
            let gap = goal.clearance_xy(point);
            if gap <= clearance
                || !bounds.contains(point)
                || excluded
                    .iter()
                    .any(|&old| crate::navigation::same_heading(here, old, point))
            {
                continue;
            }
            let Some(height) = nav.nearest_height(point)? else {
                continue;
            };
            if height.abs_diff(here[2]) > 24 {
                continue;
            }
            if height != floor {
                point[2] = height;
            }
            if nav.passage_to(point).is_none()
                && nav.can_walk(here, point)?
                && nav.can_walk(point, here)?
            {
                best = Some(point);
                clearance = gap;
            }
        }
    }
    Ok(best)
}

// Отдельный этап восстановления. Смена района не обновляет набор направлений.
pub(super) fn leave_trap(
    run: &mut ActionRun,
    stream: &mut (impl Read + Write),
    record: &mut impl FnMut(&str) -> Result<(), String>,
) -> Result<(), String> {
    use super::super::{movement::Maneuver, trail};
    let here = run.route_position.ok_or(TRAPPED)?;
    let bounds = run.city.as_ref().unwrap().bounds;
    let state = &mut run.city.as_mut().unwrap().rollback;
    let goal = state.pending.unwrap();
    let origin = goal.trap;
    let distance = goal.clearance_xy(here);
    let nav = run.navigator.as_mut().unwrap();
    if distance >= goal.minimum_xy() && run.client_tick.is_some() && nav.has_start_layer(here)? {
        state.clear_pending();
        state.recent_exit = Some(origin);
        record(&format!(
            "event=recovery_completed origin={origin:?} position={here:?} clearance_xy={distance} minimum_xy={}",goal.minimum_xy()
        ))?;
        return Ok(());
    }
    // Успешный шаг не запрещает продолжать движение в ту же сторону.
    let mut excluded: Vec<_> = state
        .exits
        .iter()
        .copied()
        .filter(|&p| trail::xy(here, p) > 12 * 12)
        .collect();
    if distance > 16 {
        excluded.push(origin);
        excluded.push(goal.origin);
    }
    let history = &run.steering.trail;
    let mut hints = Vec::new();
    let stable_height = history.stable_height(here);
    let probe = if stable_height {
        // Сохранённая опора помогает выбрать направление лишь в пределах
        // одного шага. Проходимость самого шага проверяет client_exit.
        for &point in &history.hints {
            if distance_squared(here, point) <= 48 * 48 && nav.traced_step(point, here)? {
                hints.push(point);
            }
        }
        // Возврат к краю после короткого выхода может снова привести
        // к той же опоре. Сначала ищем другое подтверждаемое направление.
        if distance < 16 && trail::xy(here, goal.origin) >= 16 * 16 {
            let mut other = excluded.clone();
            other.push(goal.origin);
            match nav.client_exit(here, &other, &hints)? {
                Some(point) => Some(point),
                None => nav.client_exit(here, &excluded, &hints)?,
            }
        } else {
            nav.client_exit(here, &excluded, &hints)?
        }
    } else {
        None
    };
    let matched = probe.map_or(0, |point| {
        hints
            .iter()
            .filter(|&&p| distance_squared(point, p) <= 16 * 16)
            .count()
    });
    record(&format!(
        "event=recovery_exit_hints loaded={} rejected={} matched={matched} used={}",
        history.hints.len(),
        history.hints.len() - hints.len(),
        usize::from(matched != 0)
    ))?;
    let mut next = if let Some(point) = probe {
        record(&format!(
            "event=recovery_client_exit position={here:?} point={point:?}"
        ))?;
        Some(point)
    } else {
        match nav.escape_step(here, &excluded)? {
            Some((point, _)) => Some(point),
            None => nav.recheck_exit(here, &excluded)?,
        }
    };
    if probe.is_none()
        && next.is_none_or(|point| {
            state.exits.contains(&point) || goal.clearance_xy(point) <= distance
        })
    {
        if let Some(side) = wider_exit(nav, here, goal, bounds, &excluded)? {
            record(&format!(
                "event=recovery_side_exit position={here:?} point={side:?} clearance_xy={}",
                goal.clearance_xy(side)
            ))?;
            next = Some(side);
        }
    }
    let Some(point) = next else {
        // После короткого шага состав препятствий и опора могут измениться.
        // На весь выход даём одну перепроверку, сохраняя отклонённые направления.
        if !state.exit_rechecked && run.client_tick.is_some() && state.exits.len() < 24 {
            state.exit_rechecked = true;
            thread::sleep(POLL_INTERVAL);
            let fresh = refresh(run, stream, true, 1, record)?;
            record(&format!(
                "event=city_exit_recheck position={here:?} stable_height={stable_height} fresh={fresh:?}"
            ))?;
            if fresh.is_some() {
                return Ok(());
            }
        }
        record(&format!(
            "event=recovery_exhausted position={here:?} attempts={} reason=no_local_exit stable_height={stable_height} clearance_xy={distance} excluded={}",
            run.city.as_ref().unwrap().rollback.exits.len(), excluded.len()
        ))?;
        return Err(TRAPPED.into());
    };
    if state.exits.len() >= 24 || state.exits.contains(&point) {
        record(&format!(
            "event=recovery_exhausted position={here:?} attempts={} reason=exit_cycle",
            state.exits.len()
        ))?;
        return Err(TRAPPED.into());
    }
    state.exits.push(point);
    record(&format!(
        "event=recovery_escalated position={here:?} point={point:?} attempt={}",
        state.exits.len()
    ))?;
    let before = run.client_tick;
    let mode = if probe.is_some() {
        Maneuver::ClientExit
    } else {
        Maneuver::Local(8)
    };
    match run.maneuver(stream, here, point, mode, record) {
        Err(reason) if matches!(reason.as_str(), TRAPPED | LEG_BLOCKED | DOOR_BLOCKED) => {
            record(&format!(
                "event=city_attempt_failed stage=exit point={point:?} error={reason:?}"
            ))?;
            return Ok(());
        }
        Err(reason) if needs_client_report(&reason) || reason == TIMEOUT => {
            record(&format!(
                "event=city_attempt_failed stage=exit error={reason:?}"
            ))?;
            await_position(run, stream, record)?;
            return Ok(());
        }
        Err(reason) => return Err(reason),
        Ok(_) => {}
    }
    if run.client_tick <= before {
        await_position(run, stream, record)?;
        return Ok(());
    }
    let actual = run.route_position.ok_or(TRAPPED)?;
    if trail::xy(here, actual) < 8 * 8 {
        return record(&format!("event=recovery_stalled origin={here:?} point={point:?} position={actual:?} reason=no_progress"));
    }
    if trail::advanced(here, actual, point) {
        // Короткий подтверждённый шаг расходует попытку, но его недостигнутый
        // конец не должен запрещать следующий шаг в том же направлении.
        if let Some(last) = run.city.as_mut().unwrap().rollback.exits.last_mut() {
            *last = actual;
        }
        if probe.is_some() {
            run.navigator
                .as_mut()
                .unwrap()
                .observe_floor(here, actual)?;
        }
    }
    record(&format!(
        "event=recovery_progress origin={origin:?} position={actual:?} clearance_xy={} minimum_xy={}",
        goal.clearance_xy(actual),goal.minimum_xy()
    ))
}

pub(super) fn recover(
    run: &mut ActionRun,
    stream: &mut (impl Read + Write),
    target: ActorSummary,
    stage: &str,
    error: &mut NavFailure,
    record: &mut impl FnMut(&str) -> Result<(), String>,
) -> Result<bool, String> {
    let id = target.id;
    let survey = run.city.as_mut().unwrap();
    let primary = survey.interrupted.unwrap_or(target);
    let message = String::from(error.clone());
    record(&format!(
        "event=city_attempt_failed stage={stage} id={id} point={:?} primary={:?} position={:?} tick={:?} report_age_ms={:?} error={message:?}",
        target.position, primary.position, run.route_position, run.client_tick, run.client_report_at.map(|time|time.elapsed().as_millis())
    ))?;
    let needs_report = match error {
        NavFailure::Fatal(text) if text == TRAPPED => false,
        NavFailure::PositionLost => true,
        // Неподтверждённый переход возвращает подробную ошибку отрезка.
        // Он не разрешает ни зачёт прохода, ни откат по последней точке.
        NavFailure::Fatal(text)
            if stage == "walk" && text.starts_with(crate::navigation::LEG_TIMEOUT_PREFIX) =>
        {
            record(&format!(
                "event=city_leg_unconfirmed id={id} next=wait_for_position tick={:?} world_position={:?}",
                run.client_tick, run.steering.world_position
            ))?;
            true
        }
        NavFailure::Fatal(text) if needs_client_report(text) => true,
        NavFailure::Fatal(text) if text == TIMEOUT => {
            if stage == "dialog" {
                // Ответ мог задержаться. Не повторяем взаимодействие немедленно.
                *error = NavFailure::TargetTimeout;
                return Ok(false);
            }
            true
        }
        NavFailure::Unreachable(reason)
            if reason != DOOR_BLOCKED
                && reason != LEG_BLOCKED
                && run
                    .route_position
                    .is_some_and(|here| run.steering.trail.has_return(here)) =>
        {
            false
        }
        NavFailure::TargetTimeout | NavFailure::SectorTimeout | NavFailure::Exhausted(_) => false,
        // После выхода из ловушки район уже получает другую площадку.
        // Не повторяем исчезнувшую цель, закрытую дверь или сбой канала.
        _ => return Ok(false),
    };
    let trapped = matches!(error, NavFailure::Fatal(reason) if reason == TRAPPED);
    let depth = survey.rollback.next_depth(primary);
    if depth.is_none() {
        record(&format!(
            "event=city_rollback_limit id={id} primary={:?} rollbacks={}",
            primary.position, MAX_RETURNS
        ))?;
        if !needs_report && !trapped {
            return Ok(false);
        }
    }
    run.deadline = Instant::now() + NAVIGATION_TIMEOUT;
    let here = if let Some(position) = refresh(run, stream, needs_report, POSITION_POLLS, record)? {
        run.city.as_mut().unwrap().rollback.pending_passage = None;
        position
    } else {
        record(&format!(
            "event=city_rollback_failed id={id} reason=no_fresh_position polls={POSITION_POLLS}"
        ))?;
        await_position(run, stream, record)?
    };
    let Some(minimum) = depth else {
        if trapped
            && run.client_tick.is_some()
            && run.navigator.as_mut().unwrap().has_start_layer(here)?
        {
            // Лимит относится к цели. Завершить выход всё равно необходимо.
            let rollback = &mut run.city.as_mut().unwrap().rollback;
            if rollback.pending.is_none() {
                rollback.require_exit(ReturnGoal {
                    trap: run.steering.recovery.trap_origin().unwrap_or(here),
                    origin: here,
                    steps: MAX_ROLLBACK,
                });
            }
            *error = NavFailure::Exhausted(message);
            record(&format!("event=city_rollback_deferred id={id} position={here:?} reason=goal_limit next=escape"))?;
        } else if needs_report {
            *error = NavFailure::Exhausted(message);
            record(&format!("event=city_rollback_deferred id={id} position={here:?} reason=goal_limit next=survey"))?;
        }
        return Ok(false);
    };
    let steps = run.steering.recovery.next_return_depth(minimum);
    let can_return = run.client_tick.is_some() && run.steering.trail.has_return(here);
    record(&format!("event=city_rollback_started id={id} origin={here:?} requested_steps={steps} history={can_return}"))?;
    let (actual, strategy) = if can_return || trapped {
        match run.return_by_or_step(stream, here, steps, record) {
            Ok(point) => (point, "retreat"),
            Err(reason) => {
                record(&format!(
                    "event=city_rollback_failed id={id} position={:?} error={reason:?}",
                    run.route_position
                ))?;
                if needs_client_report(&reason) || reason == TIMEOUT {
                    run.deadline = Instant::now() + ACTION_TIMEOUT;
                    let point = if let Some(position) =
                        refresh(run, stream, true, POSITION_POLLS, record)?
                    {
                        position
                    } else {
                        record(&format!("event=city_rollback_failed id={id} reason=no_fresh_position polls={POSITION_POLLS}"))?;
                        await_position(run, stream, record)?
                    };
                    (point, "replan")
                } else if reason == TRAPPED {
                    let point = run.route_position.ok_or(TRAPPED)?;
                    if run.client_tick.is_none()
                        || !run.navigator.as_mut().unwrap().has_start_layer(point)?
                    {
                        return Err(reason);
                    }
                    record(&format!("event=city_rollback_deferred id={id} position={point:?} reason=no_local_exit next=escape"))?;
                    (point, "defer")
                } else {
                    return Err(reason);
                }
            }
        }
    } else {
        (here, "replan")
    };
    run.interaction_target = None;
    run.steering.travel = None;
    let survey = run.city.as_mut().unwrap();
    survey.reset_motion();
    if can_return || trapped {
        let goal = ReturnGoal {
            trap: run.steering.recovery.trap_origin().unwrap_or(here),
            origin: here,
            steps,
        };
        if goal.clearance_xy(actual) < goal.minimum_xy()
            || !run.navigator.as_mut().unwrap().has_start_layer(actual)?
        {
            survey.rollback.require_exit(goal);
            record(&format!("event=city_rollback_shortfall position={actual:?} clearance_xy={} minimum_xy={} next=escape",goal.clearance_xy(actual),goal.minimum_xy()))?;
        } else {
            survey.rollback.recent_exit = Some(goal.trap);
        }
    }
    if id == 0 {
        run.navigator
            .as_mut()
            .unwrap()
            .save_sector_obstacles(primary.position);
        survey.retry_district(
            primary.position,
            target.position,
            actual,
            "rollback",
            record,
        )?;
    } else {
        survey.release_actor(id);
        if actual != here || strategy == "defer" {
            survey.rollback.defer_actor_once = Some(id);
        }
    }
    survey.interrupted = None;
    let next = if survey.rollback.pending.is_some() {
        "escape"
    } else {
        "survey"
    };
    record(&format!(
        "event=city_rollback_completed id={id} primary={:?} position={actual:?} strategy={strategy} next={next} defer_actor_once={:?}",
        primary.position, survey.rollback.defer_actor_once
    ))?;
    Ok(true)
}

#[cfg(test)]
#[path = "rollback_tests.rs"]
mod tests;

#[cfg(test)]
mod observation_tests {
    use super::super::super::{LegOutcome, RouteLeg};
    use super::super::tests::{hall_snapshot, movement_frames, Snapshots};
    use super::*;
    use crate::ig_api::protocol::write_frame;
    use std::io::Cursor;

    fn empty_hall(position: Position, seq: u32) -> Vec<u8> {
        let mut world = hall_snapshot(position, seq);
        // Убираем единственного NPC и оставляем пустые списки объектов и предметов.
        world.truncate(world.len() - 51 - 4);
        world.extend([0; 4]);
        world
    }

    fn hall_with_target(position: Position, seq: u32, selected: u32) -> Vec<u8> {
        let mut world = hall_snapshot(position, seq);
        // После ID цели идут счётчик объектов, один NPC и счётчик предметов.
        let offset = world.len() - 2 - 51 - 2 - 4;
        world[offset..offset + 4].copy_from_slice(&selected.to_le_bytes());
        world
    }

    fn ack(replies: &mut Vec<u8>, seq: u32) {
        let mut body = 1u32.to_le_bytes().to_vec();
        body.extend(seq.to_le_bytes());
        body.extend([0; 6]);
        write_frame(replies, 0x31, seq, &body).unwrap();
    }

    fn dialog(replies: &mut Vec<u8>, revision: u32) {
        let mut body = 1u32.to_le_bytes().to_vec();
        body.extend(revision.to_le_bytes());
        body.extend(2u16.to_le_bytes());
        body.extend(32u16.to_le_bytes());
        body.extend(2u32.to_le_bytes());
        body.extend([0; 6]);
        write_frame(replies, 0x40, 0, &body).unwrap();
    }

    #[test]
    fn passage_hint_requires_a_live_world_and_a_missing_client_report() {
        for revision in [1, 2] {
            let mut run = super::super::super::tests::flat_navigation();
            let link = Passage {
                start: [-84328, 150088, -3112],
                end: [-84536, 150088, -3112],
            };
            let mut survey = Survey::new(GLUDIN, vec![]);
            survey.previous_timeout = Some((7, link));
            survey.observe_passage(2, Some(link), true);
            assert!(survey.previous_timeout.is_none());
            run.city = Some(survey);
            run.client_tick = Some(100);
            run.oldest_revision = 1;
            let mut replies = Vec::new();
            write_frame(&mut replies, 0x53, 6, &hall_snapshot(link.start, revision)).unwrap();
            let mut stream = Snapshots(Cursor::new(replies), Vec::new());
            let start = Instant::now();
            let mut times = [start, start, start].into_iter();
            let result = wait_for_position(&mut run, &mut stream, &mut |_| Ok(()), || {
                times.next().unwrap_or(start + POSITION_WAIT)
            });
            assert!(result.unwrap_err().starts_with("ERR-IG-025"));
            assert_eq!(
                run.city.unwrap().rollback.timed_out_passage,
                (revision > 1).then_some((2, link))
            );
            assert!(stream.1.is_empty());
        }
    }

    #[test]
    fn switching_nearby_npc_allows_only_the_initial_release_of_the_previous_target() {
        let start = [-84596, 152191, -3125];
        for (changes, accepted) in [
            (vec![0, 2], true),
            (vec![0, 7, 2], false),
            (vec![2, 0, 2], false),
            (vec![0, 0, 2], false),
        ] {
            let mut run = super::super::super::tests::flat_navigation();
            run.navigator = None;
            run.snapshot_position = start;
            run.city = Some(Survey::new(GLUDIN, Vec::new()));
            let mut replies = Vec::new();
            write_frame(&mut replies, 0x53, 6, &hall_with_target(start, 6, 9)).unwrap();
            ack(&mut replies, 7);
            for (index, selected) in changes.into_iter().enumerate() {
                let mut body = 1u32.to_le_bytes().to_vec();
                body.extend((7 + index as u32).to_le_bytes());
                body.extend(2u16.to_le_bytes());
                if selected == 0 {
                    body.extend(15u16.to_le_bytes());
                    body.extend(run.own_id.to_le_bytes());
                } else {
                    body.extend(28u16.to_le_bytes());
                    body.extend((selected as u32).to_le_bytes());
                }
                write_frame(&mut replies, 0x40, 0, &body).unwrap();
            }
            write_frame(&mut replies, 0x53, 8, &hall_with_target(start, 10, 2)).unwrap();
            ack(&mut replies, 9);
            dialog(&mut replies, 11);
            write_frame(&mut replies, 0x53, 10, &hall_with_target(start, 11, 2)).unwrap();
            let mut stream = Snapshots(Cursor::new(replies), Vec::new());
            let result = run.try_dialog(&mut stream, 2, 80, None, &mut |_| Ok(()));
            if accepted {
                assert_eq!(result, Ok(true));
                assert_eq!(stream.1.len(), 2);
                assert_eq!(&stream.1[1][..2], &3u16.to_le_bytes());
            } else {
                assert_eq!(result, Err(TARGET_LOST.into()));
                assert_eq!(stream.1.len(), 1);
            }
        }
    }

    #[test]
    fn nearby_npc_requires_selection_even_without_a_walk() {
        let start = [-84596, 152191, -3125];
        for (previous, expected) in [(0, vec![6, 3]), (9, vec![6, 3]), (0, vec![6]), (2, vec![3])] {
            let mut run = super::super::super::tests::flat_navigation();
            run.navigator = None;
            run.snapshot_position = start;
            run.city = Some(Survey::new(GLUDIN, Vec::new()));
            let mut replies = Vec::new();
            write_frame(&mut replies, 0x53, 6, &hall_with_target(start, 6, previous)).unwrap();
            ack(&mut replies, 7);
            if expected.len() == 2 {
                // Подтверждение команды приходит раньше смены цели в мире.
                write_frame(&mut replies, 0x53, 8, &hall_with_target(start, 6, previous)).unwrap();
                write_frame(&mut replies, 0x53, 9, &hall_with_target(start, 9, 2)).unwrap();
                ack(&mut replies, 10);
            }
            let seq = if expected.len() == 2 { 11 } else { 8 };
            dialog(&mut replies, seq);
            write_frame(&mut replies, 0x53, seq, &hall_with_target(start, seq, 2)).unwrap();
            let mut stream = Snapshots(Cursor::new(replies), Vec::new());
            assert!(run
                .try_dialog(&mut stream, 2, 80, None, &mut |_| Ok(()))
                .unwrap());
            let commands: Vec<_> = stream
                .1
                .iter()
                .map(|body| {
                    assert_eq!(&body[2..6], &2u32.to_le_bytes());
                    u16::from_le_bytes([body[0], body[1]])
                })
                .collect();
            assert_eq!(commands, expected);
        }
    }

    #[test]
    fn page_ahead_of_selection_snapshot_prevents_duplicate_action() {
        let start = [-84596, 152191, -3125];
        let mut run = super::super::super::tests::flat_navigation();
        run.navigator = None;
        run.snapshot_position = start;
        run.city = Some(Survey::new(GLUDIN, Vec::new()));
        let mut replies = Vec::new();
        write_frame(&mut replies, 0x53, 6, &hall_snapshot(start, 6)).unwrap();
        ack(&mut replies, 7);
        dialog(&mut replies, 9);
        for seq in [8, 9] {
            write_frame(&mut replies, 0x53, seq, &hall_with_target(start, seq, 2)).unwrap();
        }
        let mut stream = Snapshots(Cursor::new(replies), Vec::new());
        assert!(run
            .try_dialog(&mut stream, 2, 80, None, &mut |_| Ok(()))
            .unwrap());
        assert_eq!(stream.1.len(), 1);
        assert_eq!(&stream.1[0][..2], &6u16.to_le_bytes());
    }

    #[test]
    fn selection_does_not_authorize_action_on_another_target_or_after_displacement() {
        let start = [-84596, 152191, -3125];
        for (selected, position) in [(7, start), (2, [-84596, 152100, -3125])] {
            let mut run = super::super::super::tests::flat_navigation();
            run.navigator = None;
            run.snapshot_position = start;
            run.city = Some(Survey::new(GLUDIN, Vec::new()));
            let mut replies = Vec::new();
            write_frame(&mut replies, 0x53, 6, &hall_snapshot(start, 6)).unwrap();
            ack(&mut replies, 7);
            client_report(&mut replies, 100, position);
            write_frame(
                &mut replies,
                0x53,
                8,
                &hall_with_target(position, 8, selected),
            )
            .unwrap();
            let mut stream = Snapshots(Cursor::new(replies), Vec::new());
            assert_eq!(
                run.try_dialog(&mut stream, 2, 80, None, &mut |_| Ok(())),
                Err(TARGET_LOST.into())
            );
            assert_eq!(stream.1.len(), 1);
            assert_eq!(&stream.1[0][..2], &6u16.to_le_bytes());
        }
    }

    fn client_report(replies: &mut Vec<u8>, tick: u64, position: Position) {
        let mut event = 1u32.to_le_bytes().to_vec();
        event.extend(6u32.to_le_bytes());
        event.extend(10u16.to_le_bytes());
        event.extend(1u32.to_le_bytes());
        event.extend(1u32.to_le_bytes());
        event.extend(tick.to_le_bytes());
        for coordinate in position.into_iter().chain([0]) {
            event.extend(coordinate.to_le_bytes());
        }
        write_frame(replies, 0x40, 0, &event).unwrap();
    }

    #[test]
    fn no_safe_exit_rechecks_once_without_forgetting_attempts() {
        let here = [600, 600, 512];
        let mut run = super::super::super::tests::flat_navigation();
        run.route_position = Some(here);
        run.client_tick = Some(100);
        let bounds = CityBounds {
            center: [600, 600],
            radius: 800,
        };
        let mut survey = Survey::new(bounds, vec![]);
        let goal = ReturnGoal {
            origin: here,
            trap: here,
            steps: 5,
        };
        survey.rollback.require_exit(goal);
        survey.rollback.exits.push([600, 632, 512]);
        run.city = Some(survey);
        let mut replies = Vec::new();
        client_report(&mut replies, 101, here);
        write_frame(&mut replies, 0x53, 6, &hall_snapshot(here, 6)).unwrap();
        let mut stream = Snapshots(Cursor::new(replies), Vec::new());
        leave_trap(&mut run, &mut stream, &mut |_| Ok(())).unwrap();
        assert_eq!(run.client_tick, Some(101));
        assert_eq!(
            leave_trap(&mut run, &mut stream, &mut |_| Ok(())),
            Err(TRAPPED.into())
        );
        assert!(stream.1.is_empty());
        let state = &mut run.city.as_mut().unwrap().rollback;
        assert_eq!(state.exits, vec![[600, 632, 512]]);
        assert!(state.pending.is_some());
        state.clear_pending();
        assert!(!state.exit_rechecked);
    }

    #[test]
    fn unconfirmed_passage_090_waits_for_new_tick_in_both_directions() {
        for (origin, waypoint, last) in [
            (
                [-84326, 150094, -3129],
                [-84536, 150088, -3112],
                [-84526, 150254, -3129],
            ),
            (
                [-84538, 150082, -3127],
                [-84328, 150088, -3112],
                [-84485, 150254, -3130],
            ),
        ] {
            let mut run = super::super::super::tests::flat_navigation();
            run.navigator = None;
            run.route_position = Some(last);
            run.client_tick = Some(100);
            run.city = Some(Survey::new(GLUDIN, Vec::new()));
            let target = ActorSummary {
                id: 2,
                kind: 2,
                position: waypoint,
                dead: false,
                attackable: false,
            };
            let leg = RouteLeg {
                origin,
                waypoint,
                next: None,
                source: WalkMode::Route,
            };
            let mut error = match run.expired_leg(&leg, target, None, Some(last)) {
                Err(reason) => NavFailure::from(reason),
                Ok(_) => panic!("Проход без свежего отчёта нельзя зачесть"),
            };
            let mut replies = Vec::new();
            client_report(&mut replies, 100, last);
            write_frame(&mut replies, 0x53, 6, &hall_snapshot(waypoint, 6)).unwrap();
            client_report(&mut replies, 101, last);
            write_frame(&mut replies, 0x53, 7, &hall_snapshot(waypoint, 7)).unwrap();
            let mut stream = Snapshots(Cursor::new(replies), Vec::new());
            assert!(recover(
                &mut run,
                &mut stream,
                target,
                "walk",
                &mut error,
                &mut |_| Ok(())
            )
            .unwrap());
            assert_eq!(run.client_tick, Some(101));
            assert_eq!(run.route_position, Some(last));
            assert!(run.city.unwrap().visited.is_empty());
            assert!(stream.1.is_empty());
        }
    }

    #[test]
    fn brief_loss_during_motion_only_rechecks_the_same_npc() {
        let origin = [-84596, 152100, -3125];
        let waypoint = [-84596, 152200, -3125];
        let target = ActorSummary {
            id: 2,
            kind: 2,
            attackable: false,
            dead: false,
            position: [-84596, 152253, -3125],
        };
        for returns in [true, false] {
            let mut run = super::super::super::tests::flat_navigation();
            run.navigator = None;
            run.snapshot_position = origin;
            run.city = Some(Survey::new(GLUDIN, Vec::new()));
            let mut replies = Vec::new();
            movement_frames(
                &mut replies,
                6,
                origin,
                waypoint,
                100,
                &[(200, waypoint)],
                None,
            );
            // Заменяем штатный снимок из movement_frames на снимок без цели.
            let mut original = Vec::new();
            write_frame(&mut original, 0x53, 7, &hall_snapshot(origin, 6)).unwrap();
            assert!(replies.ends_with(&original));
            replies.truncate(replies.len() - original.len());
            write_frame(&mut replies, 0x53, 7, &empty_hall(waypoint, 7)).unwrap();
            let next = if returns {
                hall_snapshot(waypoint, 8)
            } else {
                empty_hall(waypoint, 8)
            };
            write_frame(&mut replies, 0x53, 8, &next).unwrap();
            let mut stream = Snapshots(Cursor::new(replies), Vec::new());
            let leg = RouteLeg {
                origin,
                waypoint,
                next: None,
                source: WalkMode::Route,
            };
            let outcome = run.walk_leg(&mut stream, &leg, target, 80, None, &mut |_| Ok(()));
            if returns {
                assert!(
                    matches!(outcome, Ok(LegOutcome::Arrived(position, _, _)) if position == waypoint)
                );
            } else {
                assert!(matches!(outcome, Err(reason) if reason == TARGET_LOST));
            }
            assert_eq!(stream.1.len(), 1);
        }
    }

    #[test]
    fn missing_npc_gets_one_snapshot_without_repeating_the_dialog_command() {
        let start = [-84596, 152200, -3125];
        for returns in [true, false] {
            let mut run = super::super::super::tests::flat_navigation();
            run.navigator = None;
            run.snapshot_position = start;
            run.city = Some(Survey::new(GLUDIN, Vec::new()));
            let mut replies = Vec::new();
            write_frame(&mut replies, 0x53, 6, &hall_with_target(start, 6, 2)).unwrap();
            let mut ack = 1u32.to_le_bytes().to_vec();
            ack.extend(7u32.to_le_bytes());
            ack.extend([0; 6]);
            write_frame(&mut replies, 0x31, 7, &ack).unwrap();
            for seq in [8, 9] {
                let mut world = hall_snapshot(start, seq);
                if seq == 8 || !returns {
                    world = empty_hall(start, seq);
                } else {
                    let mut dialog = 1u32.to_le_bytes().to_vec();
                    dialog.extend(seq.to_le_bytes());
                    dialog.extend(2u16.to_le_bytes());
                    dialog.extend(32u16.to_le_bytes());
                    dialog.extend(2u32.to_le_bytes());
                    dialog.extend([0; 6]);
                    write_frame(&mut replies, 0x40, 0, &dialog).unwrap();
                }
                write_frame(&mut replies, 0x53, seq, &world).unwrap();
            }
            let mut stream = Snapshots(Cursor::new(replies), Vec::new());
            let result = run.try_dialog(&mut stream, 2, 80, None, &mut |_| Ok(()));
            assert_eq!(
                result,
                if returns {
                    Ok(true)
                } else {
                    Err(TARGET_LOST.into())
                }
            );
            assert_eq!(stream.1.len(), 1);
        }
    }

    #[test]
    fn different_world_position_does_not_authorize_rollback() {
        let mut run = super::super::super::tests::flat_navigation();
        let navigation = [-79870, 150024, -3044];
        let world = [-80584, 150280, -3040];
        run.route_position = Some(navigation);
        run.client_tick = Some(535544718);
        let mut replies = Vec::new();
        write_frame(&mut replies, 0x53, 6, &hall_snapshot(world, 1447)).unwrap();
        let mut stream = Snapshots(Cursor::new(replies), Vec::new());
        assert_eq!(
            refresh(&mut run, &mut stream, true, 1, &mut |_| Ok(())).unwrap(),
            None
        );
        assert_eq!(run.steering.world_position, world);
        assert_eq!(run.route_position, Some(navigation));
        assert!(stream.1.is_empty());
    }
}
