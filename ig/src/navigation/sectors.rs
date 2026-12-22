//! Расчёт районных точек и области, из которой возможен возврат.
use super::{
    passages, world_position, world_x, world_y, CellState, CityBounds, Navigator, Node, CELL_SIZE,
    DIRECTIONS, FLAG_ALL, MAX_CLIMB, MAX_DROP, MAX_EXPANDED, OPEN_STEPS, RETURN_ONLY,
};
use crate::world::{distance_squared, Position};
use std::collections::{HashMap, HashSet};
use std::time::Instant;

const SIDE: i32 = 640;
#[cfg(any(test, windows))]
#[path = "safety.rs"]
mod safety;

impl Navigator {
    /// До начала обхода выбираем опорную клетку в каждом доступном секторе.
    /// Временные препятствия учитываем позже, при прокладке пути к ней.
    #[cfg(any(windows, test))]
    pub(crate) fn city_sectors(
        &mut self,
        start: Position,
        bounds: CityBounds,
    ) -> Result<Vec<Position>, String> {
        use std::collections::BTreeMap;

        if !bounds.contains(start) || bounds.radius == 0 || bounds.radius > 4096 {
            return Err(
                "ERR-IG-034: проверьте границы города и начальную позицию персонажа".into(),
            );
        }
        let origin = self
            .node_at(start)?
            .ok_or("ERR-IG-034: нет стартового слоя города")?;
        if self
            .bounds
            .is_some_and(|old| old.center != bounds.center || old.radius != bounds.radius)
        {
            self.corridors = Default::default();
        }
        self.bounds = Some(bounds);
        self.passages = passages::Cache::default();
        self.routes = Default::default();
        self.ignore_history = false;
        self.obstructions.clear();
        self.sector_obstacles.clear();
        self.blocked.clear();
        self.previous_failures.clear();
        // Перестройка районов после события двери не отменяет наблюдения о рельефе.
        self.recent_stalls.expire();
        self.difficult_areas.expire();
        self.repeated_failures.clear();
        self.sector_backups.clear();
        self.sector_nodes.clear();
        self.returnable = None;
        // Сначала обходим входящие рёбра. Направления NSWE и пределы
        // перепада высот асимметричны: спуск может не иметь обратного пути.
        let mut returnable = HashMap::from([(origin, RETURN_ONLY)]);
        let mut reverse = vec![origin];
        while let Some(node) = reverse.pop() {
            for &(dx, dy) in &DIRECTIONS[..4] {
                let x = node.geo_x - dx;
                let y = node.geo_y - dy;
                if !bounds.contains([world_x(x), world_y(y), node.z]) {
                    continue;
                }
                let mut ceiling = node.z + MAX_DROP + 1;
                loop {
                    let surface = match self.surface_below(x, y, ceiling)? {
                        CellState::MissingRegion => {
                            return Err("ERR-IG-034: не хватает региона геодаты города".into())
                        }
                        CellState::NoSurface => break,
                        CellState::Surface(surface) => surface,
                    };
                    if surface.height >= ceiling || surface.height <= node.z - MAX_CLIMB {
                        break;
                    }
                    ceiling = surface.height;
                    let predecessor = Node::new(x, y, surface);
                    if !returnable.contains_key(&predecessor)
                        && self.step(predecessor, dx, dy, &mut false)? == Some(node)
                    {
                        if returnable.len() >= MAX_EXPANDED {
                            return Err("ERR-IG-035: слишком много слоёв в области обхода".into());
                        }
                        returnable.insert(predecessor, RETURN_ONLY);
                        reverse.push(predecessor);
                    }
                }
            }
        }
        returnable.insert(origin, OPEN_STEPS);
        self.returnable = Some(returnable);
        let mut sectors = BTreeMap::new();
        let min_x = bounds.center[0] - bounds.radius as i32;
        let min_y = bounds.center[1] - bounds.radius as i32;
        let mut pending = vec![origin];
        let mut edges = std::collections::VecDeque::new();
        while let Some(node) = pending.pop() {
            let mut boundary = false;
            for &(dx, dy) in &DIRECTIONS[..4] {
                let mut missing = false;
                if let Some(next) = self.step(node, dx, dy, &mut missing)? {
                    boundary |= node.z.abs_diff(next.z) > CELL_SIZE as u32;
                    // step уже проверил принадлежность области возврата.
                    // Отмечаем прямой обход в той же таблице без второго множества.
                    let gap = self.returnable.as_mut().unwrap().get_mut(&next).unwrap();
                    if *gap == RETURN_ONLY {
                        *gap = OPEN_STEPS;
                        pending.push(next);
                    }
                } else if missing {
                    return Err("ERR-IG-034: не хватает региона геодаты для обхода города".into());
                } else {
                    boundary = true;
                }
            }
            if boundary {
                self.returnable.as_mut().unwrap().insert(node, 0);
                edges.push_back((node, 0));
            }
        }
        // Одна волна от всех границ вместо проверки окрестности каждой клетки.
        // Шаги по четырём сторонам дают оценку по сетке, не радиус модели.
        while let Some((node, depth)) = edges.pop_front() {
            let distance = depth + 1;
            if distance >= OPEN_STEPS {
                continue;
            }
            for &(dx, dy) in &DIRECTIONS[..4] {
                if let Some(next) = self.step(node, dx, dy, &mut false)? {
                    let gap = self.returnable.as_mut().unwrap().get_mut(&next).unwrap();
                    if distance < *gap {
                        *gap = distance;
                        edges.push_back((next, distance));
                    }
                }
            }
        }
        let street: HashSet<_> = self
            .returnable
            .as_ref()
            .unwrap()
            .iter()
            .filter(|(node, gap)| **gap != RETURN_ONLY && node.z.abs_diff(origin.z) <= 48)
            .map(|(node, _)| (node.geo_x, node.geo_y))
            .collect();
        for (&node, &gap) in self.returnable.as_ref().unwrap() {
            if gap == RETURN_ONLY {
                continue;
            }
            let point = world_position(node);
            // Индексируем также нижние этажи. Для запасной площадки
            // уровень выбирается относительно района, а не места старта.
            let key = [
                (point[0] - min_x).div_euclid(SIDE),
                (point[1] - min_y).div_euclid(SIDE),
            ];
            self.sector_nodes.entry(key).or_default().push(node);
            // Не ставим обзорную точку под доступным полом стартового уровня.
            // Это ограничение выбора района, по другим этажам всё ещё можно идти к NPC.
            if node.z < origin.z - 80 && street.contains(&(node.geo_x, node.geo_y)) {
                continue;
            }
            if bounds.contains(point) {
                let x = (point[0] - min_x) / SIDE;
                let y = (point[1] - min_y) / SIDE;
                let center = [
                    min_x + x * SIDE + SIDE / 2,
                    min_y + y * SIDE + SIDE / 2,
                    point[2],
                ];
                // Сохраняем кандидата в каждой четверти. Предпочитаем открытые
                // клетки рядом с уровнем старта, но не запрещаем другие этажи.
                let quarter =
                    usize::from(point[0] >= center[0]) + 2 * usize::from(point[1] >= center[1]);
                let corner = [
                    center[0] + (quarter as i32 % 2 * 2 - 1) * SIDE / 4,
                    center[1] + (quarter as i32 / 2 * 2 - 1) * SIDE / 4,
                    point[2],
                ];
                let height = u128::from(point[2].abs_diff(origin.z).min(256));
                let walls = u128::from((FLAG_ALL & !node.nswe).count_ones());
                let penalty =
                    // Для обзорной точки предпочитаем уровень старта во всём секторе.
                    // При отсутствии альтернативы нижний этаж остаётся доступен.
                    u128::from(height > 80) * 640 * 640
                    + height.pow(2) + walls * 64 * 64 + u128::from(OPEN_STEPS - gap) * 64 * 64;
                let candidates = sectors.entry((x, y)).or_insert([None; 5]);
                for (index, reference) in [(0, center), (quarter + 1, corner)] {
                    let score = (distance_squared(point, reference) + penalty, point);
                    if candidates[index].is_none_or(|best| score < best) {
                        candidates[index] = Some(score);
                    }
                }
            }
        }
        let mut points = Vec::with_capacity(sectors.len());
        for candidates in sectors.into_values() {
            let (_, primary) = candidates[0].expect("У района есть хотя бы одна клетка");
            let mut backups: Vec<_> = candidates[1..]
                .iter()
                .flatten()
                .filter(|(_, point)| distance_squared(*point, primary) >= 192 * 192)
                .filter(|(_, point)| point[2] >= primary[2] - 80)
                .copied()
                .collect();
            backups.sort_unstable();
            let mut previous = primary;
            for (_, point) in backups {
                if distance_squared(previous, point) >= 192 * 192 {
                    self.sector_backups.insert(previous, point);
                    previous = point;
                }
            }
            points.push(primary);
        }
        Ok(points)
    }

