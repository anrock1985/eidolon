//! Перебор районов с одной позиции. Промежуточный выход не засчитывает район.
use super::*;

const SLICE: Duration = Duration::from_millis(500);
const SLOW: Duration = Duration::from_secs(2);

// Ограничение относится ко всему обходу и не сбрасывается при выборе NPC.
#[derive(Default)]
pub(super) struct Relocations {
    anchors: std::collections::VecDeque<Position>,
    origins: Vec<Position>,
    last_progress: usize,
    last_visits: usize,
    without_progress: usize,
    branch: Option<(Position, Position, Position)>,
    last_advance: Option<(Position, Position)>,
    credited: HashSet<Position>,
    maneuvers: usize,
    paired: usize,
}

impl Relocations {
    pub(super) fn observe(&mut self, position: Position) {
        if self
            .anchors
            .back()
            .is_some_and(|&last| distance_squared(last, position) < 192 * 192)
        {
            return;
        }
        if self.anchors.len() == 32 {
            self.anchors.pop_front();
        }
        self.anchors.push_back(position);
    }

    pub(super) fn clear_anchors(&mut self) {
        self.anchors.clear();
        self.branch = None;
        self.last_advance = None;
    }

    // Учитываем только подтверждённое сближение с одной и той же целью.
    // Уменьшаем счётчик один раз на район после двух последовательных шагов.
    pub(super) fn finish_step(
        &mut self,
        from: Position,
        actual: Position,
        goal: Position,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        let before = distance_squared(from, goal).isqrt();
        let after = distance_squared(actual, goal).isqrt();
        let advanced = after + 128 <= before;
        let consecutive = self.last_advance == Some((goal, from));
        let credit = advanced && consecutive && self.credited.insert(goal);
        if credit {
            self.without_progress = self.without_progress.saturating_sub(1);
        }
        self.last_advance = advanced.then_some((goal, actual));
        record(&format!("event=city_relocation_result goal={goal:?} actual={actual:?} before={before} after={after} advanced={advanced} credit={credit} without_progress={}", self.without_progress))
    }

    pub(super) fn stats(&self) -> String {
        format!(
            "event=city_maneuver_stats steps={} maneuvers={} paired={} progress_credits={}",
            self.origins.len(),
            self.maneuvers,
            self.paired,
            self.credited.len()
        )
    }

