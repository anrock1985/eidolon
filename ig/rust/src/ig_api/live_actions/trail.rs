//! История наблюдений одного прогона. Назначения команд сюда не попадают.
use super::{
    distance_squared, ActionRun, Instant, Navigator, Position, Read, Write, RECOVERY_RADIUS,
    TRAPPED,
};
use std::collections::VecDeque;

const LIMIT: usize = 512;
const TTL_MS: u32 = 900_000;

#[derive(Clone, Copy)]
struct Report {
    command: u32,
    point: Position,
    from: Option<Position>,
    discontinuity: bool,
}

#[derive(Clone, Copy)]
struct Mark {
    elapsed_ms: u32,
    command: u32,
    point: Position,
    floor: Option<i32>,
    linked: bool,
    open: bool,
    turn: bool,
    precise: bool,
    client: bool,
}

#[derive(Default)]
pub(super) struct Trail {
    epoch: Option<Instant>,
    marks: VecDeque<Mark>,
    pending: VecDeque<Report>,
    last_report: Option<(u64, Position)>,
    previous: Option<Mark>,
    pub(super) recent_pair: Option<(Position, Position)>,
    pub(super) returning: bool,
    peak: usize,
    depth: usize,
    skipped: usize,
    distance: f64,
    corrected: usize,
    pub(super) progress: usize,
    completed: usize,
    partial_returns: usize,
    pub(super) settled: usize,
    pub(super) repeated: usize,
    failed: usize,
    elapsed_us: u128,
}

pub(super) fn xy(a: Position, b: Position) -> u128 {
    distance_squared([a[0], a[1], b[2]], b)
}

pub(super) fn advanced(origin: Position, point: Position, goal: Position) -> bool {
    let dx = f64::from(goal[0]) - f64::from(origin[0]);
    let dy = f64::from(goal[1]) - f64::from(origin[1]);
    let x = f64::from(point[0]) - f64::from(origin[0]);
    let y = f64::from(point[1]) - f64::from(origin[1]);
    origin[2].abs_diff(point[2]) <= 32
        && (x * dy - y * dx).abs() <= 16.0 * dx.hypot(dy)
        && xy(origin, point) >= 16 * 16
        && (xy(point, goal) as f64).sqrt() + 12.0 <= (xy(origin, goal) as f64).sqrt()
}

impl Trail {
    pub(super) fn disconnect(&mut self) {
        self.last_report = None;
        self.recent_pair = None;
        self.pending.clear();
        self.marks.clear();
        self.previous = None;
    }

    pub(super) fn has_return(&mut self, origin: Position) -> bool {
        self.expire(Instant::now());
        self.marks.iter().any(|m| xy(origin, m.point) >= 48 * 48)
    }

    pub(super) fn stats(&self) -> String {
        format!("event=route_trail_stats peak={} depth={} skipped={} distance={:.0} corrected={} height_progress={} completed={} failed={} recovery_us={} partial_returns={} endpoint_replans={} repeated={}",
            self.peak,self.depth,self.skipped,self.distance,self.corrected,self.progress,self.completed,self.failed,self.elapsed_us,
            self.partial_returns, self.settled, self.repeated)
    }

    // События приходят и во время подтверждения команды. Обрабатываем все
    // отчёты после чтения ответа, вне обработчика кадров.
    pub(super) fn enqueue(
        &mut self,
        client: super::ClientMovement,
        prior: Option<(u64, Position)>,
    ) {
        if self.returning {
            return;
        }
        let Some((tick, point)) = client.report else {
            return;
        };
        if prior == client.report {
            return;
        }
        if self.pending.len() == LIMIT {
            self.disconnect();
        }
        let leg = super::RouteLeg {
            origin: client.origin,
            waypoint: client.destination,
            source: super::WalkMode::Route,
            next: None,
        };
        let from = prior.and_then(|(old_tick, back)| {
            super::trace_continues(back, point, &leg, old_tick, tick).then_some(back)
        });
        // На повороте Pawn уже двигался до отправки новой команды.
        // Между командами переносим только время, не доказательство обратного пути.
        let previous_origin = self.last_report.filter(|&(time, position)| {
            position == client.origin
                && client.observed_tick.is_some_and(|sent| time <= sent)
                && super::trace_continues(position, point, &leg, time, tick)
        });
        self.last_report = Some((tick, point));
        let discontinuity = prior
            .or(previous_origin)
            .or_else(|| client.observed_tick.map(|sent| (sent, client.origin)))
            .is_some_and(|(old_tick, back)| {
                let elapsed = tick.saturating_sub(old_tick).min(3000);
                distance_squared(back, point) > u128::from(32 + elapsed / 3).pow(2)
            });
        self.pending.push_back(Report {
            command: client.command_id,
            point,
            from,
            discontinuity,
        });
    }

