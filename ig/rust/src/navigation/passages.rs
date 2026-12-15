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

    // Проекция на ось прохода работает и при смещении входа относительно выхода.
    pub(crate) fn contains(self, point: Position) -> bool {
        let (along, across, length) = self.project(point);
        (0.0..=length).contains(&along)
            && across.abs() <= f64::from(CELL_SIZE)
            && point[2]
                .abs_diff(self.start[2])
                .min(point[2].abs_diff(self.end[2]))
                <= 40
    }

    fn project(self, point: Position) -> (f64, f64, f64) {
        let delta = |p: Position, i: usize| f64::from(p[i]) - f64::from(self.start[i]);
        let (dx, dy) = (delta(self.end, 0), delta(self.end, 1));
        let (x, y) = (delta(point, 0), delta(point, 1));
        let length = dx.hypot(dy);
        (
            (x * dx + y * dy) / length,
            (x * dy - y * dx) / length,
            length,
        )
    }

    pub(crate) fn advanced(self, anchor: Position, point: Position) -> bool {
        self.project(point).0 - self.project(anchor).0 >= 4.0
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
    // Боковые траектории привязаны к исходной полосе, а не к радиусу вокруг двери.
    centers: HashMap<Passage, Passage>,
    confirmed: super::History<Passage, 64, 1800>,
    rejected: super::History<Passage, 32, 60>,
    pub(super) attempted: HashSet<Passage>,
    pub(super) planned: Vec<Passage>,
}

type Floor = (HashSet<Node>, Vec<Passage>);

// Оценка в единицах пути. У промежуточной точки есть цена смены команды,
// перепады высот дополнительно штрафуем за риск ухода на другой слой.
pub(super) fn route_cost(mut origin: Position, points: &[Position]) -> f64 {
    let mut cost = points.len().saturating_sub(1) as f64 * f64::from(CELL_SIZE);
    for &point in points {
        cost += (distance_squared(origin, point) as f64).sqrt()
            + f64::from(origin[2].abs_diff(point[2]));
        origin = point;
    }
    cost
}

fn passage_plans(exits: Vec<Passage>, entries: Vec<Passage>) -> Vec<Vec<Passage>> {
    let mut plans = Vec::new();
    for exit in exits {
        for &entry in &entries {
            plans.push(vec![exit, entry]);
        }
        plans.push(vec![exit]);
    }
    for entry in entries {
        plans.push(vec![entry]);
    }
    plans
}

impl Cache {
    fn known(&self, link: Passage) -> bool {
        self.confirmed.contains(&link) || self.confirmed.contains(&link.reverse())
    }

    fn center(&self, link: Passage) -> Passage {
        self.centers.get(&link).copied().unwrap_or(link)
    }

    fn variants(&self, link: Passage) -> Vec<Passage> {
        let center = self.center(link);
        let mut variants = vec![center];
        variants.extend(
            self.centers
                .iter()
                .filter_map(|(&side, &root)| (root == center).then_some(side)),
        );
        variants
    }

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
    // При старте в комнате таблица возврата описывает только её пол.
    // Большую городскую область не исследуем повторно.
    #[cfg(test)]
    pub(crate) fn initial_exits(&mut self, position: Position) -> Result<Vec<Passage>, String> {
        Ok(self.starting_room(position)?.0)
    }

