//! Оценка области обнаружения по представителям районов. Физические посещения
//! и подтверждения взаимодействия ведутся в Survey независимо от этой оценки.
use super::{distance_squared, HashMap, HashSet, Navigator, Position, WorldSnapshot};

const RADIUS: u128 = 1920;
const BASELINE: u128 = 320;
const MAX_HEIGHT: u32 = 96;

fn planar(a: Position, b: Position) -> u128 {
    distance_squared([a[0], a[1], b[2]], b)
}

// Оцениваем непрерывный набор высоты, чтобы дробление пути на короткие
// команды не скрывало подъём. Одиночная ступень не образует длинный склон.
pub(super) fn steep_rise(mut from: Position, path: &[Position]) -> u64 {
    let mut rise = 0;
    let mut longest = 0;
    for &to in path {
        let climb = u64::from(to[2].saturating_sub(from[2]).max(0) as u32);
        if climb > 0 && u128::from(climb * 3).pow(2) >= planar(from, to) {
            rise += climb;
            longest = longest.max(rise);
        } else {
            rise = 0;
        }
        from = to;
    }
    longest
}

fn near(a: Position, b: Position) -> bool {
    a[2].abs_diff(b[2]) <= MAX_HEIGHT && planar(a, b) <= RADIUS * RADIUS
}

