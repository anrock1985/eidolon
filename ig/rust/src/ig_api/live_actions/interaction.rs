//! Выбор персонажа, подход к цели и проверка ответа на диалог.
use super::{
    check_distance, city, current_target, obstacles, ActionRun, ActorSummary, Candidate, Evidence,
    NavFailure, WalkMode, WorldSnapshot, ACTION_TIMEOUT, DIALOG_WAIT, DIRECT_DISTANCE,
    DOOR_BLOCKED, MAPPED_DISTANCE, POLL_INTERVAL, TIMEOUT,
};
use crate::navigation::Route;
use crate::world::{distance_squared, Position};
use std::io::{Read, Write};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
enum DialogPhase {
    Ready,
    Selecting,
    Waiting,
}

struct DialogMotion {
    anchor: Position,
    pending: Option<Evidence>,
}

impl ActionRun {
    pub(super) fn distance_limit(&self) -> u128 {
        if self.navigator.is_some() {
            MAPPED_DISTANCE
        } else {
            DIRECT_DISTANCE
        }
    }

    pub(super) fn nearest_reachable(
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
                || (self.navigator.is_some() && visited.is_none() && actor.kind != 2)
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
        let mut isolated = Vec::new();
        for (squared, actor) in candidates {
            if squared > limit.pow(2) {
                if isolated.is_empty() {
                    check_distance(squared, limit)?;
                }
                break;
            }
            if Instant::now() >= self.deadline {
                return Err(TIMEOUT.into());
            }
            self.update_actors(world, actor.id);
            if let Some(points) = self.search_route(origin, actor, radius, 0, true, record)? {
                return Ok(Some(Candidate {
                    actor,
                    preview: Some(points),
                }));
            }
            isolated.push(actor);
            record(&format!(
                "event=target_skipped target_id={} distance_squared={squared} reason=unreachable",
                actor.id
            ))?;
        }
        let skipped = isolated.len();
        // Сначала исчерпываем обычные маршруты, включая более дальние цели.
        for actor in isolated {
            if Instant::now() >= self.deadline {
                return Err(TIMEOUT.into());
            }
            self.update_actors(world, actor.id);
            if let Some(points) = self.search_route(origin, actor, radius, 1, true, record)? {
                return Ok(Some(Candidate {
                    actor,
                    preview: Some(points),
                }));
            }
        }
        if skipped > 0 {
            return Err(format!(
                "ERR-IG-035: нет достижимой цели в пределах {limit} единиц, проверено целей: {skipped}"
            ));
        }
        Ok(None)
    }

    pub(super) fn approach(
        &mut self,
        stream: &mut (impl Read + Write),
        radius: u32,
        visited: Option<&[u32]>,
        mut record: impl FnMut(&str) -> Result<(), String>,
    ) -> Result<u32, String> {
        loop {
            let result = self.approach_once(stream, radius, visited, &mut record);
            if !matches!(&result, Err(error) if error == city::TELEPORTED) {
                return result;
            }
            self.resume_transfer(&mut record)?;
        }
    }

