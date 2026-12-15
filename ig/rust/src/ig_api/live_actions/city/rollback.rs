//! Выход из ловушки и передача управления обычному планировщику обхода.
use super::super::recovery::{needs_client_report, MAX_ROLLBACK, ROLLBACK_STEP};
use super::super::{DOOR_BLOCKED, LEG_BLOCKED, NAVIGATION_TIMEOUT, TIMEOUT, TRAPPED};
use super::*;

const MAX_RETURNS: usize = MAX_ROLLBACK / ROLLBACK_STEP;
const POSITION_POLLS: usize = 8;

#[derive(Default)]
pub(super) struct Rollback {
    goals: HashMap<(u32, Position), GoalHistory>,
    pub(super) defer_actor_once: Option<u32>,
}

#[derive(Default)]
struct GoalHistory {
    attempts: usize,
    rollbacks: usize,
}

impl Rollback {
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
    record: &mut impl FnMut(&str) -> Result<(), String>,
) -> Result<Option<Position>, String> {
    let before = run.client_tick;
    let origin = run.route_position;
    for poll in 1..=POSITION_POLLS {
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
            if wait_for_report {
                record(&format!(
                    "event=city_position_restored polls={poll} tick={:?} position={actual:?}",
                    run.client_tick
                ))?;
            }
            return Ok(Some(actual));
        }
        if poll < POSITION_POLLS {
            thread::sleep(POLL_INTERVAL);
        }
    }
    Ok(None)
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
        "event=city_attempt_failed stage={stage} id={id} point={:?} primary={:?} position={:?} tick={:?} error={message:?}",
        target.position, primary.position, run.route_position, run.client_tick
    ))?;
    let needs_report = match error {
        NavFailure::Fatal(text) if text == TRAPPED => false,
        NavFailure::PositionLost => true,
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
    let Some(here) = refresh(run, stream, needs_report, record)? else {
        record(&format!(
            "event=city_rollback_failed id={id} reason=no_fresh_position polls={POSITION_POLLS}"
        ))?;
        return Err(message);
    };
    let Some(minimum) = depth else {
        if needs_report
            || (trapped
                && run.client_tick.is_some()
                && run.navigator.as_mut().unwrap().has_start_layer(here)?)
        {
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
                    let Some(point) = refresh(run, stream, true, record)? else {
                        record(&format!("event=city_rollback_failed id={id} reason=no_fresh_position polls={POSITION_POLLS}"))?;
                        return Err(reason);
                    };
                    (point, "replan")
                } else if reason == TRAPPED {
                    let point = run.route_position.ok_or(TRAPPED)?;
                    if run.client_tick.is_none()
                        || !run.navigator.as_mut().unwrap().has_start_layer(point)?
                    {
                        return Err(reason);
                    }
                    record(&format!("event=city_rollback_deferred id={id} position={point:?} reason=no_local_exit next=survey"))?;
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
    record(&format!(
        "event=city_rollback_completed id={id} primary={:?} position={actual:?} strategy={strategy} next=survey defer_actor_once={:?}",
        primary.position, survey.rollback.defer_actor_once
    ))?;
    Ok(true)
}

#[cfg(test)]
#[path = "rollback_tests.rs"]
mod tests;
