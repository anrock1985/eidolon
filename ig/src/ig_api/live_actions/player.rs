//! Сопровождение одного игрока. Сценарий задаёт радиус и ограничения области.
use super::{
    interaction, ActionRun, ActorSummary, Candidate, Evidence, NavFailure, Position, WalkMode,
    WorldSnapshot, NAVIGATION_TIMEOUT,
};
use crate::world::distance_squared;
use std::io::{Read, Write};
use std::time::Instant;

pub(super) fn current(world: &WorldSnapshot, id: u32) -> Option<ActorSummary> {
    world.actors.iter().copied().find(|actor| {
        actor.id == id && actor.kind == 1 && interaction::available(actor, world.own.id)
    })
}

pub(super) fn follow(
    run: &mut ActionRun,
    stream: &mut (impl Read + Write),
    mut position: Position,
    mut candidate: Candidate,
    radius: u32,
    record: &mut impl FnMut(&str) -> Result<(), String>,
) -> Result<(), NavFailure> {
    let id = candidate.actor.id;
    if candidate.actor.kind != 1 || !interaction::available(&candidate.actor, run.own_id) {
        return Err(NavFailure::Lost);
    }
    let started = Instant::now();
    record(&format!(
        "event=city_chase_started id={id} origin={position:?}"
    ))?;
    loop {
        let goal = candidate.actor.position;
        // Общий исполнитель пересчитывает путь в движении. При выходе за радиус
        // обычного выбора проверяем тот же ID по новому снимку в границах города.
        let outcome = run.navigate(stream, position, candidate, radius, WalkMode::Route, record);
        match outcome {
            Ok(_) | Err(NavFailure::Lost | NavFailure::Exhausted(_)) => {}
            Err(error) => return Err(error),
        }
        if run
            .city
            .as_ref()
            .is_some_and(|survey| !survey.tracking_player(id))
        {
            return Err(NavFailure::Lost);
        }
        let world = run.snapshot(stream, &mut Evidence::Idle)?;
        let actor = match &run.city {
            Some(survey) => survey.chase_target(&world, id),
            None => current(&world, id),
        }
        .ok_or(NavFailure::Lost)?;
        position = run.route_position.unwrap_or(world.own.position);
        if run
            .city
            .as_ref()
            .is_some_and(|survey| !survey.bounds().contains(position))
        {
            return Err("ERR-IG-034: персонаж покинул границы города".into());
        }
        run.update_actors(&world, id);
        if distance_squared(position, actor.position) <= u128::from(radius).pow(2)
            && run.clear_to_target(position, actor.position)?
        {
            record(&format!(
                "event=city_chase_caught id={id} position={position:?} target={:?}",
                actor.position
            ))?;
            return Ok(());
        }
        if goal == actor.position {
            return Err(outcome.err().unwrap_or(NavFailure::Lost));
        }
        if started.elapsed() >= NAVIGATION_TIMEOUT {
            return Err(NavFailure::TargetTimeout);
        }
        record(&format!(
            "event=city_chase_replan id={id} from={goal:?} to={:?}",
            actor.position
        ))?;
        candidate = Candidate {
            actor,
            preview: None,
        };
    }
}
