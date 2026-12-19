//! Первая встреча с игроком и сопровождение подвижной цели в пределах обхода.

use super::{
    distance_squared, ActionRun, ActorSummary, Candidate, Evidence, HashMap, Instant, NavFailure,
    Position, Read, Survey, WalkMode, WorldSnapshot, Write, POLL_INTERVAL, VISIT_RADIUS,
};
use std::time::Duration;

const INVITATION: &str = "Спорим, не убежишь от меня?";
const FAREWELL: &str = "Все, я устал xD";
const REACTION_TIME: Duration = Duration::from_secs(60);
const FOLLOW_TIME: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(super) struct Encounters {
    active: HashMap<u32, bool>,
    ignored: HashMap<u32, &'static str>,
    events: Vec<String>,
    follow_deadline: Option<Instant>,
    excluded: HashMap<u32, (u8, bool)>,
}

impl Encounters {
    pub(super) fn ignored(&self, id: u32) -> bool {
        self.ignored.contains_key(&id)
    }

    pub(super) fn stop_reason(&self, id: u32) -> &'static str {
        self.ignored.get(&id).copied().unwrap_or("target_lost")
    }

    pub(super) fn ignored_count(&self) -> usize {
        self.ignored.len()
    }

    pub(super) fn flush(
        &mut self,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        for event in self.events.drain(..) {
            record(&event)?;
        }
        Ok(())
    }
}

impl Survey {
    pub(in crate::ig_api::live_actions) fn observe_summon_event(
        &mut self,
        id: u32,
        value: Option<u8>,
        revision: u32,
    ) {
        if value.is_some_and(|kind| kind != 0) || self.players.excluded.contains_key(&id) {
            self.players.events.push(format!(
                "event=city_summon_event id={id} summon_kind={value:?} revision={revision}"
            ));
        }
    }

    pub(in crate::ig_api::live_actions) fn follow_expired(&self, now: Instant) -> bool {
        self.players.follow_deadline.is_some_and(|end| now >= end)
            || self.dialog_deadline.is_some_and(|end| now >= end)
    }

    pub(super) fn observe_players(&mut self, world: &WorldSnapshot) {
        if let Some(entries) = &world.excluded {
            let revision = world.revision;
            let players = &mut self.players;
            for (actor, kind) in entries {
                let id = actor.id;
                if players.excluded.insert(id, (*kind, true)) != Some((*kind, false)) {
                    players.events.push(format!(
                        "event=city_summon_excluded id={id} summon_kind={kind} revision={revision}"
                    ));
                }
            }
            players.excluded.retain(|id, (_, visible)| {
                if std::mem::take(visible) {
                    return true;
                }
                let present = world.actors.iter().any(|actor| actor.id == *id);
                players.events.push(format!(
                    "event=city_summon_cleared id={id} present={present} revision={revision}"
                ));
                false
            });
        }
        let Encounters {
            active,
            ignored,
            events,
            ..
        } = &mut self.players;
        for actor in &world.actors {
            let id = actor.id;
            if actor.kind != 1
                || id == 0
                || id == world.own.id
                || (self.visited.contains(&id) && !active.contains_key(&id))
                || ignored.contains_key(&id)
            {
                continue;
            }
            if !self.bounds.contains(actor.position) {
                if active.remove(&id).is_some() && !self.visited.contains(&id) {
                    self.seen.remove(&id);
                    ignored.insert(id, "outside");
                    events.push(format!(
                        "event=city_player_ignored id={id} reason=outside position={:?} revision={}",
                        actor.position, world.revision
                    ));
                }
            } else if !actor.dead || active.contains_key(&id) {
                self.seen.insert(id);
                active.insert(id, true);
            }
        }
        // Только успешно полученный снимок завершает встречу. Причина
        // исчезновения (телепорт, отзыв или уход из видимости) неизвестна.
        active.retain(|&id, visible| {
            if std::mem::take(visible) {
                return true;
            }
            if self.visited.contains(&id) {
                return false;
            }
            self.seen.remove(&id);
            ignored.insert(id, "disappeared");
            events.push(format!(
                "event=city_player_ignored id={id} reason=disappeared revision={}",
                world.revision
            ));
            false
        });
    }

    fn chase_target(&self, world: &WorldSnapshot, id: u32) -> Option<ActorSummary> {
        world
            .actors
            .iter()
            .copied()
            .find(|actor| actor.id == id && actor.kind == 1 && self.eligible(actor, world.own.id))
    }
}