    pub(super) fn flush(
        &mut self,
        nav: &mut Navigator,
        passage: bool,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<bool, String> {
        let mut interrupted = false;
        while let Some(report) = self.pending.pop_front() {
            self.recent_pair = report.from.map(|back| (report.point, back));
            if report.discontinuity {
                interrupted = true;
                self.recent_pair = None;
                self.marks.clear();
                self.previous = None;
                nav.clear_observations();
                record("event=route_trail_break reason=position_jump")?;
            }
            self.insert(nav, report, true, passage, record)?;
        }
        Ok(interrupted)
    }

    fn expire(&mut self, now: Instant) -> u32 {
        let elapsed_ms = now
            .duration_since(*self.epoch.get_or_insert(now))
            .as_millis() as u32;
        while self
            .marks
            .front()
            .is_some_and(|mark| elapsed_ms - mark.elapsed_ms >= TTL_MS)
        {
            self.marks.pop_front();
        }
        elapsed_ms
    }

    pub(super) fn observe(
        &mut self,
        nav: &mut Navigator,
        point: Position,
        client: bool,
        passage: bool,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        self.insert(
            nav,
            Report {
                command: 0,
                point,
                from: None,
                discontinuity: false,
            },
            client,
            passage,
            record,
        )
    }

    fn insert(
        &mut self,
        nav: &mut Navigator,
        report: Report,
        client: bool,
        passage: bool,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        let Report {
            command,
            point,
            from,
            ..
        } = report;
        if self.returning {
            return Ok(());
        }
        let now = Instant::now();
        let elapsed_ms = self.expire(now);
        if self
            .previous
            .or_else(|| self.marks.back().copied())
            .is_some_and(|m| {
                elapsed_ms - m.elapsed_ms >= TTL_MS
                    || distance_squared(m.point, point) > 1024 * 1024
            })
        {
            self.marks.clear();
            self.previous = None;
            nav.clear_observations();
        }
        let surface = nav.trail_floor(point)?;
        let floor = surface.map(|s| s.0);
        let open = surface.is_some_and(|s| s.1);
        let precise = floor.is_none() || passage || nav.precise() || nav.corridor_point(point);
        let linked = !passage
            && self
                .previous
                .is_some_and(|prev| prev.client && from == Some(prev.point) && command != 0);
        let mark = Mark {
            elapsed_ms,
            linked,
            command,
            point,
            floor,
            open: open && !precise,
            precise,
            client,
            turn: false,
        };
        if let Some(prev) = self.previous {
            if point == prev.point {
                if client && !prev.client {
                    self.previous = Some(mark);
                    self.push(mark);
                }
                return Ok(());
            }
            if (floor.is_none() || prev.floor.is_none() || (precise && !prev.precise))
                && self.marks.back().is_none_or(|old| old.point != prev.point)
            {
                self.push(prev);
            }
            if let Some(floor) = floor.filter(|&z| !passage && point[2].abs_diff(z) > 48) {
                record(&format!(
                    "event=route_height_mismatch position={point:?} floor={floor}"
                ))?;
                if nav.observe_floor(prev.point, point)? {
                    self.corrected += 1;
                    record(&format!(
                        "event=route_surface_corrected from={:?} point={point:?} floor={floor}",
                        prev.point
                    ))?;
                } else {
                    record("event=route_surface_rejected reason=insufficient_support")?;
                }
            } else {
                nav.forget_floor(point)?;
            }
            let old = self
                .marks
                .iter()
                .rev()
                .take(2)
                .find(|mark| mark.point != prev.point);
            if let Some(old) = old {
                if xy(old.point, prev.point) > 0 && xy(prev.point, point) > 0 {
                    let a = xy(old.point, prev.point) as f64;
                    let b = xy(prev.point, point) as f64;
                    let dot = (xy(old.point, point) as f64 - a - b) / 2.0;
                    if dot < 0.94 * (a * b).sqrt() {
                        self.push(Mark { turn: true, ..prev });
                    }
                }
            }
        }
        self.previous = Some(mark);
        let step = if passage {
            16
        } else if precise {
            32
        } else if mark.open {
            128
        } else {
            64
        };
        if self.marks.back().is_none_or(|old| {
            old.open != mark.open
                || old.precise != precise
                || old.floor.zip(floor).is_none_or(|(a, b)| a.abs_diff(b) > 32)
                || old.command != command
                || xy(old.point, point) >= step * step
        }) {
            self.push(mark);
        }
        Ok(())
    }

    fn push(&mut self, mut mark: Mark) {
        // Удаляем лишь короткие петли с возвратом в ту же клетку того же слоя.
        if let Some(index) = self.marks.iter().rev().take(12).position(|old| {
            old.floor == mark.floor
                && (old.point == mark.point || mark.floor.is_some())
                && old.point[2].abs_diff(mark.point[2]) <= 16
                && old.point[0].div_euclid(16) == mark.point[0].div_euclid(16)
                && old.point[1].div_euclid(16) == mark.point[1].div_euclid(16)
        }) {
            // После удаления петли сохраняется только исходный вход в её начало.
            let start = self.marks.len() - index - 1;
            let old = self.marks[start];
            mark.linked = old.linked && old.point == mark.point && old.client && mark.client;
            self.marks.truncate(start);
        }
        if self.marks.is_empty() {
            self.marks.reserve_exact(LIMIT);
        }
        if self.marks.len() == LIMIT {
            self.marks.pop_front();
        }
        self.marks.push_back(mark);
        self.peak = self.peak.max(self.marks.len());
    }

    // При дефекте слоя разрешаем только обратное движение вдоль последнего
    // подтверждённого отрезка. В том числе после частичного отхода.
    fn retrace(&self, here: Position, end: usize) -> Option<(usize, Mark)> {
        let last = end.checked_sub(1)?;
        let head = if end < self.marks.len() { end } else { last };
        let index = head.checked_sub(1)?;
        let current = self.marks[head];
        let back = self.marks[index];
        let age = self.epoch?.elapsed().as_millis() as u32 - back.elapsed_ms;
        if age >= TTL_MS
            || !current.linked
            || !back.client
            || (current.floor.is_some() && back.floor.is_some())
            || here[2].abs_diff(current.point[2]) > 12
            || xy(here, back.point) <= 12 * 12
        {
            return None;
        }
        let length = (xy(current.point, back.point) as f64).sqrt();
        let dx = f64::from(back.point[0]) - f64::from(current.point[0]);
        let dy = f64::from(back.point[1]) - f64::from(current.point[1]);
        let x = f64::from(here[0]) - f64::from(current.point[0]);
        let y = f64::from(here[1]) - f64::from(current.point[1]);
        let projection = x * dx + y * dy;
        ((16.0..=320.0).contains(&length)
            && (x * dy - y * dx).abs() <= 12.0 * length
            && projection >= -12.0 * length
            && projection <= length * length)
            .then_some((index, back))
    }

    fn next(
        &self,
        nav: &mut Navigator,
        origin: Position,
        here: Position,
        end: usize,
    ) -> Result<Option<(usize, Mark)>, String> {
        if let Some((index, mark)) = self.retrace(here, end) {
            if nav.traced_step(here, mark.point)? {
                return Ok(Some((index, mark)));
            }
        }
        let mut choice = None;
        let now = self.epoch.map_or(0, |t| t.elapsed().as_millis() as u32);
        for i in (0..end).rev() {
            let mark = self.marks[i];
            if now - mark.elapsed_ms >= TTL_MS {
                break;
            }
            if distance_squared(here, mark.point) > 512 * 512 {
                break;
            }
            if xy(here, mark.point) <= 12 * 12 {
                continue;
            }
            if mark.floor.is_none() || mark.point[2].abs_diff(here[2]) > 128 {
                break;
            }
            // Прямое сокращение возможно только по проверенному обратному ребру.
            if nav.passage_to(mark.point).is_some() || !nav.can_walk(here, mark.point)? {
                continue;
            }
            choice = Some((i, mark));
            if mark.turn || xy(origin, mark.point) >= 128 * 128 {
                break;
            }
        }
        Ok(choice)
    }
}

impl ActionRun {
    #[cfg(test)]
    pub(super) fn backtrack(
        &mut self,
        stream: &mut (impl Read + Write),
        origin: Position,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Position, String> {
        self.backtrack_by(stream, origin, 1, record)
    }

    pub(super) fn backtrack_by(
        &mut self,
        stream: &mut (impl Read + Write),
        origin: Position,
        steps: usize,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Position, String> {
        let start = Instant::now();
        self.steering.trail.expire(start);
        let episode = self.steering.recovery.id();
        if self
            .steering
            .trail
            .marks
            .iter()
            .all(|m| xy(origin, m.point) <= 12 * 12)
        {
            self.steering.trail.failed += 1;
            record(&format!(
                "event=route_backtrack_failed reason=no_history episode={episode}"
            ))?;
            return Err(TRAPPED.into());
        }
        // Запоминаем только последний наблюдавшийся вход. Прямая от места
        // будущего возврата к ловушке может проходить через стену.
        if let Some((point, from)) = self.steering.trail.recent_pair {
            let nav = self.navigator.as_mut().unwrap();
            if point == origin && nav.can_walk(from, point)? {
                nav.penalize_approach(from, point)?;
                record(&format!(
                    "event=route_entry_penalty from={from:?} to={point:?} episode={episode}"
                ))?;
            }
        }
        self.steering.trail.returning = true;
        let result = self.follow_trail(stream, origin, steps, record);
        let trail = &mut self.steering.trail;
        trail.returning = false;
        trail.elapsed_us += start.elapsed().as_micros();
        if let Err(error) = &result {
            trail.failed += 1;
            record(&format!(
                "event=route_backtrack_failed episode={episode} position={:?} error={error:?}",
                self.route_position
            ))?;
        }
        result
    }

    fn follow_trail(
        &mut self,
        stream: &mut (impl Read + Write),
        origin: Position,
        steps: usize,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Position, String> {
        let mut here = origin;
        let len = self.steering.trail.marks.len();
        let mut end = len;
        let mut reached = 0;
        let mut partial_steps = 0;
        let mut confirmed = None;
        let mut rejected = Vec::new();
        let mut refreshed = false;
        let episode = self.steering.recovery.id();
        record(&format!(
            "event=route_backtrack_started position={origin:?} available={len} episode={episode} requested_steps={steps}"
        ))?;
        while end > 0 {
            let world = self.snapshot(stream, &mut super::Evidence::Idle)?;
            if self.steering.trail.marks.len() != len {
                return Err("ERR-IG-025: история возврата прервана при обновлении мира".into());
            }
            self.update_actors(&world, 0);
            self.refresh_doors(stream, &mut super::Evidence::Idle, here, record)?;
            if let Some(latest) = self.route_position {
                here = latest;
            }
            let nav = self.navigator.as_mut().unwrap();
            let trail = &self.steering.trail;
            let Some((index, mark)) = trail.next(nav, origin, here, end)? else {
                record(&format!("event=route_anchor_rejected position={here:?} reason=no_clear_segment remaining={end} episode={episode}"))?;
                if !refreshed && self.client_tick.is_some() {
                    refreshed = true;
                    std::thread::sleep(super::POLL_INTERVAL);
                    continue;
                }
                break;
            };
            refreshed = false;
            let traced = trail.retrace(here, end).is_some_and(|(i, _)| i == index);
            let mut point = mark.point;
            let distance = (xy(here, point) as f64).sqrt();
            if traced && distance > 96.0 {
                for axis in 0..2 {
                    point[axis] = here[axis]
                        + (f64::from(point[axis] - here[axis]) * 80.0 / distance).round() as i32;
                }
                point[2] = here[2];
                if !nav.traced_step(here, point)? {
                    record(&format!(
                        "event=route_anchor_rejected reason=unsafe_substep episode={episode}"
                    ))?;
                    break;
                }
            }
            record(&format!("event=route_anchor episode={episode} position={here:?} point={point:?} command={} floor={:?} traced={traced} tick={:?}", mark.command, mark.floor, self.client_tick))?;
            let before = self.steering.fresh_samples;
            let result = self.maneuver(stream, here, point, RECOVERY_RADIUS, record)?;
            if self.steering.trail.marks.len() != len || self.steering.fresh_samples == before {
                return Err("ERR-IG-025: история возврата прервана при обновлении мира".into());
            }
            let actual = match result {
                super::LegOutcome::Arrived(p, ..)
                | super::LegOutcome::Replan { position: p, .. }
                    if self.route_position == Some(p) =>
                {
                    p
                }
                _ => return Err("ERR-IG-025: нет свежей позиции на обратном пути".into()),
            };
            // Достигнутый подшаг не подтверждает оставшуюся часть пути до следа.
            let reached_mark =
                point == mark.point && matches!(result, super::LegOutcome::Arrived(..));
            let arrived = (reached_mark
                || xy(actual, mark.point) <= u128::from(RECOVERY_RADIUS).pow(2))
                && actual[2].abs_diff(mark.point[2]) <= 32;
            if actual[2].abs_diff(here[2]) > 32 && !arrived {
                record(&format!("event=route_anchor_rejected episode={episode} position={actual:?} reason=floor_changed"))?;
                break;
            }
            if actual[..2] == here[..2] || (!arrived && !advanced(here, actual, point)) {
                record(&format!("event=route_anchor_rejected episode={episode} position={actual:?} reason=no_progress"))?;
                if traced || actual != here || rejected.len() >= 3 || rejected.contains(&point) {
                    break;
                }
                rejected.push(point);
                self.navigator.as_mut().unwrap().block_exit(here, point)?;
                continue;
            }
            let trail = &mut self.steering.trail;
            trail.distance += (distance_squared(here, actual) as f64).sqrt();
            let toward_trap = here;
            here = actual;
            confirmed = Some(actual);
            let nav = self.navigator.as_mut().unwrap();
            let displaced = xy(origin, actual);
            let supported = nav
                .trail_floor(actual)?
                .is_some_and(|(z, _)| z.abs_diff(actual[2]) <= 32);
            // После каждого подтверждённого шага ищем выход в сторону,
            // отличную от только что пройденного направления к ловушке.
            let alternative = if let Some(goal) = self.steering.recovery.goal.filter(|_| {
                supported && displaced >= 48 * 48 && (displaced >= 128 * 128 || mark.turn)
            }) {
                nav.bounded_path(actual, goal, 80)?.is_some_and(|path| {
                    path.first().is_none_or(|&first| {
                        !crate::navigation::same_heading(actual, first, toward_trap)
                    })
                })
            } else {
                false
            };
            if !arrived {
                partial_steps += 1;
                end = index + 1;
                record(&format!("event=route_backtrack_partial episode={episode} position={actual:?} anchor={:?}", mark.point))?;
                if alternative && steps == 1 {
                    break;
                }
                if partial_steps >= 24 {
                    break;
                }
                continue;
            }
            partial_steps = 0;
            reached += 1;
            trail.skipped += end - index - 1;
            trail.depth = trail.depth.max(len - index);
            end = index;
            record(&format!(
                "event=route_backtrack_step position={actual:?} depth={} turn={} client={} episode={episode}",
                len - index, mark.turn, mark.client
            ))?;
            let rollback_floor = steps > 1 && supported && displaced >= 48 * 48;
            if (reached >= steps
                && (rollback_floor
                    || alternative
                    || (supported && mark.open && displaced >= 128 * 128)))
                || (end == 0 && displaced >= 48 * 48 && nav.has_start_layer(actual)?)
            {
                return self.finish_return(actual, end, reached, reached < steps, record);
            }
        }
        // Следующая опора может оказаться закрыта уже после успешного отхода.
        // Не теряем пройденное, но и не планируем с устаревшей позиции.
        if let Some(actual) =
            confirmed.filter(|&p| self.route_position == Some(p) && xy(origin, p) >= 48 * 48)
        {
            if self
                .navigator
                .as_mut()
                .unwrap()
                .trail_floor(actual)?
                .is_some_and(|(z, _)| z.abs_diff(actual[2]) <= 32)
            {
                return self.finish_return(actual, end, reached, true, record);
            }
        }
        Err(TRAPPED.into())
    }

    fn finish_return(
        &mut self,
        actual: Position,
        end: usize,
        reached: usize,
        partial: bool,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Position, String> {
        let trail = &mut self.steering.trail;
        trail.marks.truncate(end);
        trail.previous = None;
        trail.recent_pair = None;
        trail.last_report = None;
        trail.completed += 1;
        trail.partial_returns += usize::from(partial);
        self.steering.local_motion = Default::default();
        self.steering.recoveries += 1;
        record(&format!(
            "event=route_backtrack_completed position={actual:?} episode={} partial={partial} reached_steps={reached}",
            self.steering.recovery.id()
        ))?;
        Ok(actual)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mark(x: i32) -> Mark {
        Mark {
            elapsed_ms: 0,
            point: [x, 200, 0],
            floor: Some(0),
            command: 1,
            linked: true,
            turn: false,
            precise: false,
            open: true,
            client: true,
        }
    }

    #[test]
    fn history_has_a_fixed_size_and_expires() {
        assert!(std::mem::size_of::<Mark>() <= 40);
        let mut trail = Trail::default();
        for i in 0..600 {
            trail.push(mark(i * 16));
        }
        assert_eq!(trail.marks.len(), 512);
        assert_eq!(trail.marks.front().unwrap().point[0], 88 * 16);
        let now = Instant::now();
        trail.expire(now);
        trail.expire(now + std::time::Duration::from_millis(u64::from(TTL_MS)));
        assert!(trail.marks.is_empty());
    }

    #[test]
    fn corners_survive_sampling_and_only_same_layer_loops_collapse() {
        let mut run = super::super::tests::flat_navigation();
        let nav = run.navigator.as_mut().unwrap();
        let mut trail = Trail::default();
        for point in [[200, 200, 0], [248, 200, 0], [248, 248, 0]] {
            trail
                .observe(nav, point, true, false, &mut |_| Ok(()))
                .unwrap();
        }
        assert!(trail.marks.back().unwrap().turn);
        trail.push(Mark {
            floor: Some(128),
            ..mark(200)
        });
        assert_eq!(trail.marks.len(), 3);
        trail.push(mark(200));
        assert_eq!(trail.marks.len(), 1);
        trail.returning = true;
        trail
            .observe(nav, [800, 200, 0], true, false, &mut |_| Ok(()))
            .unwrap();
        assert_eq!(trail.marks.len(), 1);
    }

    #[test]
    fn backtrack_turns_around_an_actor_and_stops_if_blocked() {
        let mut run = super::super::tests::flat_navigation();
        let nav = run.navigator.as_mut().unwrap();
        let mut trail = Trail::default();
        let here = [400, 400, 0];
        trail.push(mark(200));
        trail.push(Mark {
            open: false,
            ..mark(400)
        });
        nav.update_actors([[300, 300, 0]].into_iter());
        assert_eq!(
            trail.next(nav, here, here, 2).unwrap().unwrap().1.point,
            [400, 200, 0]
        );
        nav.update_actors([[300, 300, 0], [400, 300, 0]].into_iter());
        assert!(trail.next(nav, here, here, 2).unwrap().is_none());
    }
    #[test]
    fn missing_floor_preserves_turns_and_the_last_supported_mark() {
        let mut run = super::super::tests::flat_navigation();
        let nav = run.navigator.as_mut().unwrap();
        let mut trail = Trail::default();
        for point in [
            [200, 200, 120],
            [216, 200, 128],
            [232, 200, 136],
            [232, 248, 136],
        ] {
            trail
                .observe(nav, point, true, false, &mut |_| Ok(()))
                .unwrap();
        }
        assert!(trail.marks.iter().any(|m| m.point == [216, 200, 128]));
        assert!(trail
            .marks
            .iter()
            .any(|m| m.turn && m.point == [232, 200, 136]));
        assert_eq!(trail.marks.back().unwrap().point, [232, 248, 136]);
    }

    #[test]
    fn report_interval_of_0_2_75_spans_a_turn_without_linking_two_commands() {
        let mut run = super::super::tests::flat_navigation();
        let nav = run.navigator.as_mut().unwrap();
        let mut trail = Trail::default();
        let mut log = |_: &str| Ok(());
        let turn = [400, 400, 0];
        let end = [682, 336, 0];
        for (command, origin, waypoint, sent, tick, point) in [
            (3851, [386, 406, 0], [703, 336, 0], 1125, 2281, turn),
            (3858, turn, [687, 336, 0], 2546, 3281, end),
        ] {
            let leg = super::super::RouteLeg {
                origin,
                waypoint,
                source: super::super::WalkMode::Route,
                next: None,
            };
            let mut client = super::super::MovementObservation::for_leg(1, command, &leg)
                .client
                .unwrap();
            client.observed_tick = Some(sent);
            client.report = Some((tick, point));
            trail.enqueue(client, None);
            assert!(!trail.flush(nav, false, &mut log).unwrap());
        }
        assert!(trail.has_return(end));
        assert_eq!(trail.recent_pair, None);
    }

    #[test]
    fn jump_and_gap_sever_the_history() {
        let mut run = super::super::tests::flat_navigation();
        let nav = run.navigator.as_mut().unwrap();
        let mut trail = Trail::default();
        let mut log = |_: &str| Ok(());
        trail
            .observe(nav, [200, 200, 0], true, false, &mut log)
            .unwrap();
        let leg = super::super::RouteLeg {
            origin: [200, 200, 0],
            waypoint: [900, 200, 0],
            source: super::super::WalkMode::Route,
            next: None,
        };
        let mut client = super::super::MovementObservation::for_leg(1, 15, &leg)
            .client
            .unwrap();
        client.observed_tick = Some(1);
        client.report = Some((105, [500, 200, 0]));
        trail.enqueue(client, Some((100, leg.origin)));
        assert!(trail.flush(nav, false, &mut log).unwrap());
        assert_eq!(trail.marks.len(), 1);
        assert!(!trail.marks[0].linked);
        client.report = Some((600, [600, 200, 0]));
        trail.enqueue(client, Some((105, [500, 200, 0])));
        trail.disconnect();
        assert!(!trail.flush(nav, false, &mut log).unwrap());
        assert!(trail.marks.is_empty());
        assert_eq!(trail.recent_pair, None);
    }

    #[test]
    fn a_recovery_episode_survives_reversals_until_the_new_route_advances() {
        let mut recovery = super::super::recovery::Recovery::default();
        let mut log = |_: &str| Ok(());
        let start = [200, 200, 0];
        let goal = [800, 200, 0];
        recovery.begin(start, "blocked", &mut log).unwrap();
        for p in [[400, 200, 0], start, [400, 200, 0], start] {
            recovery.advance(p, goal, &mut log).unwrap();
        }
        recovery.begin(start, "repeat", &mut log).unwrap();
        assert_eq!(recovery.id(), 1);
        recovery.advance([400, 200, 0], goal, &mut log).unwrap();
        recovery.advance([560, 200, 0], goal, &mut log).unwrap();
        recovery.begin([560, 200, 0], "new", &mut log).unwrap();
        assert_eq!(recovery.id(), 2);
    }

    #[test]
    fn height_progress_cannot_hide_a_repeated_reversal() {
        let mut motion = super::super::LocalMotion::default();
        let a = [0, 0, 0];
        let b = [100, 0, 0];
        assert!(!motion.advancing(a, [64, 40, 0], [100, 0, -80]));
        assert!(motion.advancing(a, b, [100, 0, -80]));
        assert!(!motion.advancing(b, a, [0, 0, -80]));
        assert!(!motion.advancing(a, b, [100, 0, -80]));
    }
}