    pub(super) fn choose(
        &mut self,
        from: Position,
        survey: &Survey,
        local: &Planning,
        nav: &mut Navigator,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Option<(Position, Position)>, String> {
        let progress = survey.passing_sectors + survey.direct_sectors;
        if progress > self.last_progress || survey.visited.len() > self.last_visits {
            self.last_progress = progress;
            self.last_visits = survey.visited.len();
            self.without_progress = 0;
            self.branch = None;
            self.last_advance = None;
        }
        let branch = self
            .branch
            .take()
            .filter(|&(point, _, _)| distance_squared(point, from) <= 64 * 64);
        let reason = if self.origins.len() >= 12 {
            Some("relocation_limit")
        } else if self.without_progress >= 3 && branch.is_none() {
            Some("no_coverage_gain")
        } else if self
            .origins
            .iter()
            .any(|&old| distance_squared(old, from) < 192 * 192)
        {
            Some("repeated_origin")
        } else {
            None
        };
        if let Some(reason) = reason {
            record(&format!(
                "event=city_queue_stopped reason={reason} origin={from:?}"
            ))?;
            return Ok(None);
        }

        let started = Instant::now();
        let goals = Self::rank_goals(survey, from);
        let mut excluded = local.departures.clone();
        excluded.extend_from_slice(&self.origins);
        let mut probes = Probes::default();
        // План развилки не заменяет проверку с фактической позиции.
        let mut choice = None;
        if let Some((_, goal, exit)) = branch {
            if goals.contains(&goal) {
                choice = probes
                    .forward(from, &[goal], &excluded, nav, record)?
                    .filter(|&(_, step)| distance_squared(exit, step) <= 96 * 96);
            }
        }
        let paired = choice.is_some();
        if !paired && self.without_progress >= 3 {
            record(&format!(
                "event=city_queue_stopped reason=no_coverage_gain origin={from:?}"
            ))?;
            return Ok(None);
        }
        if !paired {
            choice = probes.forward(from, &goals, &excluded, nav, record)?;
        }
        let mut kind = "forward";
        let mut stop_reason = "no_safe_relocation";
        if choice.is_none() && !goals.is_empty() {
            kind = "junction";
            let mut avoided = excluded.clone();
            avoided.push(from);
            for back in self.junctions(from, survey.bounds, nav)? {
                if started.elapsed() >= SLICE {
                    stop_reason = "junction_budget";
                    record(&format!("event=city_junction_rejected origin={from:?} point={back:?} reason=planning_budget"))?;
                    break;
                }
                if let Some(reason) = nav.street_rejection(from, back)? {
                    record(&format!("event=city_junction_rejected origin={from:?} point={back:?} reason={reason}"))?;
                    continue;
                }
                if let Some((goal, exit)) = probes.forward(back, &goals, &avoided, nav, record)? {
                    record(&format!("event=city_junction origin={from:?} point={back:?} exit={exit:?} goal={goal:?}"))?;
                    choice = Some((goal, back));
                    self.branch = Some((back, goal, exit));
                    break;
                }
                record(&format!(
                    "event=city_junction_rejected origin={from:?} point={back:?} reason=no_exit"
                ))?;
            }
        }
        record(&format!("event=city_relocation_stats origin={from:?} goals={} checks={} cache_hits={} elapsed_us={}", goals.len(), probes.checks, probes.hits, started.elapsed().as_micros()))?;
        if let Some((goal, step)) = choice {
            self.origins.push(from);
            if paired {
                self.paired += 1;
            } else {
                self.maneuvers += 1;
                self.without_progress += 1;
            }
            record(&format!(
                "event=city_relocation origin={from:?} goal={goal:?} step={step:?} attempt={} without_progress={} reached={progress} kind={kind} maneuver={} paired={paired}",
                self.origins.len(), self.without_progress, self.maneuvers
            ))?;
        } else {
            record(&format!(
                "event=city_queue_stopped reason={stop_reason} origin={from:?} checked={}",
                goals.len()
            ))?;
        }
        Ok(choice)
    }

    fn rank_goals(survey: &Survey, from: Position) -> Vec<Position> {
        // Ранжируем группы незакрытых точек без запуска поиска для каждой.
        // Близкие по XY этажи не должны повышать ценность друг друга.
        let points: Vec<_> = survey
            .sectors
            .iter()
            .chain(&survey.postponed)
            .chain(survey.coverage.estimates())
            .copied()
            .collect();
        let pending: Vec<_> = survey
            .npc_positions
            .iter()
            .filter(|(id, _)| {
                !survey.visited.contains(*id)
                    && !survey.inaccessible.contains_key(*id)
                    && !survey.attempts.contains_key(*id)
            })
            .map(|(_, &position)| position)
            .collect();
        let mut ranked = Vec::new();
        for &goal in &points {
            let distance = distance_squared(from, goal).isqrt();
            if distance < 384 || !survey.bounds.contains(goal) {
                continue;
            }
            let gain: u128 = points
                .iter()
                .filter(|&&other| {
                    goal[2].abs_diff(other[2]) <= 96 && distance_squared(goal, other) <= 1024 * 1024
                })
                .map(|point| {
                    if survey.evaluated.contains(point) {
                        1
                    } else {
                        2
                    }
                })
                .sum();
            let elevation = u128::from(goal[2].abs_diff(from[2]));
            // Последняя позиция NPC влияет только на приоритет района.
            let nearby = pending
                .iter()
                .filter(|&&npc| {
                    npc[2].abs_diff(goal[2]) <= 96 && distance_squared(npc, goal) <= 1024 * 1024
                })
                .count()
                .min(4);
            let gain = gain + 4 * nearby as u128;
            ranked.push(((distance + 512 + elevation * 4) * 1024 / gain, goal));
        }
        ranked.sort_unstable();
        let mut goals = Vec::new();
        for (_, goal) in ranked {
            if goals
                .iter()
                .all(|&old| distance_squared(goal, old) >= 768 * 768)
            {
                goals.push(goal);
                if goals.len() == 8 {
                    break;
                }
            }
        }
        goals
    }

    fn junctions(
        &self,
        from: Position,
        bounds: CityBounds,
        nav: &mut Navigator,
    ) -> Result<Vec<Position>, String> {
        // Старый след даёт кандидата, но не разрешение движения.
        // Проверяем обратный путь и наличие другого выхода на текущем снимке.
        let mut junctions: Vec<_> = self
            .anchors
            .iter()
            .rev()
            .filter(|&&back| {
                (192 * 192..=1024 * 1024).contains(&distance_squared(from, back))
                    && from[2].abs_diff(back[2]) <= 64
                    && bounds.contains(back)
                    && self
                        .origins
                        .iter()
                        .all(|&old| distance_squared(old, back) >= 192 * 192)
            })
            .copied()
            .take(6)
            .collect();
        // Фактическая остановка может быть у края площадки. Проверяем
        // также соседние центры, не ослабляя критерии открытого места.
        let mut nearby = nav.street_options(from, &self.origins)?;
        nearby.sort_unstable_by_key(|&(_, p)| distance_squared(from, p));
        let alternatives: Vec<_> = nearby
            .into_iter()
            .map(|(_, p)| p)
            .filter(|&p| {
                junctions
                    .iter()
                    .any(|&old| distance_squared(old, p) < 192 * 192)
            })
            .collect();
        junctions.extend(alternatives);
        Ok(junctions)
    }
}

#[derive(Default)]
struct Probes {
    checks: usize,
    hits: usize,
}

impl Probes {
    fn forward(
        &mut self,
        from: Position,
        goals: &[Position],
        excluded: &[Position],
        nav: &mut Navigator,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Option<(Position, Position)>, String> {
        // Результат проверки отрезка действителен только для одного начала
        // и одного снимка препятствий. Между решениями его не переносим.
        let mut options = nav.street_options(from, excluded)?;
        let mut rejected = HashMap::new();
        for &goal in goals {
            let distance = distance_squared(from, goal).isqrt();
            options
                .sort_unstable_by_key(|&(cost, p)| (distance_squared(p, goal).isqrt() + cost, p));
            let mut reasons = std::collections::BTreeMap::new();
            for &(_, point) in &options {
                if distance_squared(point, goal).isqrt() + 128 > distance {
                    *reasons.entry("insufficient_gain").or_insert(0) += 1;
                    continue;
                }
                let reason = if let Some(&known) = rejected.get(&point) {
                    self.hits += 1;
                    known
                } else {
                    self.checks += 1;
                    let Some(reason) = nav.street_rejection(from, point)? else {
                        return Ok(Some((goal, point)));
                    };
                    rejected.insert(point, reason);
                    reason
                };
                *reasons.entry(reason).or_insert(0) += 1;
            }
            let reason = if options.is_empty() {
                "no_floor_or_excluded"
            } else {
                "no_valid_step"
            };
            record(&format!("event=city_relocation_rejected origin={from:?} goal={goal:?} reason={reason} candidates={} counts={reasons:?}", options.len()))?;
        }
        Ok(None)
    }
}

#[derive(Default)]
pub(super) struct Planning {
    origin: Option<Position>,
    started: Option<Instant>,
    failures: usize,
    failed_search_us: u128,
    reported: bool,
    departures: Vec<Position>,
    passing_sectors: usize,
    departure_base: usize,
    doors: Option<u32>,
    actors: Vec<Position>,
    rejected: HashSet<Position>,
    speculative: HashMap<(Position, bool), Position>,
    alternatives: HashSet<Position>,
    checked_start: bool,
    checked_exit: bool,
    bottlenecks: Vec<Position>,
    repeated: Option<Position>,
    checked_detour: bool,
}

impl Planning {
    pub(super) fn pause_reason(&self, from: Position) -> &'static str {
        if self.departures.len() - self.departure_base >= 6 {
            "departure_limit"
        } else if self
            .departures
            .iter()
            .any(|&old| distance_squared(old, from) < 192 * 192)
        {
            "recent_departure"
        } else {
            "no_local_exit"
        }
    }
    fn obstacles(world: &WorldSnapshot) -> Vec<Position> {
        let mut actors: Vec<_> = super::super::obstacles(world, 0).collect();
        actors.sort_unstable();
        actors.dedup();
        actors
    }

