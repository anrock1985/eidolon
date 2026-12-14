//! История наблюдений одного прогона. Назначения команд сюда не попадают.
use super::{distance_squared, ActionRun, Instant, Navigator, Position, Read, Write, TRAPPED};
use std::collections::VecDeque;

const LIMIT: usize = 512;
const TTL_MS: u64 = 900_000;

#[derive(Clone, Copy)]
struct Mark {
    elapsed_ms: u64,
    point: Position,
    floor: i32,
    open: bool,
    turn: bool,
    precise: bool,
    client: bool,
}

#[derive(Default)]
pub(super) struct Trail {
    epoch: Option<Instant>,
    marks: VecDeque<Mark>,
    previous: Option<Mark>,
    pub(super) returning: bool,
    peak: usize,
    depth: usize,
    skipped: usize,
    distance: f64,
    corrected: usize,
    pub(super) progress: usize,
    completed: usize,
    failed: usize,
    elapsed_us: u128,
}

fn xy(a: Position, b: Position) -> u128 {
    distance_squared([a[0], a[1], b[2]], b)
}

pub(super) fn advanced(origin: Position, point: Position, goal: Position) -> bool {
    origin[2].abs_diff(point[2]) <= 32
        && xy(origin, point) >= 16 * 16
        && (xy(point, goal) as f64).sqrt() + 12.0 <= (xy(origin, goal) as f64).sqrt()
}

impl Trail {
    pub(super) fn disconnect(&mut self) {
        self.marks.clear();
        self.previous = None;
    }

    pub(super) fn stats(&self) -> String {
        format!("event=route_trail_stats peak={} depth={} skipped={} distance={:.0} corrected={} height_progress={} completed={} failed={} recovery_us={}",
            self.peak,self.depth,self.skipped,self.distance,self.corrected,self.progress,self.completed,self.failed,self.elapsed_us)
    }

    fn expire(&mut self, now: Instant) -> u64 {
        let elapsed_ms = now
            .duration_since(*self.epoch.get_or_insert(now))
            .as_millis() as u64;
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
            self.disconnect();
            nav.clear_observations();
        }
        let Some((floor, open)) = nav.trail_floor(point)? else {
            self.previous = None;
            return Ok(());
        };
        let precise = passage || nav.precise() || nav.corridor_point(point);
        let mark = Mark {
            elapsed_ms,
            point,
            floor,
            open: open && !precise,
            precise,
            client,
            turn: false,
        };
        if let Some(prev) = self.previous {
            if point == prev.point {
                return Ok(());
            }
            if !passage && point[2].abs_diff(floor) > 48 {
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
                || old.floor.abs_diff(floor) > 32
                || xy(old.point, point) >= step * step
        }) {
            self.push(mark);
        }
        Ok(())
    }

    fn push(&mut self, mark: Mark) {
        // Удаляем лишь короткие петли с возвратом в ту же клетку того же слоя.
        if let Some(index) = self.marks.iter().rev().take(12).position(|old| {
            old.floor == mark.floor
                && old.point[2].abs_diff(mark.point[2]) <= 16
                && old.point[0].div_euclid(16) == mark.point[0].div_euclid(16)
                && old.point[1].div_euclid(16) == mark.point[1].div_euclid(16)
        }) {
            self.marks.truncate(self.marks.len() - index - 1);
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

    fn next(
        &self,
        nav: &mut Navigator,
        origin: Position,
        here: Position,
        end: usize,
    ) -> Result<Option<(usize, Mark)>, String> {
        let mut choice = None;
        let now = self.epoch.map_or(0, |t| t.elapsed().as_millis() as u64);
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
            // Прямое сокращение возможно только по проверенному обратному ребру.
            if nav.passage_to(mark.point).is_some() || !nav.can_walk(here, mark.point)? {
                continue;
            }
            choice = Some((i, mark));
            if mark.open && xy(origin, mark.point) > 128 * 128 {
                break;
            }
        }
        Ok(choice)
    }
}

