//! Переходы между раздельными участками пола. Файл L2J и обычные рёбра A* не меняются.
use super::{
    world_position, CellState, Navigator, Node, Route, CELL_SIZE, DIRECTIONS, SECTOR_RADIUS,
};
use crate::world::{distance_squared, Position};
use std::collections::{HashMap, HashSet};

const MAX_AREA: usize = 8192;
const MAX_CACHED_CELLS: usize = 65536;
const MAX_GAP: i32 = 12;
const MAX_LINKS: usize = 3;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(crate) struct Passage {
    pub start: Position,
    pub end: Position,
}

impl Passage {
    fn reverse(self) -> Self {
        Self {
            start: self.end,
            end: self.start,
        }
    }

    pub(crate) fn near(point: Position, anchor: Position) -> bool {
        point[2].abs_diff(anchor[2]) <= 40
            && distance_squared(point, [anchor[0], anchor[1], point[2]]) <= 16 * 16
    }
}

#[derive(Default)]
pub(super) struct Cache {
    cells: HashMap<Node, usize>,
    areas: Vec<Vec<Passage>>,
    last_large_floor: Option<Node>,
    confirmed: HashSet<Passage>,
    rejected: HashSet<Passage>,
    pub(super) planned: Vec<Passage>,
}

type Floor = (HashSet<Node>, Vec<Passage>);

impl Cache {
    pub(super) fn same_area(&self, a: Node, b: Node) -> bool {
        self.cells
            .get(&a)
            .is_some_and(|id| self.cells.get(&b) == Some(id))
    }
}

#[derive(Clone, Copy)]
struct Strip {
    direction: (i32, i32),
    lateral: i32,
    depth: i32,
    inner: Node,
    outer: Node,
}

impl Navigator {
    pub(crate) fn has_passages(&self) -> bool {
        !self.passages.planned.is_empty()
    }

    pub(crate) fn passage_to(&self, point: Position) -> Option<Passage> {
        self.passages
            .planned
            .iter()
            .copied()
            .find(|link| link.end == point)
    }

    pub(crate) fn record_passage(&mut self, link: Passage, success: bool) {
        if success {
            self.passages.confirmed.insert(link);
            self.passages.rejected.remove(&link);
        } else {
            self.passages.confirmed.remove(&link);
            self.passages.rejected.insert(link);
        }
    }

    // Временные запреты и граница возврата не описывают геометрию здания.
    // Снимаем их только на время анализа, включая выход по ошибке чтения.
    fn discover(&mut self, node: Node) -> Result<Option<usize>, String> {
        if let Some(&id) = self.passages.cells.get(&node) {
            return Ok(Some(id));
        }
        if self.passages.last_large_floor == Some(node)
            || self.passages.cells.len() + MAX_AREA > MAX_CACHED_CELLS
        {
            return Ok(None);
        }
        let area = self.returnable.take();
        let blocked = std::mem::take(&mut self.blocked);
        let repeated = std::mem::take(&mut self.repeated_failures);
        let result = self.inspect_floor(node);
        self.returnable = area;
        self.blocked = blocked;
        self.repeated_failures = repeated;
        let Some((cells, links)) = result? else {
            self.passages.last_large_floor = Some(node);
            return Ok(None);
        };
        let id = self.passages.areas.len();
        self.passages.areas.push(links);
        self.passages
            .cells
            .extend(cells.into_iter().map(|cell| (cell, id)));
        Ok(Some(id))
    }

