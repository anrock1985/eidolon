//! Поиск пути по локальной геодате L2J.
//!
//! Данные сервера недоступны, поэтому Eidolon читает локальную копию геодаты
//! формата L2J (`XX_YY.l2j`), подготовленную заранее из поставки клиента.
//! Модель повторяет загрузчик aCis: ячейка 16×16, блок 8×8, регион 256×256
//! блоков, высота и маска направлений NSWE. Путь строится алгоритмом A* по
//! допустимым переходам и сглаживается только прямыми, каждая точка которых
//! проходит ту же проверку проходимости.

use crate::world::{distance_squared, Position};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// Начало системы координат геодаты. Совпадает с aCis: `World.WORLD_X_MIN`
/// и `World.WORLD_Y_MIN` для диапазона тайлов 16..26 / 10..25.
const WORLD_X_MIN: i32 = -131_072;
const WORLD_Y_MIN: i32 = -262_144;
const CELL_SIZE: i32 = 16;
/// Этот отказ завершает движение, но оставляет агент для записи до Enter.
pub(crate) const LEG_TIMEOUT_PREFIX: &str = "ERR-IG-025: отрезок к точке";
const REGION_CELLS: i32 = 2_048;
const BLOCK_CELLS: usize = 8;
const BLOCKS_PER_REGION: usize = 256;
const REGION_BLOCKS: usize = BLOCKS_PER_REGION * BLOCKS_PER_REGION;
const TILE_X_MIN: i32 = 16;
const TILE_Y_MIN: i32 = 10;

/// Подъём за один переход не больше высоты клетки с запасом (aCis: 48).
const MAX_CLIMB: i32 = 48;
/// Спуск больше этого значения считаем обрывом, даже если маска открыта.
const MAX_DROP: i32 = 96;
/// Цель на другом этаже не засчитывается, даже если совпали X и Y.
const FLOOR_TOLERANCE: i32 = 128;
/// Предел раскрытий за один проход. На многоэтажной карте одна пара X/Y
/// может соответствовать нескольким узлам даже в небольшом поле поиска.
const MAX_EXPANDED: usize = 400_000;
// Длинный обход разбиваем на управляемые отрезки. Ограничиваем и число
// проверок прямой при сглаживании извилистых путей.
const MAX_SMOOTH_STEPS: usize = 64;
// Снимок IG не содержит габаритов моделей. Оставляем две ячейки между центрами.
const ACTOR_CLEARANCE: i32 = 2 * CELL_SIZE;
/// Поля поиска вокруг старта и цели, в клетках. Сначала ищем рядом, затем
/// шире: короткий обход находится быстро, а для недостижимой цели не нужно
/// перебирать весь регион. Обход дальше последнего поля (4096 единиц
/// в сторону от прямоугольника) остаётся за пределами поиска.
const SEARCH_MARGINS: [i32; 3] = [16, 64, 256];

const FLAG_E: u8 = 0x01;
const FLAG_W: u8 = 0x02;
const FLAG_S: u8 = 0x04;
const FLAG_N: u8 = 0x08;
const FLAG_ALL: u8 = 0x0F;

/// Исход поиска. «Путь не найден» и «карта неизвестна» — разные ответы:
/// отсутствие файла региона нельзя выдавать за доказанный обход или тупик.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Route {
    Found(Vec<Position>),
    Unreachable,
    UnknownArea,
    BudgetExceeded,
}

pub(crate) struct Navigator {
    directory: PathBuf,
    // Для локального маршрута нужны обычно один регион и максимум три соседних.
    regions: Vec<((i32, i32), Option<Region>)>,
    blocked: Vec<(Node, (i32, i32))>,
    actors: Vec<Position>,
}