#[derive(Default)]
pub(in crate::ig_api::live_actions) struct Coverage {
    active: bool,
    last: Option<Position>,
    first: HashMap<Position, Position>,
    controls: HashSet<Position>,
    estimated: HashSet<Position>,
    samples: usize,
    visible: HashMap<u32, (Position, &'static str)>,
    scratch: HashMap<u32, (Position, &'static str)>,
    direction: [i32; 2],
    known: HashSet<u32>,
    pending: Vec<String>,
    late: usize,
    recheck: HashSet<Position>,
    lost: usize,
    distances: std::collections::BTreeMap<(&'static str, &'static str, &'static str), [usize; 5]>,
}

impl Coverage {
    pub(super) fn start(
        &mut self,
        position: Position,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        self.active = true;
        self.last = Some(position);
        self.direction = [0; 2];
        self.visible.clear();
        record(&format!("event=city_coverage_started radius={RADIUS} baseline={BASELINE} max_height={MAX_HEIGHT}"))
    }

    pub(super) fn require_visit(&mut self, point: Position) {
        self.controls.insert(point);
    }

    // Оценка видимости меняет очередь обхода, но не завершает обследование.
    pub(super) fn resume_estimates(&mut self, sectors: &mut Vec<Position>) {
        let mut pending = self.estimated.drain().collect::<Vec<_>>();
        pending.sort_unstable();
        self.controls.extend(pending.iter().copied());
        sectors.extend(pending);
    }

    pub(super) fn passing(
        &mut self,
        position: Position,
        nav: &mut Navigator,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<usize, String> {
        let mut reached = Vec::new();
        for &point in &self.estimated {
            let nearby =
                distance_squared(position, point) <= u128::from(super::SECTOR_RADIUS).pow(2);
            if nearby && nav.clear_to_target(position, point)? {
                reached.push(point);
            } else if !nearby
                && !self.recheck.contains(&point)
                && !self.controls.contains(&point)
                && position[2].abs_diff(point[2]) <= 32
                && nav.same_sector(point, position)
                && nav.trail_floor(position)?.is_some_and(|(_, open)| open)
                && nav.can_walk(position, point)?
                && nav.can_walk(point, position)?
            {
                // После двух наблюдений фактически пройденная открытая
                // площадка заменяет центр только в своём квадрате и на том же полу.
                record(&format!(
                    "event=city_sector_passing_stand point={point:?} position={position:?}"
                ))?;
                reached.push(point);
            }
        }
        for point in &reached {
            self.estimated.remove(point);
            self.recheck.remove(point);
            record(&format!("event=city_sector_reached point={point:?} source=passing position={position:?} estimated=true"))?;
        }
        Ok(reached.len())
    }

    pub(super) fn estimated(&self) -> usize {
        self.estimated.len()
    }

    pub(super) fn estimates(&self) -> impl Iterator<Item = &Position> {
        self.estimated.iter()
    }

    pub(super) fn take_estimate(&mut self, goal: Position) -> bool {
        if !self.estimated.remove(&goal) {
            return false;
        }
        self.recheck.remove(&goal);
        self.require_visit(goal);
        true
    }

    pub(super) fn stats(&self) -> String {
        format!(
            "event=city_coverage_stats samples={} estimated={} controls={} late={} dropped={}",
            self.samples,
            self.estimated.len(),
            self.controls.len(),
            self.late,
            self.lost
        )
    }

    pub(super) fn scan(
        &mut self,
        position: Position,
        sectors: &mut Vec<Position>,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        if !self.active {
            return Ok(());
        }
        self.flush(record)?;
        for point in self.recheck.drain() {
            if self.estimated.remove(&point) {
                self.controls.insert(point);
                sectors.push(point);
                record(&format!("event=city_coverage_recheck point={point:?}"))?;
            }
        }
        if self.samples > 0
            && self
                .last
                .is_some_and(|last| distance_squared(position, last) < 64 * 64)
        {
            return Ok(());
        }
        if let Some(last) = self.last {
            self.direction = std::array::from_fn(|i| position[i].saturating_sub(last[i]));
        }
        self.samples += 1;
        self.last = Some(position);
        let before = sectors.len();
        let mut i = 0;
        while i < sectors.len() {
            let point = sectors[i];
            if self.controls.contains(&point) || !near(position, point) {
                i += 1;
                continue;
            }
            let first = *self.first.entry(point).or_insert(position);
            if planar(first, position) < BASELINE * BASELINE {
                i += 1;
                continue;
            }
            // Каждую восьмую оценку оставляем для независимой проверки.
            if (self.estimated.len() + self.controls.len() + 1).is_multiple_of(8) {
                self.controls.insert(point);
                record(&format!("event=city_coverage_control point={point:?}"))?;
                i += 1;
                continue;
            }
            self.estimated.insert(point);
            sectors.swap_remove(i);
            record(&format!(
                "event=city_sector_estimated point={point:?} first={first:?} position={position:?}"
            ))?;
        }
        if before != sectors.len() {
            record(&self.stats())?;
        }
        Ok(())
    }

    pub(super) fn distribution(
        &self,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        for ((kind, change, bearing), counts) in &self.distances {
            record(&format!("event=city_aoi_distribution kind={kind} change={change} bearing={bearing} limits=[960,1920,2560,3840] counts={counts:?}"))?;
        }
        Ok(())
    }

    pub(super) fn choose(
        &self,
        from: Position,
        sectors: &[Position],
        motion: &super::Motion,
        nav: &mut Navigator,
    ) -> Result<Option<(usize, String)>, String> {
        if !self.active {
            return Ok(None);
        }
        let mut shortlist = Vec::with_capacity(sectors.len());
        for (index, &point) in sectors.iter().enumerate() {
            let gain = sectors.iter().filter(|&&other| near(point, other)).count();
            let direct = (planar(from, point) as f64).sqrt() as u64;
            let height = u64::from(from[2].abs_diff(point[2]));
            let open = nav.trail_floor(point)?.is_some_and(|(_, open)| open);
            let turn = if motion.reverses(from, point) { 192 } else { 0 };
            let cost = direct + 256 + height * 4 + turn + if open { 0 } else { 512 };
            shortlist.push((
                cost * 1024 / (gain as u64 + 1),
                direct,
                point,
                index,
                gain,
                cost - direct,
            ));
        }
        shortlist.sort_unstable();
        let mut best = None;
        let mut probes = 0;
        for (estimate, direct, point, index, gain, overhead) in shortlist.into_iter().take(3) {
            probes += 1;
            let path = nav.bounded_path(from, point, crate::navigation::SECTOR_RADIUS)?;
            let (rank, score) = match path {
                Some(path)
                    if Navigator::sector_detour(from, point, &path)
                        || nav.costly_layer_detour(from, point, &path) =>
                {
                    (2, estimate)
                }
                Some(path) => {
                    let cost = Navigator::sector_cost(from, point, &path) as u64
                        + overhead
                        + steep_rise(from, &path).saturating_sub(64) * 12;
                    (0, cost * 1024 / (gain as u64 + 1))
                }
                None => (1, estimate),
            };
            let key = (rank, score, direct, point, index, gain);
            best = Some(best.map_or(key, |prior| std::cmp::min(key, prior)));
        }
        Ok(best.map(|(rank, score, _, point, index, gain)| {
            let control = self.controls.contains(&point);
            let probe = ["found", "unknown", "detour"][rank];
            let event = format!(
                "event=city_coverage_choice point={point:?} gain={gain} score={score} control={control} probes={probes} probe={probe}"
            );
            (index, event)
        }))
    }

    pub(in crate::ig_api::live_actions) fn observe(
        &mut self,
        world: &WorldSnapshot,
        position: Position,
    ) {
        if !self.active {
            return;
        }
        let mut current = std::mem::take(&mut self.scratch);
        current.reserve(world.actors.len());
        for actor in &world.actors {
            if actor.id == world.own.id || actor.id == 0 {
                continue;
            }
            let kind = match actor.kind {
                1 => "player",
                2 if actor.attackable => "attackable_npc",
                2 => "npc",
                3 => "drop",
                _ => continue,
            };
            current.insert(actor.id, (actor.position, kind));
            if !self.visible.contains_key(&actor.id) {
                let first = self.known.insert(actor.id);
                if first && kind == "npc" {
                    let mut late = false;
                    for &point in &self.estimated {
                        if near(point, actor.position) && planar(point, actor.position) <= 320 * 320
                        {
                            self.recheck.insert(point);
                            late = true;
                        }
                    }
                    self.late += usize::from(late);
                }
                self.event(
                    actor.id,
                    kind,
                    if first { "first" } else { "returned" },
                    position,
                    actor.position,
                    world.revision,
                );
            }
        }
        let mut previous = std::mem::replace(&mut self.visible, current);
        for (id, (point, kind)) in previous.drain() {
            if !self.visible.contains_key(&id) {
                self.event(id, kind, "removed", position, point, world.revision);
            }
        }
        self.scratch = previous;
    }

    fn event(
        &mut self,
        id: u32,
        kind: &'static str,
        change: &'static str,
        position: Position,
        point: Position,
        revision: u32,
    ) {
        let delta = std::array::from_fn::<_, 3, _>(|i| point[i].saturating_sub(position[i]));
        let distance = (planar(position, point) as f64).sqrt();
        let bearing = match (delta[0], delta[1]) {
            (0, 0) => "center",
            (x, y) if x.unsigned_abs() >= y.unsigned_abs() => {
                if x > 0 {
                    "east"
                } else {
                    "west"
                }
            }
            (_, y) if y > 0 => "south",
            _ => "north",
        };
        let bin = [960., 1920., 2560., 3840.].partition_point(|&limit| distance > limit);
        self.distances.entry((kind, change, bearing)).or_default()[bin] += 1;
        if self.pending.len() >= 256 {
            self.lost += 1;
            return;
        }
        let direction = self.direction;
        self.pending.push(format!("event=city_aoi revision={revision} id={id} kind={kind} change={change} position={position:?} delta={delta:?} xy={distance:.0} direction={direction:?} bearing={bearing}"));
    }

    pub(super) fn flush(
        &mut self,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        for event in self.pending.drain(..) {
            record(&event)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_stand_replaces_an_estimate_only_inside_its_square_on_the_same_floor() {
        let mut nav = super::super::super::tests::flat_navigation()
            .navigator
            .unwrap();
        let here = [280, 440, 0];
        nav.city_sectors(
            here,
            crate::navigation::CityBounds {
                center: [800, 680],
                radius: 640,
            },
        )
        .unwrap();
        let stand = [552, 440, 0];
        let late = [568, 440, 0];
        let control = [584, 440, 0];
        let mut coverage = Coverage::default();
        coverage
            .estimated
            .extend([stand, late, control, [824, 440, 0], [552, 440, 64]]);
        coverage.recheck.insert(late);
        coverage.controls.insert(control);
        assert_eq!(
            coverage.passing(here, &mut nav, &mut |_| Ok(())).unwrap(),
            1
        );
        assert!(!coverage.estimated.contains(&stand));
        assert_eq!(
            coverage.passing(here, &mut nav, &mut |_| Ok(())).unwrap(),
            0
        );
    }

    #[test]
    fn slope_of_0_2_72_affects_cost_without_removing_a_sector() {
        let start = [-78455, 152014, -3014];
        let goal = [-78056, 151096, -2688];
        let path = [
            [-78200, 151576, -2968],
            [-78200, 151192, -2824],
            [-78072, 151112, -2704],
        ];
        let rise = steep_rise(start, &path);
        assert_eq!(rise, 264);
        let mut coverage = Coverage::default();
        coverage.start(start, &mut |_| Ok(())).unwrap();
        assert_eq!(
            steep_rise([0; 3], &[[64, 0, 48], [128, 0, 48], [256, 0, 96]]),
            48
        );
        assert_eq!(steep_rise([0; 3], &[[1024, 0, 256]]), 0);
        coverage.estimated.insert(goal);
        let mut sectors = Vec::new();
        coverage.resume_estimates(&mut sectors);
        assert_eq!(sectors, [goal]);
        assert!(coverage.controls.contains(&goal));
        assert_eq!(coverage.estimated(), 0);
    }

    #[test]
    fn visibility_bins_keep_range_edges_and_bearings_separate() {
        assert!(near([0; 3], [1920, 0, 96]));
        assert!(!near([0; 3], [1921, 0, 0]));
        assert!(!near([0; 3], [1920, 0, 97]));
        let mut coverage = Coverage::default();
        for x in [960, 961, 1920, 1921, 2561, 3841] {
            coverage.event(1, "npc", "first", [0; 3], [x, 0, 0], 1);
        }
        coverage.event(1, "npc", "removed", [0; 3], [0, -3000, 0], 2);
        assert_eq!(
            coverage.distances[&("npc", "first", "east")],
            [1, 2, 1, 1, 1]
        );
        assert_eq!(
            coverage.distances[&("npc", "removed", "north")],
            [0, 0, 0, 1, 0]
        );
    }
}