    pub(crate) fn starting_room(
        &mut self,
        position: Position,
    ) -> Result<(Vec<Passage>, Vec<u32>), String> {
        if self.returnable.as_ref().is_none_or(|map| {
            map.values()
                .filter(|&&gap| gap != super::RETURN_ONLY)
                .nth(MAX_AREA)
                .is_some()
        }) {
            return Ok(Default::default());
        }
        let Some(node) = self.node_at(position)? else {
            return Ok(Default::default());
        };
        let Some(area) = self.discover(node)? else {
            return Ok(Default::default());
        };
        let mut exits = Vec::new();
        let mut closed = Vec::new();
        // Статусы нужно собрать до фильтрации, иначе закрытая комната
        // неотличима от обычного старта на улице.
        let available = self.options(Some(area), true);
        for index in 0..self.passages.areas[area].len() {
            let exit = self.passages.areas[area][index].reverse();
            if let Some(other) = self.node_at(exit.end)? {
                if self
                    .returnable
                    .as_ref()
                    .and_then(|map| map.get(&other))
                    .is_none_or(|&gap| gap == super::RETURN_ONLY)
                {
                    let center = self.passages.center(exit);
                    if let Some(id) = self
                        .doors
                        .closed(exit.start, exit.end)
                        .or_else(|| self.doors.closed(center.start, center.end))
                    {
                        closed.push(id);
                    } else if available.contains(&exit) {
                        exits.push(exit);
                    }
                }
            }
        }
        exits.sort_by_key(|exit| available.iter().position(|candidate| candidate == exit));
        closed.sort_unstable();
        closed.dedup();
        Ok((exits, closed))
    }

    // В отличие от старта в изолированной комнате сохраняем карту возврата
    // всего города. Выход должен вести обратно на её проходимую часть.
    #[cfg(any(windows, test))]
    pub(crate) fn street_exit(&mut self, from: Position) -> Result<Option<Passage>, String> {
        if self.on_city_floor(from)? {
            return Ok(None);
        }
        let Some(node) = self.node_at(from)? else {
            return Ok(None);
        };
        let area = self.discover(node)?;
        for link in self.options(area, true) {
            if self.on_city_floor(link.end)? && self.actors_clear(link.start, link.end) {
                return Ok(Some(link));
            }
        }
        Ok(None)
    }