    fn inspect_floor(&mut self, start: Node) -> Result<Option<Floor>, String> {
        let mut cells = HashSet::from([start]);
        let mut stack = vec![start];
        let mut boundary = Vec::new();
        while let Some(node) = stack.pop() {
            for &(dx, dy) in &DIRECTIONS[..4] {
                let mut missing = false;
                if let Some(other) = self.step(node, dx, dy, &mut missing)? {
                    if self.step(other, -dx, -dy, &mut missing)? == Some(node)
                        && cells.insert(other)
                    {
                        if cells.len() > MAX_AREA {
                            return Ok(None);
                        }
                        stack.push(other);
                    }
                } else if missing {
                    return Ok(None);
                } else if self.step(node, -dx, -dy, &mut false)?.is_some() {
                    boundary.push((node, dx, dy));
                }
            }
        }
        let mut strips = Vec::new();
        for (inner, dx, dy) in boundary {
            for depth in 1..=MAX_GAP + 1 {
                let x = inner.geo_x + dx * depth;
                let y = inner.geo_y + dy * depth;
                let floor = match self.surface_below(x, y, inner.z + 33)? {
                    CellState::MissingRegion => break,
                    CellState::NoSurface => continue,
                    CellState::Surface(floor) => floor,
                };
                if floor.height.abs_diff(inner.z) > 32 {
                    continue;
                }
                let outer = Node::new(x, y, floor);
                // Не перепрыгиваем явный запрет между соседними клетками пола.
                if depth >= 2
                    && !cells.contains(&outer)
                    && self.step(outer, dx, dy, &mut false)?.is_some()
                {
                    let lateral = if dx == 0 { inner.geo_x } else { inner.geo_y };
                    strips.push(Strip {
                        direction: (dx, dy),
                        lateral,
                        depth,
                        inner,
                        outer,
                    });
                }
                break;
            }
        }
        strips.sort_unstable_by_key(|s| (s.direction, s.lateral, s.inner));
        let mut ranked = Vec::new();
        let mut first = 0;
        while first < strips.len() {
            let mut last = first + 1;
            while last < strips.len() {
                let a = strips[last - 1];
                let b = strips[last];
                if a.direction != b.direction
                    || b.lateral != a.lateral + 1
                    || a.depth.abs_diff(b.depth) > 1
                    || a.inner.z.abs_diff(b.inner.z) > 16
                    || a.inner.geo_x.abs_diff(b.inner.geo_x) > 1
                    || a.inner.geo_y.abs_diff(b.inner.geo_y) > 1
                {
                    break;
                }
                last += 1;
            }
            let width = last - first;
            if width >= 3 {
                let strip = strips[(first + last) / 2];
                let (dx, dy) = strip.direction;
                let (inside, inner_run) = self.runway(strip.inner, -dx, -dy)?;
                let (outside, outer_run) = self.runway(strip.outer, dx, dy)?;
                if inner_run.min(outer_run) >= 6 {
                    let link = Passage {
                        start: outside,
                        end: inside,
                    };
                    ranked.push((
                        std::cmp::Reverse(inner_run.min(outer_run)),
                        std::cmp::Reverse(width),
                        strip.depth,
                        link,
                    ));
                }
            }
            first = last;
        }
        ranked.sort_by_key(|&(run, width, depth, link)| (run, width, depth, link.start));
        Ok(Some((
            cells,
            ranked
                .into_iter()
                .take(MAX_LINKS)
                .map(|(_, _, _, link)| link)
                .collect(),
        )))
    }

    // Измеряем прямой подход с каждой стороны. Команда пересечения начинается
    // и заканчивается в трёх клетках от края, не на отсутствующем слое.
    fn runway(&mut self, mut node: Node, dx: i32, dy: i32) -> Result<(Position, usize), String> {
        let mut anchor = world_position(node);
        let mut length = 0;
        for i in 1..=40 {
            let Some(next) = self.step(node, dx, dy, &mut false)? else {
                break;
            };
            if node.z.abs_diff(next.z) > CELL_SIZE as u32
                || self.step(next, -dx, -dy, &mut false)? != Some(node)
            {
                break;
            }
            node = next;
            length = i;
            if i == 3 {
                anchor = world_position(node);
            }
        }
        Ok((anchor, length))
    }

    fn options(&self, area: Option<usize>, outbound: bool) -> Vec<Passage> {
        let Some(id) = area else { return Vec::new() };
        let mut links: Vec<_> = self.passages.areas[id]
            .iter()
            .map(|&link| if outbound { link.reverse() } else { link })
            .filter(|link| !self.passages.rejected.contains(link))
            .collect();
        links.sort_by_key(|link| {
            (
                !self.passages.confirmed.contains(link),
                !self.passages.confirmed.contains(&link.reverse()),
            )
        });
        links
    }