fn general_chat(
    run: &mut ActionRun,
    stream: &mut (impl Read + Write),
    id: u32,
    event: &str,
    text: &str,
    record: &mut impl FnMut(&str) -> Result<(), String>,
) -> Result<bool, NavFailure> {
    let mut fields = 0i32.to_le_bytes().to_vec();
    super::super::put_string(&mut fields, text)?;
    super::super::put_string(&mut fields, "")?;
    record(&format!(
        "event=city_{event}_requested id={id} channel=general"
    ))?;
    match run.command(stream, 4, &fields, &mut Evidence::Idle) {
        Ok(()) => Ok(true),
        Err(error) if error.starts_with("ERR-IG-022: сервис IG отклонил команду 4,") =>
        {
            record(&format!(
                "event=city_{event}_rejected id={id} error={error:?}"
            ))?;
            Ok(false)
        }
        Err(error) => {
            record(&format!("event=city_{event}_unconfirmed id={id}"))?;
            Err(error.into())
        }
    }
}

fn stationary_timeout(initial: Position, current: Position, elapsed: Duration) -> bool {
    initial[..2] == current[..2] && elapsed >= REACTION_TIME
}

pub(super) fn challenge(
    run: &mut ActionRun,
    stream: &mut (impl Read + Write),
    position: Position,
    candidate: Candidate,
    attempt: usize,
    record: &mut impl FnMut(&str) -> Result<(), String>,
) -> Result<(), NavFailure> {
    let id = candidate.actor.id;
    if run.city.as_ref().unwrap().visited.contains(&id) {
        return Ok(());
    }
    let result = meet_player(
        run,
        stream,
        position,
        candidate,
        attempt,
        FOLLOW_TIME,
        record,
    );
    finish_encounter(run, stream, id, result, record)
}

fn finish_encounter(
    run: &mut ActionRun,
    stream: &mut (impl Read + Write),
    id: u32,
    result: Result<(), NavFailure>,
    record: &mut impl FnMut(&str) -> Result<(), String>,
) -> Result<(), NavFailure> {
    // Снимаем ограничение при любом исходе, до следующего запроса обхода.
    let survey = run.city.as_mut().unwrap();
    let elapsed = survey.follow_expired(Instant::now());
    survey.players.follow_deadline = None;
    if !elapsed || !matches!(result, Err(NavFailure::TargetTimeout)) {
        return result;
    }
    run.deadline = Instant::now() + super::ACTION_TIMEOUT;
    let world = run.snapshot(stream, &mut Evidence::Idle)?;
    let survey = run.city.as_ref().unwrap();
    if !survey.bounds.contains(world.own.position) {
        return Err("ERR-IG-034: персонаж покинул границы города".into());
    }
    if survey.chase_target(&world, id).is_none() {
        record(&format!(
            "event=city_chase_stopped id={id} reason=unavailable"
        ))?;
        return Ok(());
    }
    record(&format!(
        "event=city_chase_stopped id={id} reason=time_limit"
    ))?;
    if general_chat(run, stream, id, "farewell", FAREWELL, record)? {
        record(&format!("event=city_farewell_ack id={id}"))?;
    }
    Ok(())
}