impl Navigator {
    pub(crate) fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
            regions: Vec::new(),
            blocked: Vec::new(),
            actors: Vec::new(),
        }
    }

    pub(crate) fn directory(&self) -> &Path {
        &self.directory
    }

    pub(crate) fn update_actors(&mut self, positions: impl Iterator<Item = Position>) {
        self.actors.clear();
        self.actors.extend(positions);
        // Один индекс на снимок вместо перебора всей сцены на каждом ребре A*.
        self.actors.sort_unstable_by_key(|point| point[0]);
    }

    pub(crate) fn actors_clear(&self, from: Position, to: Position) -> bool {
        if self.actors.is_empty() {
            return true;
        }
        let min_x = from[0].min(to[0]).saturating_sub(ACTOR_CLEARANCE);
        let max_x = from[0].max(to[0]).saturating_add(ACTOR_CLEARANCE);
        let first = self.actors.partition_point(|point| point[0] < min_x);
        for &actor in &self.actors[first..] {
            if actor[0] > max_x {
                break;
            }
            if actor[1] < from[1].min(to[1]).saturating_sub(ACTOR_CLEARANCE)
                || actor[1] > from[1].max(to[1]).saturating_add(ACTOR_CLEARANCE)
            {
                continue;
            }
            if crosses_actor(from, to, actor) {
                return false;
            }
        }
        true
    }

    /// Ищет путь от `from` до любой точки в радиусе `radius` вокруг `to`.
    pub(crate) fn route(
        &mut self,
        from: Position,
        to: Position,
        radius: u32,
    ) -> Result<Route, String> {
        let search_limit = (SEARCH_MARGINS[2] * CELL_SIZE) as u32;
        if from[0].abs_diff(to[0]) > search_limit
            || from[1].abs_diff(to[1]) > search_limit
            || radius > search_limit
        {
            return Ok(Route::BudgetExceeded);
        }
        // Отсутствие файла в области маршрута нельзя выдавать за тупик:
        // маршрут просто не проверен.
        if !self.covers_route(from, to, radius)? {
            return Ok(Route::UnknownArea);
        }
        let start_surface = match self.surface_at(from, Level::Nearest)? {
            CellState::Surface(surface) => surface,
            CellState::MissingRegion => return Ok(Route::UnknownArea),
            CellState::NoSurface => return Ok(Route::Unreachable),
        };
        // Слой должен соответствовать высоте персонажа, иначе маршрут
        // начнётся с другого этажа.
        if start_surface.height.abs_diff(from[2]) > FLOOR_TOLERANCE as u32 {
            return Ok(Route::Unreachable);
        }
        let start = Node::new(geo_x(from[0]), geo_y(from[1]), start_surface);
        let goal_surface = match self.surface_at(to, Level::Nearest)? {
            CellState::Surface(surface) => surface,
            CellState::MissingRegion => return Ok(Route::UnknownArea),
            CellState::NoSurface => return Ok(Route::Unreachable),
        };
        let goal = Node::new(geo_x(to[0]), geo_y(to[1]), goal_surface);
        if goal.z.abs_diff(to[2]) > FLOOR_TOLERANCE as u32 {
            return Ok(Route::Unreachable);
        }
        // Прямой путь не требует очереди и таблицы посещённых клеток.
        let radius_squared = u128::from(radius).pow(2);
        if distance_squared(from, to) <= radius_squared
            && self.clear_shortcut(from, start, to, goal)?
        {
            return Ok(Route::Found(Vec::new()));
        }
        let mut current = start;
        let mut steps = line_steps(from, to);
        loop {
            let point = world_position(current);
            if distance_squared(point, to) <= radius_squared
                && self.actors_clear(from, point)
                && self.clear_shortcut(from, start, point, current)?
                && self.clear_shortcut(point, current, to, goal)?
            {
                return Ok(Route::Found(vec![point]));
            }
            let Some((dx, dy)) = steps.next() else {
                break;
            };
            let mut missing = false;
            let Some(next) = self.step(current, dx, dy, &mut missing)? else {
                break;
            };
            current = next;
        }
        // Каждый следующий проход шире предыдущего; последний результат
        // относится к самому широкому полю. Предел раскрытий означает, что
        // путь не проверен до конца, и его нельзя выдавать за тупик.
        let mut outcome = Route::Unreachable;
        for margin in SEARCH_MARGINS {
            if margin == SEARCH_MARGINS[1]
                && outcome == Route::Unreachable
                && self.sealed_goal(start, goal)?
            {
                return Ok(Route::Unreachable);
            }
            match self.search(start, goal, from, to, radius, margin)? {
                Route::Found(waypoints) => return Ok(Route::Found(waypoints)),
                Route::BudgetExceeded => return Ok(Route::BudgetExceeded),
                other => outcome = other,
            }
        }
        Ok(outcome)
    }

    /// Проверяет, что файлы геодаты для точки существуют.
    pub(crate) fn covers(&mut self, position: Position) -> Result<bool, String> {
        Ok(matches!(
            self.surface_at(position, Level::Nearest)?,
            CellState::Surface(_)
        ))
    }

    /// Проверяет наличие файлов во всей области, где может пройти маршрут.
    /// Запас вокруг прямоугольника покрывает обходы у стен и радиус цели.
    fn covers_route(&mut self, from: Position, to: Position, radius: u32) -> Result<bool, String> {
        let margin = radius.div_ceil(CELL_SIZE as u32) as i32 + 2;
        let min_x = geo_x(from[0].min(to[0])) - margin;
        let max_x = geo_x(from[0].max(to[0])) + margin;
        let min_y = geo_y(from[1].min(to[1])) - margin;
        let max_y = geo_y(from[1].max(to[1])) + margin;
        for region_x in min_x.div_euclid(REGION_CELLS) + TILE_X_MIN
            ..=max_x.div_euclid(REGION_CELLS) + TILE_X_MIN
        {
            for region_y in min_y.div_euclid(REGION_CELLS) + TILE_Y_MIN
                ..=max_y.div_euclid(REGION_CELLS) + TILE_Y_MIN
            {
                if self.region_file(region_x, region_y)?.is_none() {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// Перед расширением поля проверяем, нет ли у цели небольшой замкнутой области.
    /// Идём против разрешённых переходов, включая все возможные слои источника.
    /// Любая диагональ уже требует двух ортогональных путей. Прерывание проверки
    /// оставляет решение основному поиску.
    fn sealed_goal(&mut self, start: Node, goal: Node) -> Result<bool, String> {
        const LIMIT: usize = 2048;
        let mut visited = HashSet::from([goal]);
        let mut pending = vec![goal];
        while let Some(node) = pending.pop() {
            if node == start || visited.len() >= LIMIT {
                return Ok(false);
            }
            for (dx, dy) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
                let x = node.geo_x - dx;
                let y = node.geo_y - dy;
                let mut ceiling = node.z + MAX_DROP + 1;
                loop {
                    let surface = match self.surface_below(x, y, ceiling)? {
                        CellState::MissingRegion => return Ok(false),
                        CellState::NoSurface => break,
                        CellState::Surface(surface) => surface,
                    };
                    if surface.height >= ceiling || surface.height <= node.z - MAX_CLIMB {
                        break;
                    }
                    ceiling = surface.height;
                    let predecessor = Node::new(x, y, surface);
                    let mut missing = false;
                    if !visited.contains(&predecessor)
                        && self.step(predecessor, dx, dy, &mut missing)? == Some(node)
                        && visited.insert(predecessor)
                    {
                        pending.push(predecessor);
                    }
                }
            }
        }
        Ok(true)
    }

    fn search(
        &mut self,
        start: Node,
        goal: Node,
        origin: Position,
        target: Position,
        radius: u32,
        margin: i32,
    ) -> Result<Route, String> {
        // Координаты геодаты начинаются с нуля: за этой границей файлов нет
        // и быть не может, поэтому поле поиска туда не расширяем.
        let min_x = (start.geo_x.min(goal.geo_x) - margin).max(0);
        let max_x = start.geo_x.max(goal.geo_x) + margin;
        let min_y = (start.geo_y.min(goal.geo_y) - margin).max(0);
        let max_y = start.geo_y.max(goal.geo_y) + margin;
        let width = (max_x - min_x + 1) as usize;
        let height = (max_y - min_y + 1) as usize;
        if width.saturating_mul(height) > MAX_EXPANDED {
            return Ok(Route::BudgetExceeded);
        }
        let index =
            |node: Node| (node.geo_y - min_y) as usize * width + (node.geo_x - min_x) as usize;
        let radius_squared = u128::from(radius).pow(2);
        // Стоимость радиуса на сетке 10/14 с запасом на смещение от центра клетки.
        let allowance = (radius + 12).saturating_mul(11).div_ceil(CELL_SIZE as u32);
        let heuristic = |node: Node| {
            let estimate = octile_distance(node.geo_x, node.geo_y, goal.geo_x, goal.geo_y);
            (estimate as u32).saturating_sub(allowance)
        };

        // Плотный индекс по XY, для разных этажей одной клетки храним цепочку слоёв.
        let mut heads = vec![NONE; width * height];
        let mut visits = Vec::new();
        let mut frontier = BinaryHeap::new();
        visits.push(Visit {
            node: start,
            cost: 0,
            parent: NONE,
            sibling: NONE,
        });
        heads[index(start)] = 0;
        frontier.push(Reverse((heuristic(start), 0u32, 0u32)));

        let mut expanded = 0;
        let mut unknown_area = false;
        while let Some(Reverse((_, cost, id))) = frontier.pop() {
            let visit = &visits[id as usize];
            if visit.cost != cost {
                continue;
            }
            let node = visit.node;
            let position = world_position(node);
            if distance_squared(position, target) <= radius_squared
                && (id != 0 || self.actors_clear(origin, position))
                && self.clear_shortcut(position, node, target, goal)?
            {
                let mut nodes = Vec::new();
                let mut cursor = id;
                while cursor != NONE {
                    let visit = &visits[cursor as usize];
                    nodes.push(visit.node);
                    cursor = visit.parent;
                }
                nodes.reverse();
                return Ok(Route::Found(self.smooth(origin, &nodes)?));
            }
            expanded += 1;
            if expanded > MAX_EXPANDED {
                return Ok(Route::BudgetExceeded);
            }
            for (dx, dy) in DIRECTIONS {
                // За пределами поля поиска не проверяем: там заведомо нет
                // короткого обхода, а перебор всего региона слишком дорог.
                let next_x = node.geo_x + dx;
                let next_y = node.geo_y + dy;
                if next_x < min_x || next_x > max_x || next_y < min_y || next_y > max_y {
                    continue;
                }
                let Some(next) = self.step(node, dx, dy, &mut unknown_area)? else {
                    continue;
                };
                let departure = if id == 0 { origin } else { position };
                if !self.actors_clear(departure, world_position(next)) {
                    continue;
                }
                let step_cost = if dx != 0 && dy != 0 { 14 } else { 10 };
                // Небольшой штраф за движение у стены сохраняет узкие проходы.
                let wall_cost = (FLAG_ALL & !next.nswe).count_ones();
                let candidate = cost + step_cost + wall_cost;
                let head = &mut heads[index(next)];
                let mut next_id = *head;
                while next_id != NONE && visits[next_id as usize].node != next {
                    next_id = visits[next_id as usize].sibling;
                }
                if next_id == NONE {
                    next_id = visits.len() as u32;
                    visits.push(Visit {
                        node: next,
                        cost: candidate,
                        parent: id,
                        sibling: *head,
                    });
                    *head = next_id;
                } else {
                    let known = &mut visits[next_id as usize];
                    if candidate >= known.cost {
                        continue;
                    }
                    known.cost = candidate;
                    known.parent = id;
                }
                frontier.push(Reverse((candidate + heuristic(next), candidate, next_id)));
            }
        }
        // Если поиск упирался в область без файла, отсутствие пути не
        // доказано: нельзя выдавать неполную карту за тупик.
        if unknown_area {
            Ok(Route::UnknownArea)
        } else {
            Ok(Route::Unreachable)
        }
    }

    /// Переход в соседнюю ячейку. Для диагонали нужны оба ортогональных
    /// прохода, иначе сглаживание срезало бы угол стены.
    fn step(
        &mut self,
        node: Node,
        dx: i32,
        dy: i32,
        unknown_area: &mut bool,
    ) -> Result<Option<Node>, String> {
        if self.blocked.contains(&(node, (dx, dy))) {
            return Ok(None);
        }
        if dx != 0 && dy != 0 {
            let (Some(horizontal), Some(vertical)) = (
                self.step(node, dx, 0, unknown_area)?,
                self.step(node, 0, dy, unknown_area)?,
            ) else {
                return Ok(None);
            };
            let (Some(first), Some(second)) = (
                self.step(horizontal, 0, dy, unknown_area)?,
                self.step(vertical, dx, 0, unknown_area)?,
            ) else {
                return Ok(None);
            };
            if first != second {
                return Ok(None);
            }
            return Ok(Some(first));
        }
        let direction = match (dx, dy) {
            (1, 0) => FLAG_E,
            (-1, 0) => FLAG_W,
            (0, 1) => FLAG_S,
            (0, -1) => FLAG_N,
            _ => return Ok(None),
        };
        if node.nswe & direction == 0 {
            return Ok(None);
        }
        let next_x = node.geo_x + dx;
        let next_y = node.geo_y + dy;
        match self.surface_below(next_x, next_y, node.z + MAX_CLIMB)? {
            // Для плоского блока и блока с одной высотой `surface_below`
            // возвращает слой без проверки предела подъёма, поэтому высоту
            // проверяем здесь. Спуск ограничен отдельно: через край обрыва
            // прямой переход запрещён.
            CellState::Surface(surface)
                if surface.height - node.z < MAX_CLIMB && node.z - surface.height <= MAX_DROP =>
            {
                Ok(Some(Node::new(next_x, next_y, surface)))
            }
            CellState::MissingRegion => {
                *unknown_area = true;
                Ok(None)
            }
            _ => Ok(None),
        }
    }

    fn clear_segment(
        &mut self,
        from: Position,
        mut current: Node,
        to: Position,
        goal: Node,
    ) -> Result<bool, String> {
        let mut missing = false;
        for (dx, dy) in line_steps(from, to) {
            let Some(next) = self.step(current, dx, dy, &mut missing)? else {
                return Ok(false);
            };
            current = next;
        }
        Ok(current == goal)
    }

    /// При сокращении пути проверяем запас в четверть клетки с обеих сторон.
    /// У края начальной клетки уменьшаем запас, чтобы не подменить исходный слой.
    fn clear_shortcut(
        &mut self,
        from: Position,
        start: Node,
        to: Position,
        goal: Node,
    ) -> Result<bool, String> {
        if !self.clear_segment(from, start, to, goal)? {
            return Ok(false);
        }
        let axis = usize::from(from[0].abs_diff(to[0]) >= from[1].abs_diff(to[1]));
        for sign in [-1, 1] {
            let room = |coordinate: i32| {
                let offset = coordinate.rem_euclid(CELL_SIZE);
                if sign < 0 {
                    offset
                } else {
                    CELL_SIZE - offset - 1
                }
            };
            let margin = (CELL_SIZE / 4).min(room(from[axis])).min(room(to[axis]));
            if margin == 0 {
                continue;
            }
            let mut offset_start = from;
            let mut offset_end = to;
            offset_start[axis] += sign * margin;
            offset_end[axis] += sign * margin;
            if !self.clear_segment(offset_start, start, offset_end, goal)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn node_at(&mut self, position: Position) -> Result<Option<Node>, String> {
        match self.surface_at(position, Level::Nearest)? {
            CellState::Surface(surface)
                if surface.height.abs_diff(position[2]) <= FLOOR_TOLERANCE as u32 =>
            {
                Ok(Some(Node::new(
                    geo_x(position[0]),
                    geo_y(position[1]),
                    surface,
                )))
            }
            _ => Ok(None),
        }
    }

    /// До центра цели персонаж не идёт. Для этого остатка важна только карта.
    pub(crate) fn clear_to_target(&mut self, from: Position, to: Position) -> Result<bool, String> {
        let (Some(start), Some(goal)) = (self.node_at(from)?, self.node_at(to)?) else {
            return Ok(false);
        };
        self.clear_shortcut(from, start, to, goal)
    }

    /// Проверка из фактической позиции перед сменой направления.
    pub(crate) fn can_walk(&mut self, from: Position, to: Position) -> Result<bool, String> {
        Ok(self.actors_clear(from, to) && self.clear_to_target(from, to)?)
    }

    // Проверяем отклонение начала отрезка на целую клетку в обе стороны.
    // В отличие от clear_shortcut, край исходной клетки не уменьшает запас.
    fn turn_clearance(&mut self, from: Position, to: Position) -> Result<bool, String> {
        let (Some(start), Some(goal)) = (self.node_at(from)?, self.node_at(to)?) else {
            return Ok(false);
        };
        let horizontal = from[0].abs_diff(to[0]) >= from[1].abs_diff(to[1]);
        for sign in [-1, 1] {
            let (dx, dy) = if horizontal { (0, sign) } else { (sign, 0) };
            let Some(side) = self.step(start, dx, dy, &mut false)? else {
                return Ok(false);
            };
            let offset = [from[0] + dx * CELL_SIZE, from[1] + dy * CELL_SIZE, side.z];
            if !self.clear_segment(offset, side, to, goal)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(crate) fn can_turn(
        &mut self,
        position: Position,
        waypoint: Position,
        next: Position,
    ) -> Result<bool, String> {
        if !self.can_walk(position, next)? {
            return Ok(false);
        }
        // В узком проходе ждём выхода в запланированную клетку.
        Ok(self.turn_clearance(position, next)?
            || (self.node_at(position)? == self.node_at(waypoint)?
                && !self.turn_clearance(waypoint, next)?))
    }

    fn wider_turn(
        &mut self,
        previous: Position,
        pivot: Position,
        next: Position,
    ) -> Result<Option<Position>, String> {
        // Не удлиняем переход на соседнюю клетку поперёк узкого прохода.
        if distance_squared(pivot, next) <= (CELL_SIZE as u128).pow(2)
            || self.turn_clearance(pivot, next)?
        {
            return Ok(None);
        }
        let Some(node) = self.node_at(pivot)? else {
            return Ok(None);
        };
        // Сначала пробуем соседей по стороне, затем по диагонали.
        for (dx, dy) in DIRECTIONS {
            let Some(neighbor) = self.step(node, dx, dy, &mut false)? else {
                continue;
            };
            let point = world_position(neighbor);
            if point != previous
                && point != next
                && self.can_walk(previous, point)?
                && self.can_walk(point, next)?
                && self.turn_clearance(point, next)?
            {
                return Ok(Some(point));
            }
        }
        Ok(None)
    }

    pub(crate) fn reset_obstacles(&mut self) {
        self.blocked.clear();
    }

    /// Исключаем только наблюдавшийся выход с этого слоя до смены цели.
    pub(crate) fn block_exit(&mut self, from: Position, to: Position) -> Result<bool, String> {
        let (Some(node), Some(direction)) = (self.node_at(from)?, line_steps(from, to).next())
        else {
            return Ok(false);
        };
        if self.blocked.contains(&(node, direction)) {
            return Ok(false);
        }
        self.blocked.push((node, direction));
        Ok(true)
    }

    fn smooth(&mut self, origin: Position, nodes: &[Node]) -> Result<Vec<Position>, String> {
        let mut waypoints = Vec::new();
        let mut position = origin;
        let mut anchor = 0;
        while anchor + 1 < nodes.len() {
            let mut farthest = anchor;
            let last = (anchor + MAX_SMOOTH_STEPS).min(nodes.len() - 1);
            for candidate in (anchor + 1..=last).rev() {
                let point = world_position(nodes[candidate]);
                if self.actors_clear(position, point)
                    && self.clear_shortcut(position, nodes[anchor], point, nodes[candidate])?
                {
                    farthest = candidate;
                    break;
                }
            }
            // Из смещённой точки старта даже соседняя диагональ может пересечь стену.
            // Сначала выходим в центр своей клетки, откуда проверен шаг A*.
            if farthest == anchor
                && (position == world_position(nodes[anchor])
                    || !self.actors_clear(position, world_position(nodes[anchor])))
            {
                return Err("ERR-IG-035: не подтверждён переход между точками пути".into());
            }
            anchor = farthest;
            position = world_position(nodes[anchor]);
            waypoints.push(position);
        }
        if nodes.len() == 1 && origin != world_position(nodes[0]) {
            waypoints.push(world_position(nodes[0]));
        }
        // Идём от финиша, чтобы конец проверяемого отрезка уже не сдвигался.
        for index in (1..waypoints.len()).rev() {
            let previous = if index == 1 {
                origin
            } else {
                waypoints[index - 2]
            };
            if let Some(point) =
                self.wider_turn(previous, waypoints[index - 1], waypoints[index])?
            {
                waypoints[index - 1] = point;
            }
        }
        Ok(waypoints)
    }

    fn surface_at(&mut self, position: Position, level: Level) -> Result<CellState, String> {
        self.lookup(geo_x(position[0]), geo_y(position[1]), position[2], level)
    }

    fn surface_below(&mut self, geo_x: i32, geo_y: i32, limit_z: i32) -> Result<CellState, String> {
        self.lookup(geo_x, geo_y, limit_z, Level::Below)
    }

    fn lookup(
        &mut self,
        geo_x: i32,
        geo_y: i32,
        z: i32,
        level: Level,
    ) -> Result<CellState, String> {
        let Some(region) = self.region(geo_x, geo_y)? else {
            return Ok(CellState::MissingRegion);
        };
        Ok(region
            .surface(geo_x, geo_y, z, level)
            .map_or(CellState::NoSurface, CellState::Surface))
    }

    fn region(&mut self, geo_x: i32, geo_y: i32) -> Result<Option<&Region>, String> {
        if geo_x < 0 || geo_y < 0 {
            return Ok(None);
        }
        let region_x = geo_x / REGION_CELLS + TILE_X_MIN;
        let region_y = geo_y / REGION_CELLS + TILE_Y_MIN;
        self.region_file(region_x, region_y)
    }

    fn region_file(&mut self, region_x: i32, region_y: i32) -> Result<Option<&Region>, String> {
        let key = (region_x, region_y);
        if let Some(index) = self.regions.iter().position(|(id, _)| *id == key) {
            return Ok(self.regions[index].1.as_ref());
        }
        let name = format!("{region_x}_{region_y}.l2j");
        let path = self.directory.join(&name);
        let region = match fs::read(&path) {
            Ok(bytes) => Some(parse_region(bytes, &name)?),
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => {
                return Err(format!(
                    "ERR-IG-034: не удалось прочитать файл геодаты {}: {error}",
                    path.display()
                ))
            }
        };
        self.regions.push((key, region));
        Ok(self.regions.last().and_then(|(_, region)| region.as_ref()))
    }
}

/// Проверяем ближайшую к центру объекта точку отрезка, включая его концы.
/// Если объект уже вплотную, разрешаем только движение без дальнейшего сближения.
fn crosses_actor(from: Position, to: Position, actor: Position) -> bool {
    let delta = |axis: usize| f64::from(to[axis]) - f64::from(from[axis]);
    let offset = |axis: usize| f64::from(actor[axis]) - f64::from(from[axis]);
    let length_squared: f64 = (0..3).map(|axis| delta(axis).powi(2)).sum();
    let projection: f64 = (0..3).map(|axis| delta(axis) * offset(axis)).sum();
    if projection <= 0.0 && length_squared > 0.0 {
        return false;
    }
    let fraction = if length_squared == 0.0 {
        0.0
    } else {
        (projection / length_squared).min(1.0)
    };
    let nearest_squared: f64 = (0..3)
        .map(|axis| (offset(axis) - fraction * delta(axis)).powi(2))
        .sum();
    nearest_squared < f64::from(ACTOR_CLEARANCE).powi(2)
}

#[derive(Clone, Copy)]
enum Level {
    Nearest,
    Below,
}

enum CellState {
    MissingRegion,
    NoSurface,
    Surface(Surface),
}

/// Слой поверхности: высота пола и открытые направления выхода.
#[derive(Clone, Copy)]
struct Surface {
    height: i32,
    nswe: u8,
}

impl Surface {
    fn flat(height: i32) -> Self {
        Self {
            height,
            nswe: FLAG_ALL,
        }
    }
}

/// Узел пути. Маска направления уже относится к выбранному слою.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Node {
    geo_x: i32,
    geo_y: i32,
    z: i32,
    nswe: u8,
}

impl Node {
    fn new(geo_x: i32, geo_y: i32, surface: Surface) -> Self {
        Self {
            geo_x,
            geo_y,
            z: surface.height,
            nswe: surface.nswe,
        }
    }
}

const DIRECTIONS: [(i32, i32); 8] = [
    (1, 0),
    (-1, 0),
    (0, 1),
    (0, -1),
    (1, 1),
    (1, -1),
    (-1, 1),
    (-1, -1),
];

struct Region {
    bytes: Vec<u8>,
    blocks: Vec<Block>,
}

impl Region {
    fn surface(&self, geo_x: i32, geo_y: i32, z: i32, level: Level) -> Option<Surface> {
        let local_x = geo_x % REGION_CELLS;
        let local_y = geo_y % REGION_CELLS;
        let block = &self.blocks[(local_x / BLOCK_CELLS as i32) as usize * BLOCKS_PER_REGION
            + (local_y / BLOCK_CELLS as i32) as usize];
        let cell = (local_x % BLOCK_CELLS as i32) as usize * BLOCK_CELLS
            + (local_y % BLOCK_CELLS as i32) as usize;
        match block {
            Block::Flat(surface) => Some(*surface),
            Block::Single(offset) => Some(self.cell_at(offset + cell * 2)),
            Block::Layered(offsets) => {
                let offset = offsets[cell] as usize;
                let count = usize::from(self.bytes[offset]);
                let surfaces = (0..count).map(|i| self.cell_at(offset + 1 + i * 2));
                match level {
                    Level::Nearest => {
                        surfaces.min_by_key(|s| (s.height.abs_diff(z), Reverse(s.height)))
                    }
                    Level::Below => surfaces.filter(|s| s.height < z).max_by_key(|s| s.height),
                }
            }
        }
    }

    fn cell_at(&self, offset: usize) -> Surface {
        decode_cell(i16::from_le_bytes([
            self.bytes[offset],
            self.bytes[offset + 1],
        ]))
    }
}

// Держим исходные байты и индекс. Все смещения проверяются один раз при загрузке.
enum Block {
    Flat(Surface),
    Single(usize),
    Layered(Box<[u32; 64]>),
}

fn parse_region(bytes: Vec<u8>, name: &str) -> Result<Region, String> {
    let mut cursor = Cursor {
        bytes: &bytes,
        offset: 0,
    };
    let mut blocks = Vec::with_capacity(REGION_BLOCKS);
    for _ in 0..REGION_BLOCKS {
        blocks.push(cursor.block(name)?);
    }
    Ok(Region { bytes, blocks })
}

struct Cursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl Cursor<'_> {
    fn block(&mut self, name: &str) -> Result<Block, String> {
        match self.byte(name)? {
            0 => Ok(Block::Flat(Surface::flat(i32::from(self.short(name)?)))),
            1 => {
                let start = self.offset;
                self.skip(128, name)?;
                Ok(Block::Single(start))
            }
            2 => {
                let mut offsets = Box::new([0; 64]);
                for offset in offsets.iter_mut() {
                    // Максимум 65 536 блоков по 64 ячейки с 255 слоями помещается в u32.
                    *offset = self.offset as u32;
                    let count = self.byte(name)?;
                    if count == 0 {
                        return Err(corrupt(name, self.offset, "пустой счётчик слоёв"));
                    }
                    self.skip(usize::from(count) * 2, name)?;
                }
                Ok(Block::Layered(offsets))
            }
            kind => Err(corrupt(
                name,
                self.offset - 1,
                &format!("неизвестный тип блока {kind}"),
            )),
        }
    }

    fn skip(&mut self, length: usize, name: &str) -> Result<(), String> {
        if length > self.bytes.len() - self.offset {
            return Err(corrupt(name, self.offset, "файл обрывается"));
        }
        self.offset += length;
        Ok(())
    }

    fn byte(&mut self, name: &str) -> Result<u8, String> {
        let value = *self
            .bytes
            .get(self.offset)
            .ok_or_else(|| corrupt(name, self.offset, "файл обрывается"))?;
        self.offset += 1;
        Ok(value)
    }

    fn short(&mut self, name: &str) -> Result<i16, String> {
        let bytes = self
            .bytes
            .get(self.offset..self.offset + 2)
            .ok_or_else(|| corrupt(name, self.offset, "файл обрывается"))?;
        self.offset += 2;
        Ok(i16::from_le_bytes([bytes[0], bytes[1]]))
    }
}

fn decode_cell(data: i16) -> Surface {
    // Кодировка L2J: (height << 1) & 0xFFF0 | nswe. Маску снимаем в знаковом
    // виде, чтобы отрицательные высоты не превращались в положительные.
    let masked = data & !0x000F;
    Surface {
        height: (masked as i32) >> 1,
        nswe: (data & 0x000F) as u8,
    }
}

fn corrupt(name: &str, offset: usize, reason: &str) -> String {
    format!("ERR-IG-034: повреждена геодата {name} по смещению {offset}: {reason}")
}

fn geo_x(world: i32) -> i32 {
    (world >> 4) - (WORLD_X_MIN >> 4)
}

fn geo_y(world: i32) -> i32 {
    (world >> 4) - (WORLD_Y_MIN >> 4)
}

fn world_x(geo: i32) -> i32 {
    geo * CELL_SIZE + WORLD_X_MIN + CELL_SIZE / 2
}

fn world_y(geo: i32) -> i32 {
    geo * CELL_SIZE + WORLD_Y_MIN + CELL_SIZE / 2
}

fn world_position(node: Node) -> Position {
    [world_x(node.geo_x), world_y(node.geo_y), node.z]
}

const NONE: u32 = u32::MAX;

struct Visit {
    node: Node,
    cost: u32,
    parent: u32,
    sibling: u32,
}

/// Стоимость прямого пути в единицах шага: 10 за клетку по оси и 14 за
/// диагональ, как и в оценке переходов.
fn octile_distance(from_x: i32, from_y: i32, to_x: i32, to_y: i32) -> i32 {
    let dx = (to_x - from_x).abs();
    let dy = (to_y - from_y).abs();
    let (long, short) = if dx > dy { (dx, dy) } else { (dy, dx) };
    10 * long + 4 * short
}

/// Пересечения границ клеток в порядке движения. Сравнение без деления
/// сохраняет точное попадание в угол, где нужны оба ортогональных прохода.
fn line_steps(from: Position, to: Position) -> impl Iterator<Item = (i32, i32)> {
    let mut x = geo_x(from[0]);
    let mut y = geo_y(from[1]);
    let end_x = geo_x(to[0]);
    let end_y = geo_y(to[1]);
    let dx = (end_x - x).signum();
    let dy = (end_y - y).signum();
    let width = i64::from(to[0].abs_diff(from[0]));
    let height = i64::from(to[1].abs_diff(from[1]));
    let boundary = |value: i32, direction: i32| {
        let offset = value.rem_euclid(CELL_SIZE);
        i64::from(if direction > 0 {
            CELL_SIZE - offset
        } else {
            offset
        })
    };
    let mut cross_x = boundary(from[0], dx) * height;
    let mut cross_y = boundary(from[1], dy) * width;
    std::iter::from_fn(move || {
        if x == end_x && y == end_y {
            return None;
        }
        let step_x = x != end_x && (y == end_y || cross_x <= cross_y);
        let step_y = y != end_y && (x == end_x || cross_y <= cross_x);
        if step_x {
            x += dx;
            cross_x += i64::from(CELL_SIZE) * height;
        }
        if step_y {
            y += dy;
            cross_y += i64::from(CELL_SIZE) * width;
        }
        Some((if step_x { dx } else { 0 }, if step_y { dy } else { 0 }))
    })
}

#[path = "navigation_tests.rs"]
#[cfg(test)]
mod tests;