    pub(super) fn obstacles_changed(&self, world: &WorldSnapshot) -> bool {
        self.actors != Self::obstacles(world)
    }

    pub(super) fn observe(&mut self, from: Position, world: &WorldSnapshot, now: Instant) {
        let actors = Self::obstacles(world);
        if self.origin != Some(from) || self.doors != world.doors_revision || self.actors != actors
        {
            self.rejected.clear();
            self.speculative.clear();
            self.alternatives.clear();
            self.bottlenecks.clear();
            self.repeated = None;
            self.checked_exit = false;
            self.checked_detour = false;
            self.actors = actors;
            self.doors = world.doors_revision;
        }
        if self.origin != Some(from) {
            self.origin = Some(from);
            self.failures = 0;
            self.failed_search_us = 0;
            self.reported = false;
            self.checked_start = false;
            self.started = Some(now);
        }
    }

    pub(super) fn note_bottleneck(&mut self, point: Position) {
        // Начало пути одинаково. Смещение выборки вдоль стены в пределах
        // одной клетки допустимо, смена слоя или направления — нет.
        if self
            .bottlenecks
            .iter()
            .any(|&old| old[2] == point[2] && distance_squared(old, point) <= 16 * 16)
        {
            self.repeated = Some(point);
        } else {
            self.bottlenecks.push(point);
        }
    }

    pub(super) fn exhausted(&self) -> bool {
        self.started.is_some_and(|start| start.elapsed() >= SLOW)
    }

    pub(super) fn exhausted_at(&self, position: Position) -> bool {
        self.origin == Some(position) && self.exhausted()
    }

    pub(super) fn toward_bottleneck(&self, goal: Position) -> bool {
        let (Some(from), Some(narrow)) = (self.origin, self.repeated) else {
            return false;
        };
        // Учитываем только тот же горизонтальный сектор (±45°).
        // Другая сторона улицы и проверенные короткие пути остаются доступны.
        let delta = |p: Position, axis: usize| i128::from(p[axis]) - i128::from(from[axis]);
        let (x, y) = (delta(narrow, 0), delta(narrow, 1));
        let (dx, dy) = (delta(goal, 0), delta(goal, 1));
        let forward = x * dx + y * dy;
        forward > x * x + y * y && forward >= (x * dy - y * dx).abs()
    }

    pub(super) fn reject(&mut self, point: Position, search_us: u128) {
        self.failures += 1;
        self.failed_search_us += search_us;
        self.rejected.insert(point);
    }

    pub(super) fn filter(&self, choices: &mut Vec<Position>) {
        choices.retain(|p| !self.rejected.contains(p));
    }

    pub(super) fn allow_search(
        &mut self,
        primary: Position,
        chosen: Position,
        retry: bool,
        known: bool,
    ) -> bool {
        // Оценка площадок сама могла израсходовать остаток бюджета.
        if self.exhausted() {
            return false;
        }
        if known {
            return true;
        }
        if self.toward_bottleneck(chosen) {
            return false;
        }
        let Some(&first) = self.speculative.get(&(primary, retry)) else {
            self.speculative.insert((primary, retry), chosen);
            return true;
        };
        // На втором проходе разрешаем один отдельный подход из другой
        // части квадрата даже при исчерпанной предварительной разведке.
        !(self.slow() || self.failed_search_us >= SLICE.as_micros())
            || (retry
                && super::super::trail::xy(first, chosen) >= 320 * 320
                && self.alternatives.insert(primary))
    }

    pub(super) fn slow(&self) -> bool {
        self.failures >= 3 || self.exhausted()
    }