    #[cfg(test)]
    pub(crate) fn take_sector_backup(&mut self, primary: Position) -> Option<Position> {
        let backup = self.sector_backups.remove(&primary)?;
        self.save_sector_obstacles(backup);
        Some(backup)
    }

    pub(crate) fn save_sector_obstacles(&mut self, backup: Position) {
        let now = Instant::now();
        self.sector_obstacles.retain(|_, areas| {
            areas.retain(|area| now < area.until);
            !areas.is_empty()
        });
        if !self.obstructions.is_empty() {
            self.sector_obstacles
                .insert(backup, self.obstructions.clone());
        }
    }

    pub(crate) fn same_sector(&self, primary: Position, actual: Position) -> bool {
        self.bounds.is_some_and(|bounds| {
            bounds.contains(actual)
                && (0..2).all(|axis| {
                    let min = bounds.center[axis] - bounds.radius as i32;
                    (primary[axis] - min).div_euclid(SIDE) == (actual[axis] - min).div_euclid(SIDE)
                })
        })
    }

    // У района сохраняется исходная опора. После отказа заново рассматриваем
    // клетки области возврата, включая те, которых нет в четырёх резервах.
    #[cfg(test)]
    pub(crate) fn sector_alternative(
        &mut self,
        from: Position,
        primary: Position,
        tried: &[Position],
    ) -> Result<Option<Position>, String> {
        Ok(self
            .sector_candidates(from, primary, tried, 1, false)?
            .first()
            .copied())
    }

