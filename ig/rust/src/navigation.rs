//! Поиск пути по локальной геодате L2J.
//!
//! Данные сервера недоступны, поэтому Eidolon читает локальную копию геодаты
//! формата L2J (`XX_YY.l2j`), подготовленную заранее из поставки клиента.
//! Модель повторяет загрузчик aCis: ячейка 16×16, блок 8×8, регион 256×256
//! блоков, высота и маска направлений NSWE. Путь строится алгоритмом A* по
//! допустимым переходам и сглаживается только прямыми, каждая точка которых
//! проходит ту же проверку проходимости.

use crate::world::Position;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Начало системы координат геодаты. Совпадает с aCis: `World.WORLD_X_MIN`
/// и `World.WORLD_Y_MIN` для диапазона тайлов 16..26 / 10..25.
const WORLD_X_MIN: i32 = -131_072;
const WORLD_Y_MIN: i32 = -262_144;
const CELL_SIZE: i32 = 16;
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
/// Предел раскрытых узлов за один проход поиска. Поле вокруг старта и цели
/// само ограничивает перебор; предел нужен для цели, которая оказалась
/// дальше разрешённых 600 единиц. Для цели в этом радиусе самое широкое
/// поле содержит меньше узлов, поэтому тупик доказывается, а не обрывается
/// по счётчику.
const MAX_EXPANDED: usize = 400_000;
/// Поля поиска вокруг старта и цели, в клетках. Сначала ищем рядом, затем
/// шире: короткий обход находится быстро, а для недостижимой цели не нужно
/// перебирать весь регион. Обход дальше последнего поля считается
/// недостижимым: маршрут к цели ближе 600 единиц не должен уходить на
/// 4096 единиц в сторону.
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
    regions: HashMap<(i32, i32), Option<Rc<Region>>>,
}

