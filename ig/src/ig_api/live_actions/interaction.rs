//! Общие правила выбора и подхода. Диалог и сопровождение вынесены по типу цели.
use super::{
    check_distance, city, current_target, obstacles, ActionRun, ActorSummary, Candidate, Evidence,
    WalkMode, WorldSnapshot, ACTION_TIMEOUT, DIALOG_WAIT, DIRECT_DISTANCE, MAPPED_DISTANCE,
    POLL_INTERVAL, TIMEOUT,
};
use crate::world::{distance_squared, Position};
use std::io::{Read, Write};
use std::thread;
use std::time::Instant;

pub(super) fn available(actor: &ActorSummary, own: u32) -> bool {
    actor.id != 0 && actor.id != own && !actor.dead && matches!(actor.kind, 1 | 2)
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
            if !available(&actor, world.own.id)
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