    /// Обычные участки строятся прежним A*. Специальные отрезки не попадают
    /// в сглаживание, а подтверждение направления принадлежит исполнителю.
    pub(crate) fn route_with_passages(
        &mut self,
        from: Position,
        to: Position,
        radius: u32,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Route, String> {
        self.passages.planned.clear();
        let ordinary = self.route(from, to, radius)?;
        if !matches!(ordinary, Route::Unreachable) {
            return Ok(ordinary);
        }
        if self
            .bounds
            .is_some_and(|bounds| !bounds.contains(from) || !bounds.contains(to))
        {
            return Ok(ordinary);
        }
        let (Some(start), Some(goal)) = (self.node_at(from)?, self.node_at(to)?) else {
            return Ok(ordinary);
        };
        let outside = |nav: &Self, node| {
            nav.returnable
                .as_ref()
                .is_some_and(|map| map.get(&node).is_some_and(|&gap| gap != super::RETURN_ONLY))
        };
        let from_area = if outside(self, start) {
            None
        } else {
            self.discover(start)?
        };
        let to_area = if radius == SECTOR_RADIUS || outside(self, goal) {
            None
        } else {
            self.discover(goal)?
        };
        if from_area == to_area {
            return Ok(ordinary);
        }
        let exits = self.options(from_area, true);
        let entries = self.options(to_area, false);
        record(&format!(
            "event=passage_search origin={from:?} goal={to:?} exits={} entries={}",
            exits.len(),
            entries.len()
        ))?;
        let mut plans = Vec::new();
        for &entry in &entries {
            plans.push(vec![entry]);
        }
        for &exit in &exits {
            plans.push(vec![exit]);
            for &entry in &entries {
                plans.push(vec![exit, entry]);
            }
        }
        'candidate: for links in plans {
            let mut position = from;
            let mut points = Vec::new();
            for &link in &links {
                if !self.actors_clear(link.start, link.end) {
                    record(&format!(
                        "event=passage_occupied start={:?} end={:?}",
                        link.start, link.end
                    ))?;
                    continue 'candidate;
                }
                if !Passage::near(position, link.start) || !self.can_walk(position, link.start)? {
                    match self.route(position, link.start, 0)? {
                        Route::Found(prefix) => points.extend(prefix),
                        Route::Unreachable => continue 'candidate,
                        other => return Ok(other),
                    }
                }
                points.push(link.end);
                position = link.end;
            }
            match self.route(position, to, radius)? {
                Route::Unreachable => continue,
                Route::BudgetExceeded => return Ok(Route::BudgetExceeded),
                Route::UnknownArea => return Ok(Route::UnknownArea),
                Route::Found(suffix) => {
                    points.extend(suffix);
                    for link in &links {
                        record(&format!(
                            "event=passage_planned start={:?} end={:?} confirmed={}",
                            link.start,
                            link.end,
                            self.passages.confirmed.contains(link)
                        ))?;
                    }
                    self.passages.planned = links;
                    return Ok(Route::Found(points));
                }
            }
        }
        Ok(ordinary)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::navigation::CityBounds;

    #[test]
    #[ignore = "Нужна локальная геодата Gludin"]
    fn gludin_passages() {
        let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        let origin = [-81912, 150840, -3120];
        nav.city_sectors(
            origin,
            CityBounds {
                center: [-82000, 151000],
                radius: 4096,
            },
        )
        .unwrap();
        // Ручные пересечения из записи пункта 8 нужны только для сравнения.
        for (goal, axis, observed) in [
            ([-84401, 149606, -3127], 1, 149752),
            ([-79559, 150661, -3043], 1, 150824),
            ([-81266, 152076, -3125], 0, -81720),
        ] {
            let route = nav
                .route_with_passages(origin, goal, 80, &mut |event| {
                    println!("{event}");
                    Ok(())
                })
                .unwrap();
            let Route::Found(points) = route else {
                panic!("Нет прохода к {goal:?}")
            };
            let link = nav.passages.planned[0];
            assert!(link.start[axis].abs_diff(observed) <= 16);
            assert_eq!(link.start[axis], link.end[axis]);
            assert!(points.windows(2).any(|pair| pair == [link.start, link.end]));
            let mut last = origin;
            for waypoint in points {
                if waypoint != link.end {
                    assert!(
                        nav.can_walk(last, waypoint).unwrap(),
                        "{last:?} -> {waypoint:?}"
                    );
                }
                last = waypoint;
            }
            assert!(distance_squared(last, goal) <= 80 * 80);
            assert!(!nav.can_walk(link.start, link.end).unwrap());
            nav.record_passage(link, true);
            assert!(matches!(
                nav.route_with_passages(link.end, origin, 192, &mut |_| Ok(()))
                    .unwrap(),
                Route::Found(_)
            ));
            assert!(nav.passages.planned.is_empty() || nav.passages.planned == [link.reverse()]);
            let count = nav.passages.areas.len();
            nav.update_actors(std::iter::once(link.start));
            nav.route_with_passages(origin, goal, 80, &mut |_| Ok(()))
                .unwrap();
            assert!(!nav.passages.planned.contains(&link));
            nav.update_actors(std::iter::empty());
            nav.route_with_passages(origin, goal, 80, &mut |_| Ok(()))
                .unwrap();
            assert_eq!(nav.passages.planned, [link]);
            assert_eq!(count, nav.passages.areas.len());
            nav.record_passage(link, false);
            nav.route_with_passages(origin, goal, 80, &mut |_| Ok(()))
                .unwrap();
            assert!(!nav.passages.planned.contains(&link));
            assert!(!nav.passages.rejected.contains(&link.reverse()));
        }
    }
}