    pub(crate) fn route_to_exit(
        &mut self,
        from: Position,
        to: Position,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Route, String> {
        self.passages.planned.clear();
        let Some(node) = self.node_at(from)? else {
            return Ok(Route::Unreachable);
        };
        let area = self.passages.cells.get(&node).copied();
        let Some(exit) = self
            .options(area, true)
            .into_iter()
            .find(|exit| exit.end == to)
        else {
            return Ok(Route::Unreachable);
        };
        let route = self.via_passages(from, to, 0, &[exit], record)?;
        if matches!(route, Route::Found(_)) {
            self.passages.planned.push(exit);
            self.log_passages(record)?;
        }
        Ok(route)
    }

    pub(crate) fn passage_landing(
        &mut self,
        position: Position,
        end: Position,
        initial: bool,
    ) -> Result<bool, String> {
        if !initial {
            return self.clear_to_target(position, end);
        }
        // На улице до пересчёта районов проверяем пол без границы стартовой комнаты.
        let room = self.returnable.take();
        let result = self.clear_to_target(position, end);
        self.returnable = room;
        result
    }

    #[cfg(any(windows, test))]
    pub(crate) fn rebuild_sectors(
        &mut self,
        position: Position,
        bounds: super::CityBounds,
    ) -> Result<Vec<Position>, String> {
        self.passages.planned.clear();
        let cache = std::mem::take(&mut self.passages);
        let sectors = self.city_sectors(position, bounds);
        self.passages = cache;
        sectors
    }

    pub(crate) fn rejected_in_attempt(&self, link: Passage) -> bool {
        self.passages.attempted.contains(&link)
    }

    // Только для первой попытки посещения. Выход из помещения остаётся
    // доступен даже при отказе на той же двери в обратном направлении.
    pub(crate) fn deferred_entry(&self) -> Option<Passage> {
        self.passages.planned.last().copied().filter(|link| {
            self.passages.rejected.contains(link)
                && self.passages.areas.iter().any(|area| area.contains(link))
        })
    }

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

    pub(crate) fn reject_passage(
        &mut self,
        link: Passage,
        position: Position,
        stalled: bool,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        let (along, across, length) = link.project(position);
        let variants = self.passages.variants(link);
        let repeated = variants
            .iter()
            .any(|other| *other != link && self.passages.attempted.contains(other));
        // Отвод вдоль фасада или остановка у порога после подхода.
        // Короткая поправка у старта оставляет шанс смещённому входу.
        let diverted = across.abs() >= 96.0;
        let threshold = stalled && across.abs() <= 16.0 && along >= 32.0 && along <= length / 2.0;
        if variants.len() > 1 && (diverted || threshold || repeated) {
            let reason = if diverted {
                "diverted"
            } else if threshold {
                "threshold"
            } else {
                "repeated"
            };
            record(&format!(
                "event=passage_group_rejected reason={reason} variants={} start={:?} end={:?}",
                variants.len(),
                link.start,
                link.end
            ))?;
            for variant in variants {
                self.record_passage(variant, false);
            }
        } else {
            self.record_passage(link, false);
        }
        Ok(())
    }

    pub(crate) fn record_passage(&mut self, link: Passage, success: bool) {
        if success {
            self.passages.confirmed.insert(link);
            for variant in self.passages.variants(link) {
                self.passages.rejected.remove(&variant);
                self.passages.attempted.remove(&variant);
            }
        } else {
            self.passages.confirmed.remove(&link);
            self.passages.rejected.insert(link);
            self.passages.attempted.insert(link);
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
        let mut alternatives = Vec::new();
        let mut centers = Vec::new();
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
                    // На косом пороге соседние лучи заканчиваются на разной глубине.
                    // Пробуем смещения только внутри той же непрерывной полосы.
                    let offset = (width / 3).clamp(1, 3);
                    let middle = (first + last) / 2;
                    // Нормаль к наклонной границе. Обе площадки проверяем
                    // диагональными шагами с двусторонним запасом.
                    let low = strips[middle - offset];
                    let high = strips[middle + offset];
                    let depth_axis = |n: Node| if dx == 0 { n.geo_y } else { n.geo_x };
                    let slope = (depth_axis(high.inner) - depth_axis(low.inner)).signum();
                    if slope != 0
                        && slope == (depth_axis(high.outer) - depth_axis(low.outer)).signum()
                    {
                        let (sx, sy) = (dx - slope * dy, dy - slope * dx);
                        let (outer, inner) = if sx + sy < dx + dy {
                            (low.outer, high.inner)
                        } else {
                            (high.outer, low.inner)
                        };
                        let (start, a) = self.runway(outer, sx, sy)?;
                        let (end, b) = self.runway(inner, -sx, -sy)?;
                        if a.min(b) >= 6 && start[2].abs_diff(end[2]) <= 32 {
                            alternatives.push(Passage { start, end });
                        }
                    }
                    let mut sides = Vec::new();
                    for side in [strips[middle - offset], strips[middle + offset]] {
                        let (start, a) = self.runway(side.outer, dx, dy)?;
                        let (end, b) = self.runway(side.inner, -dx, -dy)?;
                        if a.min(b) >= 6 {
                            sides.push(Passage { start, end });
                        }
                    }
                    if let [left, right] = sides.as_slice() {
                        let axis = usize::from(dx == 0);
                        if left.start[axis] != right.start[axis]
                            && left.end[axis] != right.end[axis]
                        {
                            for (a, b) in [(*left, *right), (*right, *left)] {
                                if a.start[axis].abs_diff(b.end[axis]) >= 6 * CELL_SIZE as u32
                                    && a.start[2].abs_diff(b.end[2]) <= 32
                                {
                                    alternatives.push(Passage {
                                        start: a.start,
                                        end: b.end,
                                    });
                                }
                            }
                        }
                    }
                    // У глубокого прямого разрыва на одном уровне боковые
                    // лучи часто описывают то же самое закрытое полотно.
                    if width >= 5 && (strip.depth <= 6 || inside[2] != outside[2]) {
                        alternatives.extend(sides);
                    }
                    centers.resize(alternatives.len(), link);
                }
            }
            first = last;
        }
        ranked.sort_by_key(|&(run, width, depth, link)| (run, width, depth, link.start));
        let mut links: Vec<_> = ranked
            .into_iter()
            .take(MAX_LINKS)
            .map(|(_, _, _, link)| link)
            .collect();
        for (side, center) in alternatives.into_iter().zip(centers).take(4) {
            if side != center && !links.contains(&side) {
                self.passages.centers.insert(side, center);
                self.passages
                    .centers
                    .insert(side.reverse(), center.reverse());
                links.push(side);
            }
        }
        Ok(Some((cells, links)))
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
        // Когда все известные входы закрыты, не подменяем их догадкой о разрыве стены.
        // Для выхода из комнаты сохраняем незарегистрированные варианты.
        let mut closed_entry = None;
        if !outbound {
            for link in &self.passages.areas[id] {
                if let Some(door) = self.doors.crossing(link.start, link.end, false) {
                    if self.doors.closed(link.start, link.end).is_none() {
                        closed_entry = None;
                        break;
                    }
                    closed_entry = Some(door);
                }
            }
        }
        let mut links: Vec<_> = self.passages.areas[id]
            .iter()
            .map(|&link| if outbound { link.reverse() } else { link })
            .filter(|link| {
                let center = self.passages.center(*link);
                if !self.doors.clear(link.start, link.end)
                    || !self.doors.clear(center.start, center.end)
                {
                    return false;
                }
                if let Some(door) = closed_entry {
                    if !self.passages.confirmed.contains(link)
                        && !self.passages.confirmed.contains(&link.reverse())
                    {
                        self.doors.record_blocker(door);
                        return false;
                    }
                }
                true
            })
            .filter(|link| {
                !self.passages.attempted.contains(link) && !self.passages.rejected.contains(link)
            })
            .collect();
        links.sort_by_key(|link| {
            (
                !self.passages.confirmed.contains(link),
                !self.passages.confirmed.contains(&link.reverse()),
                !self.passages.attempted.iter().any(|old| {
                    distance_squared(old.start, link.start) <= 96 * 96
                        && distance_squared(old.end, link.end) <= 96 * 96
                }),
            )
        });
        links
    }

    // При наличии готового пути проверяем только известные переходы.
    // Это не запускает обследование пола для каждого встреченного NPC.
    pub(crate) fn route_with_known_passages(
        &mut self,
        from: Position,
        to: Position,
        radius: u32,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Route, String> {
        self.passages.planned.clear();
        self.passages.confirmed.expire();
        self.passages.rejected.expire();
        self.repeated_failures.expire();
        if let Some(route) = self.reuse_route(from, to, radius)? {
            record(&format!(
                "event=route_cache_hit origin={from:?} goal={to:?} search_saved=1"
            ))?;
            return Ok(route);
        }
        let mut ordinary = self.route(from, to, radius)?;
        // В Gludin короткий путь мог уходить под улицу и возвращаться
        // наверх. Оставляем его резервным, если по верхнему слою не пройти.
        let floor = from[2].min(to[2]).saturating_sub(80);
        if self.bounds.is_some()
            && from[2].abs_diff(to[2]) <= 64
            && matches!(&ordinary, Route::Found(points) if points.iter().any(|point| point[2] < floor))
        {
            let previous = self.obstructions.clone();
            if let Some(area) = self.obstructions.last_mut() {
                area.radius = area.radius.max(64);
            }
            self.preferred_floor = Some(floor);
            let upper = self.route(from, to, radius);
            self.preferred_floor = None;
            let recovering_from_stall = !previous.is_empty();
            let widened = std::mem::replace(&mut self.obstructions, previous);
            if let Route::Found(points) = upper? {
                // После коррекции у спуска лучше вернуться на улицу до того,
                // как Pawn окажется на слое без обратного ребра.
                let recovering = recovering_from_stall
                    || !self.blocked.is_empty()
                    || self
                        .node_at(from)?
                        .is_some_and(|node| self.difficult_area(node));
                if !Self::excessive_detour(from, to, &points)
                    || (recovering
                        && radius != SECTOR_RADIUS
                        && route_cost(from, &points) <= 6000.0)
                {
                    record(&format!(
                        "event=route_floor_preferred min_z={floor} avoided={:?}",
                        widened.last().map(|area| (area.center, area.radius))
                    ))?;
                    self.obstructions = widened;
                    ordinary = Route::Found(points);
                }
            }
        }
        let Route::Found(points) = &ordinary else {
            return Ok(ordinary);
        };
        if points.is_empty() || self.passages.confirmed.is_empty() {
            return Ok(ordinary);
        }
        let (Some(start), Some(goal)) = (self.node_at(from)?, self.node_at(to)?) else {
            return Ok(ordinary);
        };
        let origin_area = self.passages.cells.get(&start).copied();
        let target_area = self.passages.cells.get(&goal).copied();
        if origin_area == target_area {
            return Ok(ordinary);
        }

        let known = |link: &Passage| self.passages.known(*link);
        let exits: Vec<_> = self
            .options(origin_area, true)
            .into_iter()
            .filter(known)
            .collect();
        let entries: Vec<_> = self
            .options(target_area, false)
            .into_iter()
            .filter(known)
            .collect();
        if exits.is_empty() && entries.is_empty() {
            return Ok(ordinary);
        }
        let plans = passage_plans(exits, entries);
        let ordinary_cost = route_cost(from, points);
        let mut best_cost = ordinary_cost;
        let mut best = ordinary;
        for links in plans {
            // До первого прохода придётся дойти даже по идеальной прямой.
            if !Passage::near(from, links[0].start)
                && (distance_squared(from, links[0].start) as f64).sqrt() >= best_cost
            {
                continue;
            }
            let Route::Found(candidate) = self.via_passages(from, to, radius, &links, record)?
            else {
                continue;
            };
            // Обратный проход ещё требует подтверждения, но не штрафуем
            // знакомый вход как полностью неизвестный разрыв карты.
            let unverified = links
                .iter()
                .filter(|link| !self.passages.known(**link))
                .count();
            let cost = route_cost(from, &candidate) + unverified as f64 * f64::from(4 * CELL_SIZE);
            record(&format!(
                "event=passage_compare ordinary_cost={ordinary_cost:.1} candidate_cost={cost:.1} unverified={unverified} links={links:?}"
            ))?;
            if cost < best_cost {
                best_cost = cost;
                best = Route::Found(candidate);
                self.passages.planned = links;
            }
        }
        self.log_passages(record)?;
        Ok(best)
    }

    fn via_passages(
        &mut self,
        from: Position,
        to: Position,
        radius: u32,
        links: &[Passage],
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Route, String> {
        let mut position = from;
        let mut points = Vec::new();
        for &link in links {
            if !self.actors_clear(link.start, link.end) {
                record(&format!(
                    "event=passage_occupied start={:?} end={:?}",
                    link.start, link.end
                ))?;
                return Ok(Route::Unreachable);
            }
            if !Passage::near(position, link.start) || !self.can_walk(position, link.start)? {
                match self.route(position, link.start, 0)? {
                    Route::Found(prefix) => points.extend(prefix),
                    other => return Ok(other),
                }
            }
            points.push(link.end);
            position = link.end;
        }
        if position == to && radius == 0 {
            return Ok(Route::Found(points));
        }
        match self.route(position, to, radius)? {
            Route::Found(suffix) => {
                points.extend(suffix);
                Ok(Route::Found(points))
            }
            other => Ok(other),
        }
    }

    fn log_passages(
        &self,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        for link in &self.passages.planned {
            record(&format!(
                "event=passage_planned start={:?} end={:?} confirmed={} reverse_confirmed={}",
                link.start,
                link.end,
                self.passages.confirmed.contains(link),
                self.passages.confirmed.contains(&link.reverse())
            ))?;
        }
        Ok(())
    }

    pub(crate) fn crosses_door(&self, from: Position, to: Position) -> bool {
        let crosses = |a, b| self.doors.crossing(a, b, false).is_some();
        crosses(from, to)
            || self.passage_to(to).is_some_and(|link| {
                let center = self.passages.center(link);
                crosses(link.start, link.end) || crosses(center.start, center.end)
            })
    }

    // Проверяем только оставшуюся часть пути. У бокового прохода закрытая
    // центральная створка запрещает и смещённую траекторию той же полосы.
    pub(crate) fn blocking_door(&self, mut from: Position, points: &[Position]) -> Option<u32> {
        for &point in points {
            if let Some(id) = self.doors.closed(from, point) {
                return Some(id);
            }
            if let Some(link) = self.passage_to(point) {
                let center = self.passages.center(link);
                if let Some(id) = self
                    .doors
                    .closed(link.start, link.end)
                    .or_else(|| self.doors.closed(center.start, center.end))
                {
                    return Some(id);
                }
            }
            from = point;
        }
        None
    }

    // После открытия пересчитываем область возврата между целями. Не переносим
    // начало обхода внутрь здания, пока Pawn ещё не вернулся на улицу.
    pub(crate) fn invalidate_doors(&mut self, position: Position) -> Result<(), String> {
        if let Some(bounds) = self.bounds {
            let routes = std::mem::take(&mut self.routes);
            let backups = std::mem::take(&mut self.sector_backups);
            let result = self.rebuild_sectors(position, bounds);
            self.routes = routes;
            self.sector_backups = backups;
            result?;
        }
        Ok(())
    }

    pub(crate) fn route_with_passages(
        &mut self,
        from: Position,
        to: Position,
        radius: u32,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Route, String> {
        self.doors.begin_search();
        let start = std::time::Instant::now();
        let count = self.obstructions.len();
        self.expire_obstruction();
        if count > self.obstructions.len() {
            record(&format!(
                "event=route_obstacle_expired count={}",
                count - self.obstructions.len()
            ))?;
        }
        let route = self.plan_with_history(from, to, radius, record)?;
        if let Some(id) = self.doors.blocker() {
            record(&format!("event=door_crossing_blocked door_id={id}"))?;
            if matches!(route, Route::Found(_)) {
                record(&format!("event=door_alternative_found door_id={id}"))?;
            }
        }
        record(&format!(
            "event=navigation_stats elapsed_us={} {}",
            start.elapsed().as_micros(),
            self.tiles.stats()
        ))?;
        Ok(route)
    }

    fn plan_with_history(
        &mut self,
        from: Position,
        to: Position,
        radius: u32,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Route, String> {
        let route = self.plan_with_passages(from, to, radius, record)?;
        if !matches!(route, Route::Unreachable)
            || (self.repeated_failures.is_empty()
                && !self
                    .passages
                    .rejected
                    .has_other_than(&self.passages.attempted))
        {
            return Ok(route);
        }
        // Сохраняем отказы текущего подхода, снимаем только исторические запреты.
        record("event=route_cache_retry")?;
        let doors = std::mem::take(&mut self.passages.rejected);
        self.ignore_history = true;
        let retry = self.plan_with_passages(from, to, radius, record);
        self.passages.rejected = doors;
        self.ignore_history = matches!(retry, Ok(Route::Found(_)));
        retry
    }

    fn plan_with_passages(
        &mut self,
        from: Position,
        to: Position,
        radius: u32,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Route, String> {
        let ordinary = self.route_with_known_passages(from, to, radius, record)?;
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
        // Сначала проверяем основные входы. До входа, через него и
        // от выхода к цели нельзя пройти короче прямых отрезков.
        let mut plans = passage_plans(exits, entries);
        plans.sort_by_key(|links| {
            let side = links.iter().any(|&link| {
                self.passages.center(link) != link && !self.passages.confirmed.contains(&link)
            });
            let unknown = !self.passages.known(links[0]);
            (unknown, side, distance_squared(from, links[0].start))
        });
        let mut best_cost = f64::INFINITY;
        let mut best = ordinary;
        let mut evaluated = HashSet::new();
        for links in plans {
            let first = links[0];
            let direct = |a, b| (distance_squared(a, b) as f64).sqrt();
            let approach = if Passage::near(from, first.start) {
                direct(from, first.end)
            } else {
                direct(from, first.start) + direct(first.start, first.end)
            };
            let remaining = (direct(first.end, to) - f64::from(radius)).max(0.0);
            if approach + remaining >= best_cost {
                continue;
            }
            // План содержит выход, вход или оба перехода.
            let group = (
                self.passages.center(first),
                links.get(1).map(|&link| self.passages.center(link)),
            );
            if evaluated.contains(&group) {
                continue;
            }
            match self.via_passages(from, to, radius, &links, record)? {
                Route::Unreachable => continue,
                Route::Found(points) => {
                    let cost = route_cost(from, &points)
                        + links
                            .iter()
                            .filter(|link| !self.passages.known(**link))
                            .count() as f64
                            * f64::from(4 * CELL_SIZE);
                    record(&format!(
                        "event=passage_candidate cost={cost:.1} links={links:?}"
                    ))?;
                    evaluated.insert(group);
                    if cost < best_cost {
                        best_cost = cost;
                        self.passages.planned = links;
                        best = Route::Found(points);
                    }
                }
                other => {
                    // Пропуск карты у другого кандидата не отменяет проверенный путь.
                    if best == Route::Unreachable {
                        best = other;
                    }
                }
            }
        }
        self.log_passages(record)?;
        Ok(best)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::navigation::CityBounds;

    #[test]
    #[ignore = "Нужна локальная геодата Gludin"]
    fn kalis_0_2_54_ranks_entrances_and_groups_rejections() {
        let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        nav.city_sectors(
            [-83448, 154568, -3168],
            CityBounds {
                center: [-82000, 151000],
                radius: 4096,
            },
        )
        .unwrap();
        nav.update_actors(std::iter::once([-83943, 153704, -3178]));
        let origin = [-83909, 153757, -3178];
        let goal = [-84276, 153321, -3161];
        let plan = |nav: &mut Navigator| {
            nav.route_with_passages(origin, goal, 80, &mut |_| Ok(()))
                .unwrap()
        };
        let Route::Found(first) = plan(&mut nav) else {
            panic!("Нет пути к Kalis")
        };
        let nearest = nav.passages.planned[0];
        assert_eq!(nearest.start, [-83880, 153656, -3168]);
        assert_eq!(first[0], nearest.start);
        // В записи до этой двери не дошли. Моделируем отказ для проверки остальных.
        nav.record_passage(nearest, false);
        for (start, stop, reason) in [
            (
                [-83912, 153000, -3168],
                [-83912, 153053, -3164],
                "threshold",
            ),
            ([-84456, 153496, -3168], [-84440, 153054, -3178], "diverted"),
        ] {
            assert!(matches!(plan(&mut nav), Route::Found(_)));
            let link = nav.passages.planned[0];
            assert_eq!(link.start, start);
            let mut messages = Vec::new();
            nav.reject_passage(link, stop, true, &mut |event| {
                messages.push(event.to_string());
                Ok(())
            })
            .unwrap();
            assert!(messages[0].contains(&format!("reason={reason} variants=3")));
            assert!(!nav.rejected_in_attempt(link.reverse()));
        }
        assert_eq!(plan(&mut nav), Route::Unreachable);
        nav.reset_obstacles();
        assert!(matches!(plan(&mut nav), Route::Found(_)));
        assert_eq!(nav.deferred_entry(), Some(nearest));
        nav.record_passage(nearest, true);
        assert!(nav.deferred_entry().is_none());
    }

    #[test]
    fn small_correction_keeps_a_side_attempt_and_reverse_direction() {
        let mut nav = Navigator::new(std::env::temp_dir());
        let center = Passage {
            start: [0, 0, 0],
            end: [0, 160, 0],
        };
        let side = Passage {
            start: [32, 0, 0],
            end: [32, 160, 0],
        };
        nav.passages.centers.insert(side, center);
        nav.passages
            .centers
            .insert(side.reverse(), center.reverse());
        nav.reject_passage(center, [1, 4, 0], false, &mut |_| Ok(()))
            .unwrap();
        assert!(!nav.rejected_in_attempt(side));
        nav.reject_passage(side, [33, 4, 0], false, &mut |_| Ok(()))
            .unwrap();
        assert!(nav.rejected_in_attempt(side));
        assert!(!nav.rejected_in_attempt(center.reverse()));
        nav.record_passage(side, true);
        assert!(!nav.rejected_in_attempt(center));
        assert!(!nav.passages.rejected.contains(&center));
    }

    #[test]
    fn route_comparison_penalizes_turns_and_height_changes() {
        let start = [0, 0, 0];
        let end = [160, 0, 0];
        let direct = route_cost(start, &[end]);
        let turn = route_cost(start, &[[80, 16, 0], end]);
        let slope = route_cost(start, &[[80, 0, 16], end]);
        assert!(direct < turn);
        assert!(turn < slope);
    }

    #[test]
    #[ignore = "Нужна локальная геодата Gludin"]
    fn guild_sector_of_0_2_58_avoids_the_lower_layer() {
        let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        let sectors = nav
            .city_sectors(
                [-83976, 150920, -3120],
                CityBounds {
                    center: [-82000, 151000],
                    radius: 4096,
                },
            )
            .unwrap();
        let start = [-84662, 149921, -3127];
        let nearest = *sectors
            .iter()
            .min_by_key(|&&p| distance_squared(start, p))
            .unwrap();
        assert!(nearest[2] >= -3200, "{nearest:?}");
        assert!(!sectors.contains(&[-84648, 149736, -3240]));
    }

    #[test]
    #[ignore = "Нужна локальная геодата Gludin"]
    fn guild_exit_of_0_2_50_beats_the_long_one_way_detour() {
        let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        nav.city_sectors(
            [-82632, 151032, -3120],
            CityBounds {
                center: [-82000, 151000],
                radius: 4096,
            },
        )
        .unwrap();
        nav.route_with_passages(
            [-83479, 149458, -3120],
            [-84401, 149606, -3127],
            80,
            &mut |_| Ok(()),
        )
        .unwrap();
        let entrance = nav.passages.planned[0];
        let from = [-84662, 149921, -3127];
        let to = [-84520, 150712, -3120];
        let Route::Found(detour) = nav.route(from, to, 80).unwrap() else {
            panic!()
        };
        assert!(route_cost(from, &detour) > 7500.0);
        nav.record_passage(entrance, true);
        nav.reset_obstacles();
        let Route::Found(points) = nav
            .route_with_passages(from, to, 80, &mut |event| {
                println!("{event}");
                Ok(())
            })
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(nav.passages.planned, [entrance.reverse()]);
        assert!(points.starts_with(&[entrance.end, entrance.start]));
        assert!(route_cost(from, &points) < 2100.0);
        let mut previous = from;
        for &point in &points {
            if point != entrance.start {
                assert!(nav.can_walk(previous, point).unwrap());
            }
            previous = point;
        }
        assert!(distance_squared(*points.last().unwrap(), to) <= 80 * 80);
        assert!(!nav.passages.confirmed.contains(&entrance.reverse()));
        nav.update_actors(std::iter::once(entrance.start));
        assert_eq!(
            nav.route_with_passages(from, to, 80, &mut |_| Ok(()))
                .unwrap(),
            Route::Found(detour.clone())
        );
        assert!(!nav.has_passages());
        nav.update_actors(std::iter::empty());
        nav.record_passage(entrance.reverse(), false);
        assert_eq!(
            nav.route_with_passages(from, to, 80, &mut |_| Ok(()))
                .unwrap(),
            Route::Found(detour)
        );
        assert!(nav.passages.confirmed.contains(&entrance));
    }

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