impl ActionRun {
    pub(super) fn backtrack(
        &mut self,
        stream: &mut (impl Read + Write),
        origin: Position,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Position, String> {
        let start = Instant::now();
        self.steering.trail.expire(start);
        if self
            .steering
            .trail
            .marks
            .iter()
            .all(|m| xy(origin, m.point) <= 12 * 12)
        {
            self.steering.trail.failed += 1;
            record("event=route_backtrack_failed reason=no_history")?;
            return Err(TRAPPED.into());
        }
        self.steering.trail.returning = true;
        let result = self.follow_trail(stream, origin, record);
        let trail = &mut self.steering.trail;
        trail.returning = false;
        trail.elapsed_us += start.elapsed().as_micros();
        if result.is_err() {
            trail.failed += 1;
            record("event=route_backtrack_failed reason=blocked_or_unconfirmed")?;
        }
        result
    }

    fn follow_trail(
        &mut self,
        stream: &mut (impl Read + Write),
        origin: Position,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Position, String> {
        let mut here = origin;
        let len = self.steering.trail.marks.len();
        let mut end = len;
        record(&format!(
            "event=route_backtrack_started position={origin:?} available={len}"
        ))?;
        while end > 0 {
            let world = self.snapshot(stream, &mut super::Evidence::Idle)?;
            if self.steering.trail.marks.len() != len {
                return Err("ERR-IG-025: история возврата прервана при обновлении мира".into());
            }
            self.update_actors(&world, 0);
            self.refresh_doors(stream, &mut super::Evidence::Idle, here, record)?;
            let nav = self.navigator.as_mut().unwrap();
            let Some((index, mark)) = self.steering.trail.next(nav, origin, here, end)? else {
                break;
            };
            let actual = self.walk_back(stream, here, mark.point, 12, record)?;
            if self.steering.trail.marks.len() != len {
                return Err("ERR-IG-025: история возврата прервана при обновлении мира".into());
            }
            if actual[..2] == here[..2] || actual[2].abs_diff(mark.point[2]) > 32 {
                return Err(TRAPPED.into());
            }
            let trail = &mut self.steering.trail;
            trail.skipped += end - index - 1;
            trail.depth = trail.depth.max(len - index);
            trail.distance += (distance_squared(here, actual) as f64).sqrt();
            end = index;
            here = actual;
            self.route_position = Some(actual);
            self.client_origin = true;
            record(&format!(
                "event=route_backtrack_step position={actual:?} depth={} turn={} client={}",
                len - index,
                mark.turn,
                mark.client
            ))?;
            if (xy(origin, actual) > 128 * 128 && mark.open)
                || (end == 0 && xy(origin, actual) >= 48 * 48)
            {
                trail.marks.truncate(index);
                trail.previous = None;
                trail.completed += 1;
                self.steering.local_motion = Default::default();
                self.steering.recoveries += 1;
                record(&self.navigator.as_mut().unwrap().avoid_after_retreat(origin))?;
                record(&format!(
                    "event=route_backtrack_completed position={actual:?}"
                ))?;
                return Ok(actual);
            }
        }
        Err(TRAPPED.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mark(x: i32) -> Mark {
        Mark {
            elapsed_ms: 0,
            point: [x, 200, 0],
            floor: 0,
            turn: false,
            precise: false,
            open: true,
            client: true,
        }
    }

    #[test]
    fn history_has_a_fixed_size_and_expires() {
        assert!(std::mem::size_of::<Mark>() <= 32);
        let mut trail = Trail::default();
        for i in 0..600 {
            trail.push(mark(i * 16));
        }
        assert_eq!(trail.marks.len(), 512);
        assert_eq!(trail.marks.front().unwrap().point[0], 88 * 16);
        let now = Instant::now();
        trail.expire(now);
        trail.expire(now + std::time::Duration::from_millis(TTL_MS));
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
            floor: 128,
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
    fn height_progress_cannot_hide_a_repeated_reversal() {
        let mut motion = super::super::LocalMotion::default();
        let a = [0, 0, 0];
        let b = [100, 0, 0];
        assert!(motion.advancing(a, b, [100, 0, -80]));
        assert!(!motion.advancing(b, a, [0, 0, -80]));
        assert!(!motion.advancing(a, b, [100, 0, -80]));
    }
}