    pub(crate) fn sector_candidates(
        &mut self,
        from: Position,
        primary: Position,
        tried: &[Position],
        limit: usize,
        expanded: bool,
    ) -> Result<Vec<Position>, String> {
        let Some(bounds) = self.bounds else {
            return Ok(Vec::new());
        };
        let min = bounds.center.map(|c| c - bounds.radius as i32);
        let key = [0, 1].map(|axis| (primary[axis] - min[axis]).div_euclid(SIDE));
        let center = |axis: usize| min[axis] + key[axis] * SIDE + SIDE / 2;
        let middle = [center(0), center(1), primary[2]];
        let mut candidates = Vec::new();
        let Some(area) = &self.returnable else {
            return Ok(Vec::new());
        };
        let Some(nodes) = self.sector_nodes.get(&key) else {
            return Ok(Vec::new());
        };
        for &node in nodes {
            let Some(&gap) = area.get(&node) else {
                continue;
            };
            let point = world_position(node);
            if gap == RETURN_ONLY
                || point[2].abs_diff(primary[2]) > 80
                || !(0..2).all(|axis| (-SIDE / 2..SIDE / 2).contains(&(point[axis] - middle[axis])))
                || tried
                    .iter()
                    .any(|&old| distance_squared(old, point) < 96 * 96)
                || !self.actors_clear(point, point)
            {
                continue;
            }
            // На повторном проходе разрешаем край того же квадрата,
            // если он остаётся на уровне района и имеет запас до стен.
            let central = distance_squared(middle, point);
            if expanded && gap < 4
                || !expanded && central > distance_squared(middle, primary).max(224 * 224)
            {
                continue;
            }
            let walls = (FLAG_ALL & !node.nswe).count_ones();
            let risk = u128::from(self.collision_cost(point)) * 1024
                + u128::from(self.difficult_area(node)) * 160 * 160;
            let score = (if expanded { central / 8 } else { central })
                + risk
                + u128::from(walls + u32::from(OPEN_STEPS - gap)) * 4096
                + u128::from(point[2].abs_diff(from[2])) * 256
                + (distance_squared(from, point) as f64).sqrt() as u128 * 64;
            let reserve = self.sector_backups.get(&primary) == Some(&point);
            candidates.push((score, !reserve, point, node));
        }
        candidates.sort_unstable();
        let mut selected = Vec::new();
        for (_, _, point, node) in candidates {
            if selected
                .iter()
                .any(|&old| distance_squared(old, point) < 96 * 96)
            {
                continue;
            }
            // Карта возврата статична. Выход с площадки должен оставаться
            // проходимым в обе стороны с текущими дверями и персонажами.
            for (dx, dy) in DIRECTIONS[..4].iter().copied() {
                let Some(next) = self.step(node, dx, dy, &mut false)? else {
                    continue;
                };
                let other = world_position(next);
                if self.step(next, -dx, -dy, &mut false)? == Some(node)
                    && self.actors_clear(point, other)
                    && self.actors_clear(other, point)
                {
                    selected.push(point);
                    if selected.len() >= limit {
                        return Ok(selected);
                    }
                    break;
                }
            }
        }
        Ok(selected)
    }

    // Для запасной площадки радиус может пересечь границу квадрата.
    // Ограничиваем только финиш. Обход за пределами квадрата разрешён.
    pub(crate) fn accepts_sector_end(&self, end: Position, target: Position, radius: u32) -> bool {
        radius != super::SECTOR_RADIUS
            || self
                .active_sector
                .is_none_or(|primary| primary == target || self.same_sector(primary, end))
    }

    pub(crate) fn end_sector(&mut self) {
        self.active_sector = None;
    }

    pub(crate) fn begin_sector(&mut self, point: Position) {
        self.active_sector = Some(point);
        if let Some(areas) = self.sector_obstacles.remove(&point) {
            self.obstructions = areas;
            self.expire_obstruction();
        }
    }

    #[cfg(any(windows, test))]
    pub(crate) fn on_city_floor(&mut self, point: Position) -> Result<bool, String> {
        let Some(node) = self.node_at(point)? else {
            return Ok(false);
        };
        Ok(self
            .returnable
            .as_ref()
            .and_then(|map| map.get(&node))
            .is_some_and(|&gap| gap != RETURN_ONLY))
    }
}