impl Navigator {
    pub(crate) fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
            regions: HashMap::new(),
        }
    }

    pub(crate) fn directory(&self) -> &Path {
        &self.directory
    }

    /// Ищет путь от `from` до любой точки в радиусе `radius` вокруг `to`.
    pub(crate) fn route(
        &mut self,
        from: Position,
        to: Position,
        radius: u32,
    ) -> Result<Route, String> {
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
        if (start_surface.height - from[2]).abs() > FLOOR_TOLERANCE {
            return Ok(Route::Unreachable);
        }
        let start = Node::new(geo_x(from[0]), geo_y(from[1]), start_surface);
        let goal_surface = match self.surface_at(to, Level::Nearest)? {
            CellState::Surface(surface) => surface,
            CellState::MissingRegion => return Ok(Route::UnknownArea),
            CellState::NoSurface => return Ok(Route::Unreachable),
        };
        let goal = Node::new(geo_x(to[0]), geo_y(to[1]), goal_surface);
        let goal_cells = goal_cells(to, radius);
        if goal_cells.is_empty() {
            return Ok(Route::Unreachable);
        }
        // Каждый следующий проход шире предыдущего; последний результат
        // относится к самому широкому полю. Предел раскрытий означает, что
        // путь не проверен до конца, и его нельзя выдавать за тупик.
        let mut outcome = Route::Unreachable;
        for margin in SEARCH_MARGINS {
            match self.search(start, goal, &goal_cells, to[2], radius, margin)? {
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

    fn search(
        &mut self,
        start: Node,
        goal: Node,
        goal_cells: &HashSet<(i32, i32)>,
        goal_z: i32,
        radius: u32,
        margin: i32,
    ) -> Result<Route, String> {
        // Координаты геодаты начинаются с нуля: за этой границей файлов нет
        // и быть не может, поэтому поле поиска туда не расширяем.
        let min_x = (start.geo_x.min(goal.geo_x) - margin).max(0);
        let max_x = start.geo_x.max(goal.geo_x) + margin;
        let min_y = (start.geo_y.min(goal.geo_y) - margin).max(0);
        let max_y = start.geo_y.max(goal.geo_y) + margin;
        let radius_cells = radius.div_ceil(CELL_SIZE as u32) as i32;
        let heuristic = |node: &Node| {
            let estimate = octile_distance(node.geo_x, node.geo_y, goal.geo_x, goal.geo_y);
            // Оценка до ближайшей допустимой точки, а не до центра цели.
            (estimate - radius_cells * 10).max(0) as u32
        };

        let mut frontier = BinaryHeap::new();
        let mut costs = HashMap::new();
        let mut parents = HashMap::new();
        frontier.push(Reverse((heuristic(&start), 0u32, start)));
        costs.insert(start, 0u32);

        let mut expanded = 0;
        let mut unknown_area = false;
        while let Some(Reverse((_, cost, node))) = frontier.pop() {
            if costs.get(&node).is_none_or(|known| cost > *known) {
                continue;
            }
            if goal_cells.contains(&(node.geo_x, node.geo_y))
                && (node.z - goal_z).abs() <= FLOOR_TOLERANCE
            {
                let nodes = reconstruct(&parents, node);
                return Ok(Route::Found(self.smooth(&nodes)?));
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
                let step_cost = if dx != 0 && dy != 0 { 14 } else { 10 };
                let candidate = cost + step_cost;
                if costs.get(&next).is_none_or(|known| candidate < *known) {
                    costs.insert(next, candidate);
                    parents.insert(next, node);
                    frontier.push(Reverse((candidate + heuristic(&next), candidate, next)));
                }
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
            if first.cell() != second.cell() || (first.z - second.z).abs() > MAX_CLIMB {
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

    /// Прямой проход между центрами двух ячеек (без стены и обрыва).
    fn line_clear(&mut self, from: Node, to: Node) -> Result<bool, String> {
        if from.cell() == to.cell() {
            return Ok((from.z - to.z).abs() <= FLOOR_TOLERANCE);
        }
        let mut current = from;
        let mut unknown_area = false;
        for (dx, dy) in line_steps(from.cell(), to.cell()) {
            let Some(next) = self.step(current, dx, dy, &mut unknown_area)? else {
                return Ok(false);
            };
            current = next;
        }
        Ok((current.z - to.z).abs() <= FLOOR_TOLERANCE)
    }

    /// Оставляет только поворотные точки: между ними проход проверен целиком.
    fn smooth(&mut self, nodes: &[Node]) -> Result<Vec<Position>, String> {
        if nodes.is_empty() {
            return Ok(Vec::new());
        }
        let mut waypoints = Vec::new();
        let mut anchor = nodes[0];
        let mut index = 1;
        while index < nodes.len() {
            let mut farthest = index;
            for candidate in (index..nodes.len()).rev() {
                if self.line_clear(anchor, nodes[candidate])? {
                    farthest = candidate;
                    break;
                }
            }
            waypoints.push(world_position(nodes[farthest]));
            anchor = nodes[farthest];
            index = farthest + 1;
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

    fn region(&mut self, geo_x: i32, geo_y: i32) -> Result<Option<Rc<Region>>, String> {
        if geo_x < 0 || geo_y < 0 {
            return Ok(None);
        }
        let region_x = geo_x / REGION_CELLS + TILE_X_MIN;
        let region_y = geo_y / REGION_CELLS + TILE_Y_MIN;
        self.region_file(region_x, region_y)
    }

    fn region_file(&mut self, region_x: i32, region_y: i32) -> Result<Option<Rc<Region>>, String> {
        let key = (region_x, region_y);
        if let Some(cached) = self.regions.get(&key) {
            return Ok(cached.clone());
        }
        let name = format!("{region_x}_{region_y}.l2j");
        let path = self.directory.join(&name);
        let region = match fs::read(&path) {
            Ok(bytes) => Some(Rc::new(parse_region(&bytes, &name)?)),
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => {
                return Err(format!(
                    "ERR-IG-034: не удалось прочитать файл геодаты {}: {error}",
                    path.display()
                ))
            }
        };
        self.regions.insert(key, region.clone());
        Ok(region)
    }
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

    fn cell(self) -> (i32, i32) {
        (self.geo_x, self.geo_y)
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
        block.surface(cell, z, level)
    }
}

enum Block {
    Flat(Surface),
    Single(Box<[Surface; 64]>),
    Layered(Box<[Vec<Surface>; 64]>),
}

impl Block {
    fn surface(&self, cell: usize, z: i32, level: Level) -> Option<Surface> {
        match self {
            Self::Flat(surface) => Some(*surface),
            Self::Single(cells) => Some(cells[cell]),
            Self::Layered(cells) => match level {
                Level::Nearest => cells[cell]
                    .iter()
                    .copied()
                    .min_by_key(|surface| (surface.height - z).abs()),
                Level::Below => cells[cell]
                    .iter()
                    .copied()
                    .find(|surface| surface.height < z),
            },
        }
    }
}

fn parse_region(bytes: &[u8], name: &str) -> Result<Region, String> {
    let mut cursor = Cursor { bytes, offset: 0 };
    let mut blocks = Vec::with_capacity(REGION_BLOCKS);
    for _ in 0..REGION_BLOCKS {
        blocks.push(cursor.block(name)?);
    }
    Ok(Region { blocks })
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
                let mut cells = Box::new([Surface::flat(0); 64]);
                for cell in cells.iter_mut() {
                    *cell = decode_cell(self.short(name)?);
                }
                Ok(Block::Single(cells))
            }
            2 => {
                let mut cells =
                    Box::new(std::array::from_fn::<Vec<Surface>, 64, _>(|_| Vec::new()));
                for layers in cells.iter_mut() {
                    let count = self.byte(name)?;
                    if count == 0 {
                        return Err(corrupt(name, self.offset, "пустой счётчик слоёв"));
                    }
                    for _ in 0..count {
                        layers.push(decode_cell(self.short(name)?));
                    }
                    // Загрузчик aCis ожидает слои сверху вниз; порядок
                    // приводим сами, чтобы не зависеть от генератора.
                    layers.sort_by_key(|surface| std::cmp::Reverse(surface.height));
                }
                Ok(Block::Layered(cells))
            }
            kind => Err(corrupt(
                name,
                self.offset - 1,
                &format!("неизвестный тип блока {kind}"),
            )),
        }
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
    (world - WORLD_X_MIN) >> 4
}

fn geo_y(world: i32) -> i32 {
    (world - WORLD_Y_MIN) >> 4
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

/// Ячейки, центр которых попадает в радиус вокруг цели.
fn goal_cells(to: Position, radius: u32) -> HashSet<(i32, i32)> {
    let radius = radius as i32;
    let center_x = geo_x(to[0]);
    let center_y = geo_y(to[1]);
    let reach = radius / CELL_SIZE + 1;
    let mut cells = HashSet::new();
    for geo_x in center_x - reach..=center_x + reach {
        for geo_y in center_y - reach..=center_y + reach {
            let dx = i64::from(world_x(geo_x) - to[0]);
            let dy = i64::from(world_y(geo_y) - to[1]);
            if dx * dx + dy * dy <= i64::from(radius) * i64::from(radius) {
                cells.insert((geo_x, geo_y));
            }
        }
    }
    cells
}

/// Стоимость прямого пути в единицах шага: 10 за клетку по оси и 14 за
/// диагональ, как и в оценке переходов.
fn octile_distance(from_x: i32, from_y: i32, to_x: i32, to_y: i32) -> i32 {
    let dx = (to_x - from_x).abs();
    let dy = (to_y - from_y).abs();
    let (long, short) = if dx > dy { (dx, dy) } else { (dy, dx) };
    10 * long + 4 * short
}

/// Шаги между соседними ячейками вдоль прямого отрезка.
fn line_steps(from: (i32, i32), to: (i32, i32)) -> Vec<(i32, i32)> {
    let delta_x = to.0 - from.0;
    let delta_y = to.1 - from.1;
    let steps = delta_x.abs().max(delta_y.abs());
    if steps == 0 {
        return Vec::new();
    }
    let mut result = Vec::with_capacity(steps.max(0) as usize);
    let (mut x, mut y) = from;
    for index in 1..=steps {
        let next_x = from.0 + (2 * delta_x * index + delta_x.signum() * steps) / (2 * steps);
        let next_y = from.1 + (2 * delta_y * index + delta_y.signum() * steps) / (2 * steps);
        result.push((next_x - x, next_y - y));
        x = next_x;
        y = next_y;
    }
    result
}

fn reconstruct(parents: &HashMap<Node, Node>, mut node: Node) -> Vec<Node> {
    let mut nodes = vec![node];
    while let Some(parent) = parents.get(&node) {
        node = *parent;
        nodes.push(node);
    }
    nodes.reverse();
    nodes
}

#[path = "navigation_tests.rs"]
#[cfg(test)]
mod tests;
