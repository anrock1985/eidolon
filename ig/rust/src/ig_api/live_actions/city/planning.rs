//! Перебор районов с одной позиции. Промежуточный выход не засчитывает район.
use super::*;

const SLICE: Duration = Duration::from_millis(500);
const SLOW: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(super) struct Planning {
    origin: Option<Position>,
    started: Option<Instant>,
    failures: usize,
    reported: bool,
    departures: Vec<Position>,
    doors: Option<u32>,
    actors: Vec<Position>,
    rejected: HashSet<Position>,
    speculative: HashMap<(Position, bool), Position>,
    alternatives: HashSet<Position>,
    checked_start: bool,
}

impl Planning {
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
            self.actors = actors;
            self.doors = world.doors_revision;
        }
        if self.origin != Some(from) {
            self.origin = Some(from);
            self.failures = 0;
            self.reported = false;
            self.checked_start = false;
            self.started = Some(now);
        }
    }

    pub(super) fn reject(&mut self, point: Position) {
        self.failures += 1;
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
        // Без подтверждённого короткого пути полный поиск нужен хотя бы
        // один раз за проход. При одинаковом старте не перебираем вслепую
        // остальные точки этого же района после серии неудач.
        if known {
            return true;
        }
        let Some(&first) = self.speculative.get(&(primary, retry)) else {
            self.speculative.insert((primary, retry), chosen);
            return true;
        };
        // На втором проходе разрешаем один отдельный подход из другой
        // части квадрата даже при исчерпанной предварительной разведке.
        !self.slow()
            || (retry
                && super::super::trail::xy(first, chosen) >= 320 * 320
                && self.alternatives.insert(primary))
    }

    pub(super) fn slow(&self) -> bool {
        self.failures >= 3 || self.started.is_some_and(|start| start.elapsed() >= SLOW)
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
        if elapsed >= SLOW && !self.reported {
            self.reported = true;
            println!("Gludin — поиск пути из {from:?} занял больше двух секунд. Проверяю другие подходы.");
            record(&format!(
                "event=city_planning_slow origin={from:?} rejected={} elapsed_ms={}",
                self.failures,
                elapsed.as_millis()
            ))?;
        }
        if self.departures.len() >= 6
            || self
                .departures
                .iter()
                .any(|&old| distance_squared(old, from) < 192 * 192)
        {
            return Ok(None);
        }
        // Два дорогих отказа уже заняли несколько срезов. Ищем выход
        // раньше, сохраняя прежний бюджет полного поиска для района.
        let seek_exit = self.slow() || (self.failures >= 2 && elapsed >= SLICE * 2);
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
        let tight = !nav.open_departure(from)?;
        let step = nav.street_step(from, goal, &self.departures)?;
        if let Some(point) =
            step.filter(|&p| tight || distance_squared(p, goal) < distance_squared(from, goal))
        {
            record(&format!(
                "event=city_departure_selected tight={tight} rejected={} elapsed_ms={}",
                self.failures,
                elapsed.as_millis()
            ))?;
            self.departures.push(from);
            return Ok(Some((point, None)));
        }
        if seek_exit {
            if tight {
                if let Some(back) = survey.retreat_point(from, nav)? {
                    if distance_squared(from, back) > u128::from(EXIT_RADIUS).pow(2)
                        && !self
                            .departures
                            .iter()
                            .any(|&old| distance_squared(old, back) < 192 * 192)
                        && nav.can_walk(back, from)?
                    {
                        self.departures.push(from);
                        record(&format!(
                            "event=city_departure_trace origin={from:?} point={back:?}"
                        ))?;
                        return Ok(Some((back, None)));
                    }
                }
            }
            self.departures.push(from);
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
        plan.reject([1500, 1000, 0]);
        assert!(plan
            .check(from, goal, &survey, &mut nav, &mut |_| Ok(()))
            .unwrap()
            .is_none());
        plan.reject([1600, 1000, 0]);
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