fn meet_player(
    run: &mut ActionRun,
    stream: &mut (impl Read + Write),
    position: Position,
    candidate: Candidate,
    attempt: usize,
    follow_time: Duration,
    record: &mut impl FnMut(&str) -> Result<(), String>,
) -> Result<(), NavFailure> {
    let id = candidate.actor.id;
    if candidate
        .preview
        .as_ref()
        .is_none_or(|path| !path.is_empty())
    {
        chase(run, stream, position, candidate, record)?;
    }
    let mut invitation = None;
    loop {
        run.deadline = Instant::now() + super::ACTION_TIMEOUT;
        let world = run.snapshot(stream, &mut Evidence::Idle)?;
        let survey = run.city.as_ref().unwrap();
        let Some(actor) = survey.chase_target(&world, id) else {
            let reason = match world.actors.iter().find(|actor| actor.id == id) {
                None => "disappeared",
                Some(actor) if !survey.bounds.contains(actor.position) => "outside",
                Some(_) => "unavailable",
            };
            record(&format!("event=city_chase_stopped id={id} reason={reason}"))?;
            return Ok(());
        };
        let here = world.own.position;
        if !survey.bounds.contains(here) {
            return Err("ERR-IG-034: персонаж покинул границы города".into());
        }
        if let Some((initial, started)) =
            invitation.filter(|_| survey.players.follow_deadline.is_none())
        {
            if stationary_timeout(
                initial,
                actor.position,
                Instant::now().duration_since(started),
            ) {
                record(&format!(
                    "event=city_chase_stopped id={id} reason=stationary"
                ))?;
                return Ok(());
            }
            if initial[..2] != actor.position[..2] {
                run.city.as_mut().unwrap().players.follow_deadline =
                    Some(Instant::now() + follow_time);
                record(&format!(
                    "event=city_follow_started id={id} reaction_ms={} limit_ms={}",
                    started.elapsed().as_millis(),
                    follow_time.as_millis()
                ))?;
            }
        }
        run.update_actors(&world, id);
        if distance_squared(here, actor.position) > u128::from(VISIT_RADIUS).pow(2)
            || !run.clear_to_target(here, actor.position)?
        {
            if invitation.is_none() || run.city.as_ref().unwrap().players.follow_deadline.is_some()
            {
                run.refresh_doors(stream, &mut Evidence::Idle, here, record)?;
                chase(
                    run,
                    stream,
                    here,
                    Candidate {
                        actor,
                        preview: None,
                    },
                    record,
                )?;
                continue;
            }
        } else if invitation.is_none() {
            // Сохраняем ID до записи в канал. При потере ответа или ручном
            // вмешательстве повторная отправка могла бы продублировать фразу.
            run.check_teleport()?;
            let survey = run.city.as_mut().unwrap();
            survey.visited.insert(id);
            record(&format!("event=city_visited id={id} kind=1 result=close_enough visited={} attempt={attempt}", survey.visited.len()))?;
            if !general_chat(run, stream, id, "invitation", INVITATION, record)? {
                return Ok(());
            }
            invitation = Some((actor.position, Instant::now()));
            record(&format!(
                "event=city_invitation_ack id={id} wait_ms={}",
                REACTION_TIME.as_millis()
            ))?;
        }
        let deadline = run.city.as_ref().unwrap().players.follow_deadline;
        let pause = deadline.map_or(POLL_INTERVAL, |end| {
            POLL_INTERVAL.min(end.saturating_duration_since(Instant::now()))
        });
        std::thread::sleep(pause);
    }
}

pub(super) fn chase(
    run: &mut ActionRun,
    stream: &mut (impl Read + Write),
    mut position: Position,
    mut candidate: Candidate,
    record: &mut impl FnMut(&str) -> Result<(), String>,
) -> Result<bool, NavFailure> {
    let id = candidate.actor.id;
    let started = Instant::now();
    record(&format!(
        "event=city_chase_started id={id} origin={position:?}"
    ))?;
    loop {
        let goal = candidate.actor.position;
        // Общий исполнитель пересчитывает путь в движении. При выходе за радиус
        // обычного выбора проверяем тот же ID по новому снимку в границах города.
        let outcome = run.navigate(
            stream,
            position,
            candidate,
            VISIT_RADIUS,
            WalkMode::Route,
            record,
        );
        match outcome {
            Ok(_) | Err(NavFailure::Lost | NavFailure::Exhausted(_)) => {}
            Err(error) => return Err(error),
        }
        let players = &run.city.as_ref().unwrap().players;
        if !players.active.contains_key(&id) {
            return Err(NavFailure::Lost);
        }
        let world = run.snapshot(stream, &mut Evidence::Idle)?;
        let survey = run.city.as_ref().unwrap();
        let actor = survey.chase_target(&world, id).ok_or(NavFailure::Lost)?;
        position = run.route_position.unwrap_or(world.own.position);
        if !survey.bounds.contains(position) {
            return Err("ERR-IG-034: персонаж покинул границы города".into());
        }
        run.update_actors(&world, id);
        if distance_squared(position, actor.position) <= u128::from(VISIT_RADIUS).pow(2)
            && run.clear_to_target(position, actor.position)?
        {
            record(&format!(
                "event=city_chase_caught id={id} position={position:?} target={:?}",
                actor.position
            ))?;
            return Ok(false);
        }
        if goal == actor.position {
            return Err(outcome.err().unwrap_or(NavFailure::Lost));
        }
        if started.elapsed() >= super::super::NAVIGATION_TIMEOUT {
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

#[cfg(test)]
#[path = "player_tests.rs"]
mod tests;