    fn approach_once(
        &mut self,
        stream: &mut (impl Read + Write),
        radius: u32,
        visited: Option<&[u32]>,
        mut record: impl FnMut(&str) -> Result<(), String>,
    ) -> Result<u32, String> {
        self.deadline = Instant::now() + ACTION_TIMEOUT;

        self.interaction_target = None;
        let radius_squared = u128::from(radius).pow(2);
        if let Some(navigator) = self.navigator.as_mut() {
            navigator.reset_obstacles();
        }
        // Даём сцене короткое время на первичное появление объектов после InGame.
        thread::sleep(POLL_INTERVAL);
        let (world, mut candidate) = loop {
            let world = self.snapshot(stream, &mut Evidence::Idle)?;
            self.refresh_doors(
                stream,
                &mut Evidence::Idle,
                self.route_position.unwrap_or(world.own.position),
                &mut record,
            )?;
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
        // Выбор уже близкого мирного NPC может сразу открыть разговор без выделения.
        let direct = self.navigator.is_none();
        let mut selection = if target.kind == 2
            && !target.attackable
            && world.target_id != target.id
            && (!direct || squared <= radius_squared)
        {
            Evidence::Selection {
                target: target.id,
                before: world.revision,
                approach: None,
                dialog: None,
                linked: None,
            }
        } else {
            Evidence::Idle
        };
        let selection_started = Instant::now();
        if world.target_id != target.id {
            self.command(stream, 6, &target.id.to_le_bytes(), &mut selection)?;
        }
        let selected = loop {
            let snapshot = self.snapshot(stream, &mut selection)?;
            if self.refresh_doors(
                stream,
                &mut selection,
                self.route_position.unwrap_or(snapshot.own.position),
                &mut record,
            )? {
                candidate.check_preview_doors(
                    self.navigator.as_ref(),
                    self.route_position.unwrap_or(snapshot.own.position),
                );
            }
            let current = current_target(&snapshot, target.id)?;
            if direct
                && (snapshot.target_id != 0
                    || current.kind != 2
                    || current.attackable
                    || distance_squared(snapshot.own.position, current.position) > radius_squared)
            {
                // После потери условий нужна обычная проверка выделения.
                selection = Evidence::Idle;
            }
            if let Some((revision, correlation)) = selection.confirmed_dialog(&snapshot) {
                candidate.confirm(&world, &snapshot)?;
                if candidate.actor.kind != 2 || candidate.actor.attackable {
                    return Err("ERR-IG-022: изменился тип цели диалога".into());
                }
                self.interaction_target = Some(target.id);
                self.steering
                    .dialogs
                    .push(selection_started.elapsed().as_micros() as u64);
                record(&format!(
                    "event=npc_interaction_confirmed id={} revision={revision} correlation={correlation}",
                    target.id
                ))?;
                if direct {
                    break snapshot;
                }
                return Ok(target.id);
            }
            if snapshot.target_id == target.id {
                candidate.confirm(&world, &snapshot)?;
                record(&format!("event=target_confirmed id={}", target.id))?;
                break snapshot;
            }
            // Рядом с NPC запрос выбора может не дать ни выделения, ни диалога.
            // Такой снимок допускает только проверку близости, без новой команды.
            if self.navigator.is_some()
                && visited.is_none()
                && snapshot.target_id == 0
                && current.kind == 2
                && selection_started.elapsed() >= DIALOG_WAIT
                && distance_squared(snapshot.own.position, current.position) <= radius_squared
                && self.clear_to_target(snapshot.own.position, current.position)?
            {
                candidate.confirm(&world, &snapshot)?;
                break snapshot;
            }
            thread::sleep(POLL_INTERVAL);
        };
        let target = candidate.actor;
        let origin = self.route_position.unwrap_or(selected.own.position);
        let source = if visited.is_some() {
            WalkMode::Route
        } else {
            WalkMode::Single
        };
        if candidate.preview.is_none() {
            self.update_actors(&selected, target.id);
        }
        if self.probe_before_walk(
            stream,
            origin,
            &mut candidate,
            selected.target_id,
            &mut record,
        )? {
            self.interaction_target = Some(target.id);
            return Ok(target.id);
        }
        if self.dialog_only() {
            if target.kind != 2 || target.attackable || selected.target_id != target.id {
                return Err("ERR-IG-022: не подтверждён выбор мирного NPC".into());
            }
            if candidate
                .preview
                .as_ref()
                .is_none_or(|path| !path.is_empty())
            {
                self.navigate(stream, origin, candidate, radius, source, &mut record)?;
            }
            if !self.counter_dialog(stream, target.id, radius, source, &mut record)? {
                return Err("ERR-IG-035: NPC за препятствием не подтвердил диалог".into());
            }
            self.interaction_target = Some(target.id);
            return Ok(target.id);
        }
        let destination = target.position;
        let squared = distance_squared(origin, destination);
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

        self.navigate(stream, origin, candidate, radius, source, &mut record)
            .map_err(String::from)
    }

    pub(super) fn dialog_only(&self) -> bool {
        self.navigator
            .as_ref()
            .is_some_and(|nav| nav.dialog_goal().is_some())
    }

    pub(super) fn counter_dialog(
        &mut self,
        stream: &mut (impl Read + Write),
        id: u32,
        radius: u32,
        source: WalkMode,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<bool, NavFailure> {
        if self.try_dialog(stream, id, radius, None, record)? {
            return Ok(true);
        }
        self.deadline = Instant::now() + ACTION_TIMEOUT;
        let world = self.snapshot(stream, &mut Evidence::Idle)?;
        let Ok(actor) = current_target(&world, id) else {
            return Ok(false);
        };
        let from = self.route_position.unwrap_or(world.own.position);
        self.update_actors(&world, id);
        self.refresh_doors(stream, &mut Evidence::Idle, from, record)?;
        let nav = self.navigator.as_mut().unwrap();
        if actor.kind != 2
            || actor.attackable
            || world.target_id != id
            || !nav.can_request_dialog(from, actor.position)?
        {
            return Ok(false);
        }
        let Route::Found(points) = nav.dialog_approach(from, actor.position, true)? else {
            return Ok(false);
        };
        record(&format!(
            "event=npc_dialog_retry target_id={id} origin={from:?} stand={:?}",
            points.last().unwrap_or(&from)
        ))?;
        let candidate = Candidate {
            actor,
            preview: Some(points),
        };
        self.navigate(stream, from, candidate, radius, source, record)?;
        self.try_dialog(stream, id, radius, None, record)
            .map_err(Into::into)
    }

    pub(super) fn city_dialog(
        &mut self,
        stream: &mut (impl Read + Write),
        target: ActorSummary,
        radius: u32,
        started: Instant,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<bool, NavFailure> {
        let mut motion = DialogMotion {
            anchor: target.position,
            pending: None,
        };
        let id = target.id;
        let opened = self.dialog_attempt(stream, id, radius, None, Some(&mut motion), record)?;
        let Some(mut pending) = motion.pending else {
            return Ok(opened);
        };

        let city = self.city.as_mut().unwrap();
        city.moved_npcs.insert(id);
        city.dialog_deadline = Some(started + super::NAVIGATION_TIMEOUT);
        // Ограничение относится только к одной коррекции в текущей попытке.
        let result = self.correct_dialog_range(stream, id, radius, &mut pending, record);
        self.city.as_mut().unwrap().dialog_deadline = None;
        result
    }

    fn correct_dialog_range(
        &mut self,
        stream: &mut (impl Read + Write),
        id: u32,
        radius: u32,
        pending: &mut Evidence,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<bool, NavFailure> {
        self.deadline = Instant::now() + ACTION_TIMEOUT;
        let world = self.snapshot(stream, pending)?;
        let npc = current_target(&world, id).map_err(|_| NavFailure::Lost)?;
        let from = self.route_position.unwrap_or(world.own.position);
        let bounds = self.city.as_ref().unwrap().bounds();
        if npc.kind != 2
            || npc.attackable
            || world.target_id != id
            || !bounds.contains(npc.position)
            || !bounds.contains(from)
        {
            return Err(NavFailure::Lost);
        }
        if let Some((revision, correlation)) = pending.confirmed_dialog(&world) {
            record(&format!("event=npc_dialog_confirmed target_id={id} revision={revision} correlation={correlation} phase=before_reapproach"))?;
            return Ok(true);
        }
        if matches!(
            pending,
            Evidence::Dialog {
                opened: Some(_),
                ..
            } | Evidence::Dialog {
                linked: Some(_),
                ..
            }
        ) || distance_squared(from, npc.position) > super::NPC_NEIGHBORHOOD
        {
            return Err(NavFailure::Lost);
        }
        self.update_actors(&world, id);
        self.refresh_doors(stream, &mut Evidence::Idle, from, record)?;
        if distance_squared(from, npc.position) > u128::from(radius).pow(2) {
            record(&format!(
                "event=npc_dialog_reapproach target_id={id} origin={from:?} npc={:?}",
                npc.position
            ))?;
            self.navigate(
                stream,
                from,
                Candidate {
                    actor: npc,
                    preview: None,
                },
                radius,
                WalkMode::Route,
                record,
            )?;
        }
        self.try_dialog(stream, id, radius, None, record)
            .map_err(Into::into)
    }

    pub(super) fn try_dialog(
        &mut self,
        stream: &mut (impl Read + Write),
        id: u32,
        radius: u32,
        contact_target: Option<Position>,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<bool, String> {
        self.dialog_attempt(stream, id, radius, contact_target, None, record)
    }

    fn dialog_attempt(
        &mut self,
        stream: &mut (impl Read + Write),
        id: u32,
        radius: u32,
        contact_target: Option<Position>,
        mut motion: Option<&mut DialogMotion>,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<bool, String> {
        // В 0.2.73 ответ на один Action приходил с задержкой до 8,75 с.
        // Увеличиваем только предел финального ожидания, без повторного Action.
        let dialog_wait = if self.city.is_some() && contact_target.is_none() {
            Duration::from_millis(9500)
        } else {
            DIALOG_WAIT
        };
        let mut delayed = false;
        let mut moved_logged = false;
        if contact_target.is_none() {
            self.deadline = Instant::now() + dialog_wait + POLL_INTERVAL * 2;
        }
        let mut position = self.route_position.unwrap_or(self.snapshot_position);
        let mut previous = self.snapshot_position;
        let mut world = self.snapshot(stream, &mut Evidence::Idle)?;
        let prior_selection = world.target_id;
        let mut evidence = Evidence::Idle;
        let mut phase = DialogPhase::Ready;
        let mut rechecked = false;
        let mut started = Instant::now();
        loop {
            let selecting = matches!(phase, DialogPhase::Selecting);
            let requested = !matches!(phase, DialogPhase::Ready);
            if self.city.is_some()
                && requested
                && !rechecked
                && contact_target.is_none()
                && !world.actors.iter().any(|a| a.id == id)
                && (world.target_id == 0 || world.target_id == id)
                && started.elapsed() + POLL_INTERVAL < dialog_wait
            {
                rechecked = true;
                let revision = world.revision;
                thread::sleep(POLL_INTERVAL);
                world = self.snapshot(stream, &mut evidence)?;
                record(&format!(
                    "event=npc_dialog_recheck target_id={id} before={revision} after={} visible={}",
                    world.revision,
                    current_target(&world, id).is_ok()
                ))?;
                if started.elapsed() >= dialog_wait {
                    return Err(city::TARGET_LOST.into());
                }
            }
            let npc = match current_target(&world, id) {
                Err(_) if self.city.is_some() => {
                    record(&format!(
                        "event=npc_dialog_interrupted target_id={id} reason=unavailable"
                    ))?;
                    return Err(city::TARGET_LOST.into());
                }
                result => result?,
            };
            if self
                .city
                .as_ref()
                .is_some_and(|city| !city.bounds().contains(npc.position) || npc.kind != 2)
            {
                return Err(city::TARGET_LOST.into());
            }
            if self
                .city
                .as_ref()
                .is_some_and(|city| city.dialog_deadline.is_some())
                && (world.target_id != id || npc.attackable)
            {
                record(&format!(
                    "event=npc_dialog_interrupted target_id={id} reason=correction_target_changed"
                ))?;
                return Err(city::TARGET_LOST.into());
            }
            let previous_target = self.city.is_some()
                && !matches!(phase, DialogPhase::Waiting)
                && world.target_id == prior_selection;
            let other_target = world.target_id != 0 && world.target_id != id && !previous_target;
            if self.city.is_some() && other_target {
                record(&format!(
                    "event=npc_dialog_interrupted target_id={id} reason=other_target"
                ))?;
                return Err(city::TARGET_LOST.into());
            }
            if npc.kind != 2 || other_target {
                return Err("ERR-IG-022: цель изменилась во время взаимодействия".into());
            }
            if let Some((revision, correlation)) = evidence
                .confirmed_dialog(&world)
                .filter(|_| !npc.attackable)
            {
                self.steering
                    .dialogs
                    .push(started.elapsed().as_micros() as u64);
                let phase = if selecting { "selection" } else { "action" };
                record(&format!(
                    "event=npc_dialog_confirmed target_id={id} revision={revision} correlation={correlation} elapsed_us={} phase={phase}",
                    started.elapsed().as_micros()
                ))?;

                return Ok(true);
            }
            // Повтор старого снимка не заменяет свежий отчёт клиента.
            if world.own.position != previous {
                position = world.own.position;
                previous = position;
            }
            if let Some(expected) = contact_target {
                if npc.position != expected
                    || Some(position) != self.route_position
                    || world.target_id != id
                {
                    if self.city.is_some() {
                        return Err(city::TARGET_LOST.into());
                    }
                    return Err("ERR-IG-022: изменились условия подхода к NPC".into());
                }
            }
            if !requested || selecting {
                self.check_crossing(position, npc.position);
            }
            self.refresh_doors(stream, &mut evidence, position, record)?;
            if requested && matches!(evidence, Evidence::Idle) && self.city.is_some() {
                record(&format!(
                    "event=npc_dialog_interrupted target_id={id} reason=selection_changed"
                ))?;
                return Err(city::TARGET_LOST.into());
            }
            if self
                .navigator
                .as_ref()
                .is_some_and(|nav| !nav.clear_of_doors(position, npc.position))
            {
                // Для обычного подхода Ok(false) разрешает зачёт по близости.
                // После закрытия двери такой зачёт невозможен.
                return Err(DOOR_BLOCKED.into());
            }
            let dialog_only = self.dialog_only();
            let allowed = if dialog_only {
                self.update_actors(&world, id);
                world.target_id == id
                    && !npc.attackable
                    && self
                        .navigator
                        .as_mut()
                        .unwrap()
                        .can_request_dialog(position, npc.position)?
            } else {
                distance_squared(position, npc.position) <= u128::from(radius).pow(2)
                    && self.clear_to_target(position, npc.position)?
            };
            // Событие диалога может опередить снимок мира. Не затираем его
            // новой командой, пока снимок не дошёл до ревизии ответа.
            let pending_page = matches!(
                evidence,
                Evidence::Dialog { opened: Some(revision), .. }
                    | Evidence::Dialog { linked: Some((revision, _)), .. }
                    if revision > world.revision
            );
            let selected_now = !pending_page
                && selecting
                && matches!(
                    evidence,
                    Evidence::Dialog { before, .. } if world.target_id == id && world.revision > before
                );
            if let Some(tracking) = motion.as_mut() {
                if allowed {
                    tracking.anchor = npc.position;
                } else if !dialog_only
                    && !npc.attackable
                    && world.target_id == id
                    && npc.position != tracking.anchor
                    && distance_squared(position, npc.position) > u128::from(radius).pow(2)
                {
                    if !moved_logged {
                        let action = matches!(phase, DialogPhase::Waiting);
                        let stage = if selecting {
                            "selection"
                        } else if action {
                            "action"
                        } else {
                            "ready"
                        };
                        record(&format!("event=npc_moved_out_of_range target_id={id} previous={:?} current={:?} requested={action} phase={stage}", tracking.anchor, npc.position))?;
                        moved_logged = true;
                    }
                    // При подтверждённом выборе уже можно исправить дистанцию.
                    // После запроса диалога ждём страницу даже при уходе NPC.
                    if requested && !selected_now && started.elapsed() < dialog_wait {
                        thread::sleep(POLL_INTERVAL);
                        world = self.snapshot(stream, &mut evidence)?;
                        continue;
                    }
                    tracking.pending = Some(evidence);
                    return Ok(false);
                }
            }
            if !allowed {
                if self.city.is_some() {
                    let squared = distance_squared(position, npc.position);
                    let reason = if dialog_only {
                        "dialog_approach"
                    } else if squared > u128::from(radius).pow(2) {
                        "out_of_range"
                    } else {
                        "blocked"
                    };
                    record(&format!(
                        "event=npc_dialog_lost target_id={id} position={position:?} npc={:?} radius={radius} distance_squared={squared} requested={requested} dialog_only={dialog_only} reason={reason}",
                        npc.position
                    ))?;
                    return Err(city::TARGET_LOST.into());
                }
                return Err("ERR-IG-022: NPC вышел из зоны подхода или проход закрыт".into());
            }
            if requested
                && !delayed
                && !selected_now
                && started.elapsed() >= DIALOG_WAIT
                && dialog_wait > DIALOG_WAIT
            {
                record(&format!(
                    "event=npc_dialog_pending target_id={id} selected={} limit_ms={} selecting={selecting}",
                    world.target_id,
                    dialog_wait.as_millis()
                ))?;
                delayed = true;
            }
            if npc.attackable
                || requested && started.elapsed() >= dialog_wait
                || world.target_id == 0 && !requested && self.city.is_none()
            {
                if contact_target.is_some() {
                    self.update_actors(&world, id);
                    record(&format!("event=route_contact_unconfirmed target_id={id}"))?;
                    return Ok(false);
                }
                if dialog_only {
                    record(&format!(
                        "event=npc_dialog_unconfirmed target_id={id} position={position:?}"
                    ))?;
                    return Ok(false);
                }
                let reason = if npc.attackable {
                    "attackable"
                } else if !requested || selecting {
                    "no_selection"
                } else {
                    "no_dialog"
                };
                record(&format!(
                    "event=npc_proximity_confirmed target_id={id} reason={reason} distance_squared={} radius={radius}",
                    distance_squared(position, npc.position)
                ))?;
                return Ok(false);
            }
            // При пустом маршруте walk_to не выполнял выбор цели. Сам выбор
            // тоже может открыть диалог, поэтому сначала проверяем его ответ.
            if !requested || selected_now {
                // В радиусе разговора возможен прямой ответ NPC без события подхода.
                evidence = Evidence::Dialog {
                    target: id,
                    before: world.revision,
                    release_previous: !requested
                        && self.city.is_some()
                        && world.target_id != 0
                        && world.target_id != id,
                    approach: None,
                    opened: None,
                    linked: None,
                };
            }
            if !requested && self.city.is_some() && world.target_id != id {
                record(&format!(
                    "event=npc_selection_requested target_id={id} previous={} revision={}",
                    world.target_id, world.revision
                ))?;
                phase = DialogPhase::Selecting;
                started = Instant::now();
                self.command(stream, 6, &id.to_le_bytes(), &mut evidence)?;
            } else if !requested || selected_now {
                if selected_now {
                    record(&format!(
                        "event=npc_selection_confirmed target_id={id} revision={} elapsed_us={}",
                        world.revision,
                        started.elapsed().as_micros()
                    ))?;
                    delayed = false;
                    self.deadline = Instant::now() + dialog_wait + POLL_INTERVAL * 2;
                }
                let mut fields = id.to_le_bytes().to_vec();
                fields.extend(0u32.to_le_bytes());
                record(&format!(
                    "event=npc_dialog_requested target_id={id} selected={} limit_ms={}",
                    world.target_id,
                    dialog_wait.as_millis()
                ))?;
                started = Instant::now();
                phase = DialogPhase::Waiting;
                self.command(stream, 3, &fields, &mut evidence)?;
            } else {
                // Частые проверки нужны только в начале ожидания ответа NPC.
                thread::sleep(if started.elapsed() < Duration::from_millis(500) {
                    Duration::from_millis(25)
                } else {
                    POLL_INTERVAL
                });
            }
            world = self.snapshot(stream, &mut evidence)?;
        }
    }

    pub(super) fn update_actors(&mut self, snapshot: &WorldSnapshot, target_id: u32) {
        if let Some(navigator) = &mut self.navigator {
            navigator.update_actors(obstacles(snapshot, target_id));
        }
    }

    pub(super) fn clear_to_target(&mut self, from: Position, to: Position) -> Result<bool, String> {
        match self.navigator.as_mut() {
            Some(navigator) => navigator.clear_to_target(from, to),
            None => Ok(true),
        }
    }
}