    pub(super) fn check(
        &mut self,
        from: Position,
        goal: Position,
        survey: &Survey,
        nav: &mut Navigator,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Option<(Position, Option<Passage>)>, String> {
        let elapsed = self.started.unwrap().elapsed();
        // Зачёт района по пути подтверждает прогресс. Память недавних
        // позиций сохраняем, чтобы новый лимит не разрешал петлю.
        if survey.passing_sectors > self.passing_sectors {
            self.passing_sectors = survey.passing_sectors;
            self.departure_base = self.departures.len();
        }
        let departures = self.departures.len() - self.departure_base;
        if elapsed >= SLOW && !self.reported {
            self.reported = true;
            println!("Gludin — поиск пути из {from:?} занял больше двух секунд. Проверяю другие подходы.");
            record(&format!(
                "event=city_planning_slow origin={from:?} rejected={} elapsed_ms={} failed_search_us={} budget_ms={} repeated={:?} departures={} remaining={} action=check_exit",
                self.failures,
                elapsed.as_millis(),
                self.failed_search_us,
                SLOW.as_millis(),
                self.repeated,
                departures,
                survey.sectors.len() + 1
            ))?;
        }
        let exhausted = elapsed >= SLOW;
        if departures >= 6
            || self
                .departures
                .iter()
                .any(|&old| distance_squared(old, from) < 192 * 192)
        {
            return Ok(None);
        }
        // Учитываем время самого поиска отдельно от ожидания снимков и движения.
        let seek_exit = self.repeated.is_some()
            || self.slow()
            || self.failed_search_us >= SLICE.as_micros()
            || (self.failures >= 2 && elapsed >= SLICE * 2);
        if !self.checked_start {
            self.checked_start = true;
            if let Some(exit) = nav.street_exit(from)? {
                self.departures.push(from);
                return Ok(Some((exit.end, Some(exit))));
            }
            if !seek_exit && nav.open_departure(from)? {
                return Ok(None);
            }
        } else if !seek_exit {
            return Ok(None);
        }
        let detour = self.repeated.is_some() || exhausted;
        if self.checked_exit && (!detour || self.checked_detour) {
            return Ok(None);
        }
        self.checked_exit = seek_exit;
        self.checked_detour = detour;
        let tight = !nav.open_departure(from)?;
        if let Some(point) = self.repeated {
            record(&format!(
                "event=city_shared_bottleneck origin={from:?} point={point:?} rejected={}",
                self.failures
            ))?;
        }
        let step = nav.street_step(from, goal, &self.departures)?;
        if let Some(point) = step.filter(|&p| {
            detour || tight || distance_squared(p, goal) < distance_squared(from, goal)
        }) {
            record(&format!(
                "event=city_departure_selected tight={tight} rejected={} elapsed_ms={}",
                self.failures,
                elapsed.as_millis()
            ))?;
            self.departures.push(from);
            return Ok(Some((point, None)));
        }
        if seek_exit {
            if tight || detour {
                if let Some(back) = survey.retreat_point(from, nav)? {
                    if distance_squared(from, back) > u128::from(EXIT_RADIUS).pow(2)
                        && !self
                            .departures
                            .iter()
                            .any(|&old| distance_squared(old, back) < 192 * 192)
                        && nav.can_walk(back, from)?
                        && (tight || nav.survey_path_safe(from, back, &[back], false, record)?)
                    {
                        self.departures.push(from);
                        record(&format!(
                            "event=city_departure_trace origin={from:?} point={back:?}"
                        ))?;
                        return Ok(Some((back, None)));
                    }
                }
            }
            record(&format!(
                "event=city_departure_unavailable origin={from:?} rejected={} tight={tight}",
                self.failures
            ))?;
        }
        Ok(None)
    }
}

pub(super) fn depart(
    run: &mut ActionRun,
    stream: &mut (impl Read + Write),
    world: &WorldSnapshot,
    primary: ActorSummary,
    (point, exit): (Position, Option<Passage>),
    record: &mut impl FnMut(&str) -> Result<(), String>,
) -> Result<(), String> {
    let origin = run.route_position.unwrap_or(world.own.position);
    let kind = if exit.is_some() { "passage" } else { "street" };
    record(&format!(
        "event=city_departure origin={origin:?} point={point:?} kind={kind} sector={:?}",
        primary.position
    ))?;
    let candidate = Candidate {
        actor: ActorSummary {
            position: point,
            ..primary
        },
        preview: exit.is_none().then(|| vec![point]),
    };
    run.city.as_mut().unwrap().initial_exit = exit;
    let outcome = walk_to(run, stream, world, candidate, EXIT_RADIUS, record);
    run.city.as_mut().unwrap().initial_exit = None;
    match outcome {
        Ok(_) => record(&format!(
            "event=city_departure_finished position={:?}",
            run.route_position
        ))?,
        Err(NavFailure::Fatal(reason)) if reason == NPC_FOUND => {
            record("event=city_departure_interrupted reason=npc")?
        }
        Err(NavFailure::Fatal(reason))
            if reason == super::super::manual::PAUSED || reason == TELEPORTED =>
        {
            return Err(reason)
        }
        Err(mut error) => {
            if rollback::recover(run, stream, primary, "departure", &mut error, record)? {
                return Ok(());
            }
            if !matches!(
                error,
                NavFailure::Unreachable(_) | NavFailure::Exhausted(_) | NavFailure::SectorEscaped
            ) {
                return Err(error.into());
            }
        }
    }
    let survey = run.city.as_mut().unwrap();
    survey.interrupted = None;
    survey.sectors.push(primary.position);
    Ok(())
}

pub(super) fn refresh_due(start: Instant) -> bool {
    start.elapsed() >= SLICE
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene(from: Position) -> WorldSnapshot {
        let own = ActorSummary {
            id: 1,
            kind: 1,
            position: from,
            dead: false,
            attackable: false,
        };
        WorldSnapshot {
            run_dir: None,
            excluded: None,
            doors_revision: Some(1),
            generation: 1,
            revision: 1,
            own,
            own_name: String::new(),
            target_id: 0,
            actors: vec![own],
        }
    }

    #[test]
    fn repeated_narrow_section_limits_only_unverified_routes_in_that_direction() {
        let from = [-85178, 153394, -3167];
        let goal = [-85032, 151000, -3104];
        let mut world = scene(from);
        let mut plan = Planning::default();
        let now = Instant::now();
        plan.observe(from, &world, now);
        plan.note_bottleneck([-85038, 152862, -3152]);
        plan.note_bottleneck([-85038, 152862, -3104]);
        assert!(plan.repeated.is_none());
        plan.note_bottleneck([-85042, 152861, -3152]);
        assert!(!plan.allow_search(goal, goal, false, false));
        assert!(plan.allow_search(goal, [-85178, 153290, -3167], false, false));
        assert!(plan.allow_search(goal, goal, true, true));
        assert!(plan.allow_search(goal, [-85178, 154000, -3167], false, false));
        world.doors_revision = Some(2);
        plan.observe(from, &world, now);
        assert!(plan.allow_search(goal, goal, false, false));
        plan.started = Some(now - SLOW);
        assert!(!plan.allow_search([0; 3], [0; 3], true, false));
        plan.observe(goal, &world, now);
        assert!(!plan.exhausted());
    }

    #[test]
    fn returned_npc_needs_a_better_approach_and_uses_only_the_remaining_attempt() {
        let from = [-81375, 153641, -3178];
        let mut world = scene(from);
        let npc = ActorSummary {
            kind: 2,
            id: 2,
            position: [-80324, 150762, -3039],
            ..world.own
        };
        let mut survey = Survey::new(GLUDIN, vec![from]);
        survey.interrupted = Some(npc);
        survey.attempts.insert(npc.id, 1);
        survey.observe(&world);
        survey.note_lost_npc(npc, from);
        survey.interrupted = None;
        world.actors.push(npc);
        survey.observe(&world);
        let closer = [-80750, 151300, -3040];
        let mut visible = Survey::new(GLUDIN, vec![from]);
        visible.interrupted = Some(npc);
        visible.observe(&world);
        visible.note_lost_npc(npc, from);
        assert!(visible.lost_npcs.is_empty());
        assert!(!survey.closer_npc(&npc, from, 1));
        assert!(!survey.closer_npc(&ActorSummary { kind: 1, ..npc }, closer, 1));
        assert!(!survey.closer_npc(&npc, closer, 1));
        world.revision += 1;
        survey.observe(&world);
        assert!(survey.closer_npc(&npc, closer, 1));
        let mut nav = Navigator::new(String::new());
        assert_eq!(
            survey.next(&world, closer, &mut nav).unwrap().unwrap().id,
            npc.id
        );
        assert!(!survey.closer_npc(&npc, closer, 1));
        assert_eq!(survey.attempts[&npc.id], 2);
    }

    #[test]
    fn approach_credit_needs_two_observed_steps_and_cannot_repeat() {
        let mut moves = Relocations {
            without_progress: 3,
            ..Default::default()
        };
        let mut log = |_: &str| Ok(());
        let goal = [3000, 1000, 0];
        for i in 0..4 {
            let x = 500 + i * 256;
            moves
                .finish_step([x, 1000, 0], [x + 256, 1000, 0], goal, &mut log)
                .unwrap();
            assert_eq!(moves.without_progress, if i == 0 { 3 } else { 2 });
        }
        assert_eq!(moves.credited.len(), 1);
        moves.clear_anchors();
        assert!(moves.last_advance.is_none());
    }

    #[test]
    fn junction_exit_uses_the_same_maneuver_but_counts_towards_twelve() {
        let mut nav = super::super::super::tests::flat_navigation()
            .navigator
            .unwrap();
        let from = [1000, 1000, 0];
        let bounds = CityBounds {
            center: [1000, 1000],
            radius: 896,
        };
        nav.city_sectors(from, bounds).unwrap();
        let goal = [1750, 1000, 0];
        let survey = Survey::new(bounds, vec![goal]);
        let mut log = |_: &str| Ok(());
        let mut moves = Relocations {
            origins: vec![[300, 1000, 0]; 11],
            maneuvers: 11,
            without_progress: 3,
            ..Default::default()
        };
        let plan = Planning::default();
        moves.branch = Some((from, goal, [1000, 1400, 0]));
        assert!(moves
            .choose(from, &survey, &plan, &mut nav, &mut log)
            .unwrap()
            .is_none());
        let exit = nav
            .street_step(from, goal, &moves.origins)
            .unwrap()
            .unwrap();
        moves.branch = Some((from, goal, exit));
        assert_eq!(
            moves
                .choose(from, &survey, &plan, &mut nav, &mut log)
                .unwrap(),
            Some((goal, exit))
        );
        assert_eq!(
            (moves.maneuvers, moves.without_progress, moves.paired),
            (11, 3, 1)
        );
        moves.without_progress = 0;
        assert!(moves
            .choose(exit, &survey, &plan, &mut nav, &mut log)
            .unwrap()
            .is_none());
        assert_eq!(moves.origins.len(), 12);
    }

    #[test]
    fn refusal_cache_is_local_to_one_comparison() {
        let mut nav = super::super::super::tests::flat_navigation()
            .navigator
            .unwrap();
        let from = [1000, 1000, 0];
        let bounds = CityBounds {
            center: [1000, 1000],
            radius: 896,
        };
        nav.city_sectors(from, bounds).unwrap();
        let goal = [1750, 1000, 0];
        let excluded: Vec<_> = nav
            .street_options(from, &[])
            .unwrap()
            .into_iter()
            .map(|(_, p)| p)
            .collect();
        let mut probes = Probes::default();
        let mut events = Vec::new();
        assert!(probes
            .forward(from, &[goal], &excluded, &mut nav, &mut |line| {
                events.push(line.to_owned());
                Ok(())
            })
            .unwrap()
            .is_none());
        assert!(events[0].contains("no_floor_or_excluded"));
        nav.update_actors(excluded.iter().copied());
        assert!(probes
            .forward(from, &[goal, [1700, 1100, 0]], &[], &mut nav, &mut |_| Ok(
                ()
            ))
            .unwrap()
            .is_none());
        assert!(probes.hits > 0);
        nav.update_actors(std::iter::empty());
        assert!(probes
            .forward(from, &[goal], &[], &mut nav, &mut |_| Ok(()))
            .unwrap()
            .is_some());
    }

    #[test]
    fn unvisited_npc_prioritizes_its_district_until_visited() {
        let mut nav = super::super::super::tests::flat_navigation()
            .navigator
            .unwrap();
        let from = [1000, 1000, 0];
        let bounds = CityBounds {
            center: [1000, 1000],
            radius: 896,
        };
        nav.city_sectors(from, bounds).unwrap();
        let west = [400, 1000, 0];
        let east = [1750, 1000, 0];
        let mut survey = Survey::new(bounds, vec![west, east]);
        survey.npc_positions.insert(5, east);
        for expected in [east, west] {
            let (goal, _) = Relocations::default()
                .choose(from, &survey, &Planning::default(), &mut nav, &mut |_| {
                    Ok(())
                })
                .unwrap()
                .unwrap();
            assert_eq!(goal, expected);
            survey.visited.insert(5);
        }
    }

    #[test]
    #[ignore = "Нужна локальная геодата Gludin"]
    fn gludin_097_leaves_the_northern_block_in_attempt_42() {
        let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        let from = [-81285, 149069, -3123];
        nav.city_sectors(from, GLUDIN).unwrap();
        let survey = Survey::new(
            GLUDIN,
            vec![
                [-81304, 154264, -3168],
                [-81304, 154168, -3168],
                [-83704, 154200, -3168],
                [-81880, 150344, -3112],
                [-80808, 154776, -3168],
            ],
        );
        let plan = Planning {
            departures: vec![
                [-81913, 149011, -3123],
                [-82161, 149013, -3123],
                [-81693, 148826, -3123],
                [-81454, 148917, -3123],
                [-81448, 149297, -3129],
                [-81198, 149303, -3129],
            ],
            ..Default::default()
        };
        let mut choices = Relocations::default();
        for &origin in &plan.departures {
            choices.observe(origin);
        }
        let mut events = Vec::new();
        let (_, step) = choices
            .choose(from, &survey, &plan, &mut nav, &mut |line| {
                events.push(line.to_owned());
                Ok(())
            })
            .unwrap()
            .unwrap_or_else(|| panic!("{events:?}"));
        assert!(events.iter().any(|line| line.contains("kind=junction")));
        assert!(events
            .iter()
            .any(|line| line.starts_with("event=city_relocation_rejected ")));
        assert!(GLUDIN.contains(step));
        assert!(nav.street_rejection(from, step).unwrap().is_none());
    }

    #[test]
    fn relocation_is_bounded_and_restores_postponed_points_only_after_movement() {
        let mut nav = super::super::super::tests::flat_navigation()
            .navigator
            .unwrap();
        let from = [1000, 1000, 0];
        let bounds = CityBounds {
            center: [1000, 1000],
            radius: 896,
        };
        nav.city_sectors(from, bounds).unwrap();
        let primary = [1750, 1000, 0];
        let postponed = [1600, 1200, 0];
        let mut survey = Survey::new(bounds, vec![primary]);
        survey.paused_at = Some(from);
        survey.postponed.push(postponed);
        let plan = Planning {
            departures: vec![[300, 1000, 0]; 6],
            ..Default::default()
        };
        assert_eq!(plan.pause_reason(from), "departure_limit");
        let mut relocation = Relocations::default();
        let mut log = |_: &str| Ok(());
        let (goal, step) = relocation
            .choose(from, &survey, &plan, &mut nav, &mut log)
            .unwrap()
            .unwrap();
        assert!(nav.can_walk(from, step).unwrap() && nav.can_walk(step, from).unwrap());
        assert!(distance_squared(step, goal) < distance_squared(from, goal));
        assert!(relocation
            .choose(from, &survey, &plan, &mut nav, &mut log)
            .unwrap()
            .is_none());
        assert_eq!(survey.postponed, [postponed]);
        assert!(!survey.retrying_sectors);
        let retry_goal = survey.postponed.contains(&goal);
        let active = survey.begin_relocation(goal).unwrap();
        survey.sectors.push(active.position);
        survey
            .resume_after_relocation(step, retry_goal, &mut log)
            .unwrap();
        assert_eq!(survey.sectors.len(), 2);
        assert!(survey.sectors.contains(&primary) && survey.sectors.contains(&postponed));
        assert!(survey.retrying_sectors && survey.paused_at.is_none());
        relocation.without_progress = 3;
        assert!(relocation
            .choose(step, &survey, &plan, &mut nav, &mut log)
            .unwrap()
            .is_none());
        survey.direct_sectors = 1;
        relocation
            .choose(step, &survey, &plan, &mut nav, &mut log)
            .unwrap();
        assert_eq!(relocation.last_progress, 1);
        assert!(relocation.without_progress <= 1);
    }

    #[test]
    #[ignore = "Нужна локальная геодата Gludin"]
    fn gludin_096_relocation_checks_the_six_final_stops() {
        let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        for from in [
            [-84028, 152883, -3178],
            [-83761, 149482, -3129],
            [-82321, 150343, -3129],
            [-83496, 153326, -3178],
            [-81292, 150044, -3129],
            [-81266, 152698, -3178],
        ] {
            let sectors = nav.city_sectors(from, GLUDIN).unwrap();
            let survey = Survey::new(GLUDIN, sectors);
            let mut relocation = Relocations::default();
            let (goal, step) = relocation
                .choose(from, &survey, &Planning::default(), &mut nav, &mut |_| {
                    Ok(())
                })
                .unwrap()
                .unwrap_or_else(|| panic!("Нет выхода из {from:?}"));
            assert!(GLUDIN.contains(step));
            assert!(nav.can_walk(from, step).unwrap() && nav.can_walk(step, from).unwrap());
            assert!(distance_squared(step, goal) < distance_squared(from, goal));
        }
    }

    #[test]
    fn gludin_095_paused_queue_keeps_both_passes_and_allows_actors() {
        let from = [-83121, 149735, -3129];
        let primary = [-82584, 154264, -3168];
        let mut world = scene(from);
        let mut nav = Navigator::new(String::new());
        for retry in [false, true] {
            let queue: Vec<_> = (0..98).map(|i| [-82000 + i, 151000, -3129]).collect();
            let mut survey = Survey::new(GLUDIN, queue.clone());
            survey.retrying_sectors = retry;
            survey.pause_queue(from, primary, &mut |_| Ok(())).unwrap();
            for _ in 0..2 {
                assert!(survey.next(&world, from, &mut nav).unwrap().is_none());
            }
            assert_eq!(survey.sectors.len(), 99);
            assert_eq!(survey.sectors[..98], queue);
            assert_eq!(survey.sectors[98], primary);
            assert_eq!(survey.retrying_sectors, retry);
            assert!(survey.postponed.is_empty());
            assert_eq!(survey.districts.report(&mut |_| Ok(())).unwrap(), 0);
            world.actors.push(ActorSummary {
                id: 2,
                kind: 2,
                ..world.own
            });
            assert_eq!(survey.next(&world, from, &mut nav).unwrap().unwrap().id, 2);
            world.actors.pop();
            assert_eq!(
                survey.next(&world, primary, &mut nav).unwrap().unwrap().id,
                0
            );
        }
    }

    #[test]
    fn gludin_095_queue_report_distinguishes_unchecked_from_deferred() {
        let from = [-83121, 149735, -3129];
        let primary = [-82584, 154264, -3168];
        let postponed = [-81000, 151000, -3129];
        let mut survey = Survey::new(GLUDIN, vec![]);
        survey.postponed.push(postponed);
        survey.evaluated.insert(postponed);
        survey.pause_queue(from, primary, &mut |_| Ok(())).unwrap();
        let mut events = Vec::new();
        let queued = survey
            .report_queue(&mut |line| {
                events.push(line.to_owned());
                Ok(())
            })
            .unwrap();
        assert_eq!(queued, 2);
        assert!(events[0].ends_with("state=unchecked"));
        assert!(events[1].ends_with("state=deferred"));
        assert!(events[2].contains("queued=2 unchecked=1 deferred=1"));
        assert_eq!(survey.districts.unavailable(), 0);
    }

    #[test]
    fn distant_retry_requires_one_sixth_and_at_least_320_units_of_progress() {
        let mut survey = Survey::new(GLUDIN, vec![]);
        let mut npc = scene([-82000, 151000, -3129]).own;
        npc.kind = 2;
        let mut lost = LostNpc::new([-84400, 151000, -3129], npc.position);
        lost.observe(1, true);
        lost.observe(2, true);
        survey.lost_npcs.insert(npc.id, lost);
        assert!(!survey.returned_closer(&npc, [-84001, 151000, -3129]));
        assert!(survey.returned_closer(&npc, [-84000, 151000, -3129]));
        survey.lost_npcs.get_mut(&npc.id).unwrap().lost_at[0] = -83000;
        assert!(!survey.returned_closer(&npc, [-82681, 151000, -3129]));
        assert!(survey.returned_closer(&npc, [-82680, 151000, -3129]));
    }

    #[test]
    fn gludin_095_empty_queue_and_brief_returns_do_not_spend_the_last_attempt() {
        let from = [-81478, 153710, -3178];
        let mut world = scene(from);
        let npc = ActorSummary {
            id: 270926152,
            kind: 2,
            position: [-79274, 150966, -3031],
            ..world.own
        };
        let mut survey = Survey::new(GLUDIN, Vec::new());
        survey.interrupted = Some(npc);
        survey.attempts.insert(npc.id, 1);
        survey.observe(&world);
        survey.note_lost_npc(npc, from);
        survey.interrupted = None;
        let mut nav = Navigator::new(String::new());
        let closer = [-80000, 151000, -3031];
        for revision in [2, 2, 3, 4, 5] {
            world.revision = revision;
            world.actors.truncate(1);
            if revision != 4 {
                world.actors.push(npc);
            }
            survey.observe(&world);
            let here = if revision == 3 {
                [-81118, 153522, -3178]
            } else {
                closer
            };
            assert!(survey.next(&world, here, &mut nav).unwrap().is_none());
            assert_eq!(survey.attempts[&npc.id], 1);
        }
        assert!(survey.closer_npc(&npc, npc.position, 1));
        world.revision = 6;
        survey.observe(&world);
        assert_eq!(
            survey.next(&world, closer, &mut nav).unwrap().unwrap().id,
            npc.id
        );
        assert_eq!(survey.attempts[&npc.id], 2);
    }

    #[test]
    #[ignore = "Нужна локальная геодата Gludin"]
    fn gludin_095_passing_progress_allows_another_safe_exit_without_repeating_it() {
        let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        let from = [-83121, 149735, -3129];
        let goal = [-82584, 154264, -3168];
        nav.city_sectors(from, GLUDIN).unwrap();
        let mut survey = Survey::new(GLUDIN, vec![goal]);
        let mut plan = Planning::default();
        plan.observe(from, &scene(from), Instant::now() - SLOW);
        plan.departures = (0..6).map(|i| [-82000 + i * 256, 151000, -3129]).collect();
        assert!(plan
            .check(from, goal, &survey, &mut nav, &mut |_| Ok(()))
            .unwrap()
            .is_none());
        survey.passing_sectors += 1;
        let (point, _) = plan
            .check(from, goal, &survey, &mut nav, &mut |_| Ok(()))
            .unwrap()
            .unwrap();
        assert!(nav.can_walk(from, point).unwrap() && nav.can_walk(point, from).unwrap());
        assert!(plan.exhausted_at(from));
        assert!(!plan.exhausted_at(point));
        survey.passing_sectors += 1;
        assert!(plan
            .check(from, goal, &survey, &mut nav, &mut |_| Ok(()))
            .unwrap()
            .is_none());
    }

    #[test]
    #[ignore = "Нужна локальная геодата Gludin"]
    fn gludin_094_checks_a_safe_exit_before_another_batch() {
        let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        let goal = [-79560, 149464, -3232];
        let survey = Survey::new(GLUDIN, vec![goal]);
        for from in [
            [-85178, 153394, -3167],
            [-85016, 153310, -3168],
            [-85131, 153426, -3168],
        ] {
            nav.city_sectors(from, GLUDIN).unwrap();
            let mut plan = Planning::default();
            plan.observe(from, &scene(from), Instant::now() - SLOW);
            let step = plan
                .check(from, goal, &survey, &mut nav, &mut |_| Ok(()))
                .unwrap();
            let (point, exit) = step.expect("Нужна промежуточная площадка");
            assert!(exit.is_none());
            assert!(nav.can_walk(from, point).unwrap() && nav.can_walk(point, from).unwrap());
            assert!(nav.open_departure(point).unwrap());
            assert!(plan
                .check(from, goal, &survey, &mut nav, &mut |_| Ok(()))
                .unwrap()
                .is_none());
            assert!(!plan.allow_search(goal, goal, true, false));
        }
    }

    #[test]
    fn spent_search_slice_limits_only_speculative_repeats() {
        let mut plan = Planning::default();
        let primary = [1000, 1000, 0];
        let other = [1100, 1000, 0];
        assert!(plan.allow_search(primary, primary, false, false));
        plan.reject(primary, SLICE.as_micros() - 1);
        assert!(plan.allow_search(primary, other, false, false));
        plan.reject(other, 1);
        assert!(!plan.allow_search(primary, other, false, false));
        assert!(plan.allow_search(primary, other, false, true));
        assert!(plan.allow_search(primary, other, true, false));
        assert!(plan.allow_search(other, other, false, false));
    }

    #[test]
    fn two_expensive_failures_allow_one_earlier_departure() {
        let mut nav = super::super::super::tests::flat_navigation()
            .navigator
            .unwrap();
        let from = [1000, 1000, 0];
        let goal = [1750, 1000, 0];
        nav.city_sectors(
            from,
            CityBounds {
                center: [1000, 1000],
                radius: 896,
            },
        )
        .unwrap();
        let survey = Survey::new(GLUDIN, vec![goal]);
        let mut plan = Planning {
            origin: Some(from),
            started: Some(Instant::now() - SLICE * 2),
            checked_start: true,
            ..Default::default()
        };
        plan.reject([1500, 1000, 0], 0);
        assert!(plan
            .check(from, goal, &survey, &mut nav, &mut |_| Ok(()))
            .unwrap()
            .is_none());
        plan.reject([1600, 1000, 0], 0);
        assert!(plan
            .check(from, goal, &survey, &mut nav, &mut |_| Ok(()))
            .unwrap()
            .is_some());
        assert!(plan
            .check(from, goal, &survey, &mut nav, &mut |_| Ok(()))
            .unwrap()
            .is_none());
    }
}
