//! Поиск пути по локальной геодате L2J.
//!
//! Данные сервера недоступны, поэтому Eidolon читает локальную копию геодаты
//! формата L2J из SQLite или файлов `XX_YY.l2j`.
//! Модель повторяет загрузчик aCis: ячейка 16×16, блок 8×8, регион 256×256
//! блоков, высота и маска направлений NSWE. Путь строится алгоритмом A* по
//! допустимым переходам и сглаживается только прямыми, каждая точка которых
//! проходит ту же проверку проходимости.

use crate::world::{distance_squared, Position};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[path = "corridors.rs"]
mod corridors;
#[path = "passages.rs"]
mod passages;
pub(crate) use passages::Passage;
#[path = "local_navigation.rs"]
mod local_navigation;
#[path = "navigation_memory.rs"]
mod navigation_memory;
#[path = "route_memory.rs"]
mod route_memory;
#[path = "tiles.rs"]
mod tiles;
pub(crate) use local_navigation::same_heading;
use route_memory::History;
type Exit = (Node, (i32, i32));

/// Начало системы координат геодаты. Совпадает с aCis: `World.WORLD_X_MIN`
/// и `World.WORLD_Y_MIN` для диапазона тайлов 16..26 / 10..25.
const WORLD_X_MIN: i32 = -131_072;
const WORLD_Y_MIN: i32 = -262_144;
const CELL_SIZE: i32 = 16;
pub(crate) const SECTOR_RADIUS: u32 = 192;
const OPEN_STEPS: u8 = 8;
const RETURN_ONLY: u8 = u8::MAX;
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
/// Допустимое отклонение промежуточного пола от уклона одной команды.
const MAX_PROFILE_ERROR: i64 = 40;
const EDGE_PENALTY: u32 = 12;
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
const PREFERRED_CLEARANCE: i32 = ACTOR_CLEARANCE + CELL_SIZE / 2;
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

#[derive(Clone, Copy, Default)]
pub(crate) struct ApproachSides(u8);

impl ApproachSides {
    // В мире положительная ось Y направлена на юг. Нумеруем от востока по часовой стрелке.
    fn sector(point: Position, target: Position) -> u8 {
        let dx = f64::from(point[0]) - f64::from(target[0]);
        let dy = f64::from(point[1]) - f64::from(target[1]);
        ((dy.atan2(dx) / std::f64::consts::FRAC_PI_4).round() as i32).rem_euclid(8) as u8
    }

    pub(crate) fn exclude(&mut self, point: Position, target: Position) -> &'static str {
        let sector = Self::sector(point, target);
        self.0 |= 1 << sector;
        ["E", "SE", "S", "SW", "W", "NW", "N", "NE"][sector as usize]
    }

    fn allows(self, point: Position, target: Position) -> bool {
        self.0 == 0 || self.0 & (1 << Self::sector(point, target)) == 0
    }
}

struct Finish {
    radius: u32,
    sides: ApproachSides,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct CityBounds {
    pub center: [i32; 2],
    pub radius: u32,
}

impl CityBounds {
    pub(crate) fn contains(self, point: Position) -> bool {
        distance_squared(point, [self.center[0], self.center[1], point[2]])
            <= u128::from(self.radius).pow(2)
    }
}

#[derive(Clone, Copy, Debug)]
struct Obstruction {
    center: Position,
    radius: i32,
    until: Instant,
}

const MAX_OBSTRUCTIONS: usize = 8;

pub(crate) struct Navigator {
    // Уточняем только высоту команды. Ключи A*, NSWE и связность этажей неизменны.
    observations: HashMap<Node, (i32, Instant)>,
    corridors: corridors::Analysis,
    passages: passages::Cache,
    directory: PathBuf,
    pub(crate) doors: crate::doors::Doors,
    tiles: tiles::Cache,
    pub(crate) database: Option<rusqlite::Connection>,
    memory: navigation_memory::Memory,
    // Для локального маршрута нужны обычно один регион и максимум три соседних.
    regions: Vec<((i32, i32), Option<Region>)>,
    blocked: Vec<(Node, (i32, i32))>,
    recent_stalls: History<Position, 32, 30>,
    difficult_areas: History<Position, 32, 180>,
    approaches: History<Exit, 64, 45>,
    previous_failures: History<Exit, 32, 30>,
    repeated_failures: History<Exit, 32, 180>,
    verified_probes: History<(Position, Position), 32, 900>,
    risky_landings: History<(Node, i32), 32, 60>,
    routes: route_memory::Routes,
    pub(crate) cache_hits: u32,
    ignore_history: bool,
    preferred_floor: Option<i32>,
    // Координаты NPC и выбранная точка посетителя фиксируются до конца попытки.
    pub(crate) dialog_goal: Option<(Position, Position)>,
    #[cfg(any(windows, test))]
    sector_backups: std::collections::BTreeMap<Position, Position>,
    actors: Vec<Position>,
    approach_guard: Option<(Position, i32)>,
    obstructions: Vec<Obstruction>,
    collisions: Vec<Obstruction>,
    // Только резерв той же обзорной точки наследует оставшееся время запретов.
    sector_obstacles: HashMap<Position, Vec<Obstruction>>,
    bounds: Option<CityBounds>,
    // Ключи задают область возврата, значения — запас до края в шагах сетки.
    returnable: Option<HashMap<Node, u8>>,
}

impl Navigator {
    pub(crate) fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            observations: HashMap::new(),
            corridors: Default::default(),
            passages: passages::Cache::default(),
            directory: directory.into(),
            database: None,
            memory: Default::default(),
            doors: Default::default(),
            tiles: Default::default(),
            regions: Vec::new(),
            blocked: Vec::new(),
            recent_stalls: Default::default(),
            difficult_areas: Default::default(),
            approaches: Default::default(),
            previous_failures: Default::default(),
            repeated_failures: Default::default(),
            verified_probes: Default::default(),
            risky_landings: Default::default(),
            routes: Default::default(),
            cache_hits: 0,
            ignore_history: false,
            preferred_floor: None,
            dialog_goal: None,
            #[cfg(any(windows, test))]
            sector_backups: Default::default(),
            actors: Vec::new(),
            approach_guard: None,
            obstructions: Vec::new(),
            collisions: Vec::new(),
            sector_obstacles: HashMap::new(),
            bounds: None,
            returnable: None,
        }
    }

    pub(crate) fn directory(&self) -> &Path {
        &self.directory
    }

    /// До начала обхода выбираем опорную клетку в каждом доступном секторе.
    /// Временные препятствия учитываем позже, при прокладке пути к ней.
    #[cfg(any(windows, test))]
    pub(crate) fn city_sectors(
        &mut self,
        start: Position,
        bounds: CityBounds,
    ) -> Result<Vec<Position>, String> {
        use std::collections::BTreeMap;

        const SIDE: i32 = 640;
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

    #[cfg(any(windows, test))]
    pub(crate) fn take_sector_backup(&mut self, primary: Position) -> Option<Position> {
        let backup = self.sector_backups.remove(&primary)?;
        let now = Instant::now();
        self.sector_obstacles.retain(|_, areas| {
            areas.retain(|area| now < area.until);
            !areas.is_empty()
        });
        if !self.obstructions.is_empty() {
            self.sector_obstacles
                .insert(backup, self.obstructions.clone());
        }
        Some(backup)
    }

    pub(crate) fn begin_sector(&mut self, point: Position) {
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

    pub(crate) fn has_start_layer(&mut self, position: Position) -> Result<bool, String> {
        Ok(self.node_at(position)?.is_some())
    }

    pub(crate) fn nearest_height(&mut self, point: Position) -> Result<Option<i32>, String> {
        Ok(match self.surface_at(point, Level::Nearest)? {
            CellState::Surface(floor) => Some(floor.height),
            _ => None,
        })
    }

    // Только для обратного хода по двум отчётам одной команды. Слой ниже
    // Pawn проверяем на препятствия, но не используем как высоту назначения.
    pub(crate) fn can_reverse_trace(
        &mut self,
        current: Position,
        back: Position,
    ) -> Result<bool, String> {
        if !(16 * 16..=320 * 320).contains(&distance_squared(current, back))
            || current[2].abs_diff(back[2]) > 12
            || self
                .bounds
                .is_none_or(|b| !b.contains(current) || !b.contains(back))
            || !self.actors_clear(current, back)
            || !self.doors.clear(current, back)
            || self.passage_to(back).is_some()
        {
            return Ok(false);
        }
        let Some(anchor) = self.node_at(back)? else {
            return Ok(false);
        };
        if anchor.z.abs_diff(back[2]) > 96 {
            return Ok(false);
        }
        let mut node = anchor;
        for (dx, dy) in line_steps(back, current) {
            // След должен совпадать с проходимым направлением исходного
            // движения. При пересечении угла проверяем обе стороны.
            let Some(next) = self.step(node, dx, dy, &mut false)? else {
                return Ok(false);
            };
            let drop = current[2].saturating_sub(next.z);
            if !(-32..=352).contains(&drop) {
                return Ok(false);
            }
            if self.step(next, -dx, -dy, &mut false)? != Some(node) {
                // На ровном клиентском следе карта иногда показывает спуск
                // с односторонними ступенями далеко под ногами персонажа.
                if dx != 0 && dy != 0
                    || next.z >= node.z
                    || current[2].saturating_sub(node.z) < MAX_CLIMB
                    || self.exit_blocked(next, (-dx, -dy))
                    || !self.doors.clear(world_position(next), world_position(node))
                {
                    return Ok(false);
                }
            }
            node = next;
        }
        if current[2].saturating_sub(node.z) <= FLOOR_TOLERANCE {
            return Ok(false);
        }
        Ok(anchor.nswe == FLAG_ALL)
    }

    // Только соседние фактические отметки. Когда обе оказались над
    // просадкой, проверяем нижний рельеф, не подменяя им высоту Pawn.
    pub(crate) fn traced_step(&mut self, here: Position, back: Position) -> Result<bool, String> {
        if here[2].abs_diff(back[2]) > 12
            || distance_squared(here, back) > 320 * 320
            || !self.actors_clear(here, back)
            || self
                .bounds
                .is_some_and(|b| !b.contains(here) || !b.contains(back))
            || self.passage_to(back).is_some()
        {
            return Ok(false);
        }
        if self.has_start_layer(here)? && self.has_start_layer(back)? {
            return self.can_walk(here, back);
        }
        let CellState::Surface(surface) = self.surface_at(here, Level::Nearest)? else {
            return Ok(false);
        };
        let mut node = Node::new(geo_x(here[0]), geo_y(here[1]), surface);
        if !(-32..=352).contains(&here[2].saturating_sub(node.z)) {
            return Ok(false);
        }
        for (dx, dy) in line_steps(here, back) {
            let Some(next) = self.step(node, dx, dy, &mut false)? else {
                return Ok(false);
            };
            if !(-32..=352).contains(&here[2].saturating_sub(next.z))
                || self.step(next, -dx, -dy, &mut false)? != Some(node)
            {
                return Ok(false);
            }
            node = next;
        }
        Ok(self.nearest_height(back)? == Some(node.z))
    }

    // У разрыва нет ребра A* из текущей клетки. Разрешён только короткий
    // возврат к недавней позиции на той же физической высоте.
    pub(crate) fn can_retrace_threshold(
        &mut self,
        position: Position,
        previous: Position,
    ) -> Result<bool, String> {
        if !(16 * 16..=48 * 48).contains(&distance_squared(position, previous))
            || position[2].abs_diff(previous[2]) > 16
            || !self.actors_clear(position, previous)
            || self.bounds.is_some_and(|bounds| !bounds.contains(previous))
        {
            return Ok(false);
        }
        let Some(node) = self.node_at(previous)? else {
            return Ok(false);
        };
        if node.z.abs_diff(previous[2]) >= MAX_CLIMB as u32 {
            return Ok(false);
        }
        let mut x = geo_x(position[0]);
        let mut y = geo_y(position[1]);
        if (x, y) == (node.geo_x, node.geo_y) {
            return Ok(false);
        }
        for (dx, dy) in line_steps(position, previous) {
            let CellState::Surface(floor) = self.lookup(x, y, position[2], Level::Nearest)? else {
                return Ok(false);
            };
            // Проверяем всю полосу просадки, включая направления выхода.
            // Стена, лестница и более глубокий обрыв под исключение не попадают.
            let drop = position[2].saturating_sub(floor.height);
            let required = match (dx, dy) {
                (1, 0) => FLAG_E,
                (-1, 0) => FLAG_W,
                (0, 1) => FLAG_S,
                (0, -1) => FLAG_N,
                _ => return Ok(false),
            };
            if !(FLOOR_TOLERANCE + 1..=FLOOR_TOLERANCE + 2 * CELL_SIZE).contains(&drop)
                || floor.nswe & required == 0
            {
                return Ok(false);
            }
            x += dx;
            y += dy;
        }
        for &(dx, dy) in &DIRECTIONS[..4] {
            if self.step(node, dx, dy, &mut false)?.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    // Для глубокой просадки нужны две опоры и непрерывный обход по обоим
    // краям разрыва. Изолированный нижний этаж не разрешает пробное движение.
    fn gap_exit(
        &mut self,
        start: Position,
        bounds: CityBounds,
    ) -> Result<Option<Position>, String> {
        let CellState::Surface(floor) = self.surface_at(start, Level::Nearest)? else {
            return Ok(None);
        };
        if floor.nswe != FLAG_ALL || start[2].saturating_sub(floor.height) <= 160 {
            return Ok(None);
        }
        self.verified_probes.expire();
        let mut best = None;
        for axis in 0..2 {
            let offset = |along: i32, across: i32| {
                let mut point = start;
                point[axis] += along * CELL_SIZE;
                point[1 - axis] += across * CELL_SIZE;
                point
            };
            let mut banks = [offset(-1, 0), offset(1, 0)];
            let mut supported = true;
            for bank in &mut banks {
                let Some(node) = self.node_at(*bank)? else {
                    supported = false;
                    break;
                };
                if !bounds.contains(*bank) || node.z.abs_diff(start[2]) > 32 {
                    supported = false;
                    break;
                }
                bank[2] = node.z;
            }
            if !supported || banks[0][2].abs_diff(banks[1][2]) > 24 {
                continue;
            }
            // Расширяем только поперечные полосы, без загрузки всего квадрата.
            for sign in [-1, 1] {
                let mut bridged = false;
                for width in [1, 2, 4, 8] {
                    let a = offset(-1, sign * width);
                    let b = offset(1, sign * width);
                    if !bounds.contains(a)
                        || !bounds.contains(b)
                        || !self.can_walk(banks[0], a)?
                        || !self.can_walk(banks[1], b)?
                    {
                        break;
                    }
                    if self.can_walk(a, b)?
                        && self.can_walk(b, a)?
                        && self
                            .node_at(offset(0, sign * width))?
                            .is_some_and(|n| n.z.abs_diff(start[2]) <= 32)
                    {
                        bridged = true;
                        break;
                    }
                }
                if !bridged {
                    supported = false;
                    break;
                }
            }
            if !supported {
                continue;
            }
            for (sign, bank) in [-1, 1].into_iter().zip(banks) {
                let mut exit = offset(2 * sign, 0);
                let ahead = offset(3 * sign, 0);
                let Some(node) = self.node_at(exit)? else {
                    continue;
                };
                exit[2] = node.z;
                if !bounds.contains(ahead)
                    || node.z.abs_diff(start[2]) > 32
                    || node.z.abs_diff(bank[2]) > 24
                    || !self.actors_clear(start, exit)
                    || !self.can_walk(bank, exit)?
                    || !self.can_walk(exit, bank)?
                    || !self.can_walk(exit, ahead)?
                    || self
                        .node_at(ahead)?
                        .is_none_or(|n| n.z.abs_diff(start[2]) > 32)
                {
                    continue;
                }
                let score = (
                    !self.verified_probes.contains(&(start, exit)),
                    node.z.abs_diff(start[2]),
                    exit,
                );
                best = Some(best.map_or(score, |old| std::cmp::min(old, score)));
            }
        }
        Ok(best.map(|(_, _, exit)| exit))
    }

    pub(crate) fn record_probe(&mut self, start: Position, exit: Position, confirmed: bool) {
        if confirmed {
            self.verified_probes.insert((start, exit));
        } else {
            self.verified_probes.remove(&(start, exit));
        }
    }

    // Если под улицей виден только нижний слой, высоту Pawn берём из наблюдения.
    // Это разовая проверка выхода, без добавления переходов между этажами в A*.
    fn observed_level_exit(
        &mut self,
        start: Position,
        bounds: CityBounds,
    ) -> Result<Option<Position>, String> {
        let CellState::Surface(lower) = self.surface_at(start, Level::Nearest)? else {
            return Ok(None);
        };
        let depth = start[2].saturating_sub(lower.height);
        if !(FLOOR_TOLERANCE + 1..=352).contains(&depth) || lower.nswe != FLAG_ALL {
            return Ok(None);
        }

        let mut best = None;
        for &(dx, dy) in &DIRECTIONS[..4] {
            let at = |along: i32, side: i32| {
                [
                    start[0] + (along * dx - side * dy) * CELL_SIZE,
                    start[1] + (along * dy + side * dx) * CELL_SIZE,
                    start[2],
                ]
            };
            // До 192 единиц до края площадки. Не перескакиваем через
            // неизвестную клетку, стену или смену рельефа под персонажем.
            for cells in 1..=12 {
                let edge = at(cells, 0);
                if !bounds.contains(edge) {
                    break;
                }
                let CellState::Surface(surface) = self.surface_at(edge, Level::Nearest)? else {
                    break;
                };
                if surface.height.abs_diff(lower.height) <= 16 && surface.nswe == FLAG_ALL {
                    continue;
                }

                let landing = at(cells + 1, 0);
                let ahead = at(cells + 2, 0);
                if surface.height.abs_diff(start[2]) <= 16
                    && bounds.contains(ahead)
                    && self.actors_clear(start, landing)
                    && self.passage_to(landing).is_none()
                    && self.level_landing(edge, landing, ahead, lower.height, (dx, dy))?
                {
                    let score = (cells, landing);
                    best = Some(best.map_or(score, |old| std::cmp::min(old, score)));
                }
                break;
            }
        }
        Ok(best.map(|(_, point)| point))
    }

    fn level_landing(
        &mut self,
        edge: Position,
        landing: Position,
        ahead: Position,
        lower: i32,
        (dx, dy): (i32, i32),
    ) -> Result<bool, String> {
        // Нижний слой должен продолжаться под краем отдельной площадки.
        // Один перепад высоты у уступа недостаточен для такого выхода.
        let CellState::Surface(under) =
            self.surface_below(geo_x(edge[0]), geo_y(edge[1]), lower + MAX_CLIMB)?
        else {
            return Ok(false);
        };
        if under.height.abs_diff(lower) > 16 || under.nswe != FLAG_ALL {
            return Ok(false);
        }
        for side in [-1, 0, 1] {
            let point = [
                landing[0] - side * dy * CELL_SIZE,
                landing[1] + side * dx * CELL_SIZE,
                landing[2],
            ];
            let Some(node) = self.node_at(point)? else {
                return Ok(false);
            };
            if node.z.abs_diff(point[2]) > 16 || node.nswe != FLAG_ALL {
                return Ok(false);
            }
        }
        Ok(self.can_walk(edge, ahead)?
            && self.can_walk(ahead, edge)?
            && self
                .node_at(ahead)?
                .is_some_and(|node| node.z.abs_diff(ahead[2]) <= 16))
    }

    // При входе в мир истории ещё нет. Сначала проверяем неглубокий порог.
    pub(crate) fn threshold_start(
        &mut self,
        start: Position,
        bounds: CityBounds,
    ) -> Result<Option<Position>, String> {
        if !bounds.contains(start) || self.has_start_layer(start)? {
            return Ok(None);
        }
        let mut best = None;
        for &(dx, dy) in &DIRECTIONS[..4] {
            for cells in 1..=3 {
                let point = [
                    start[0] + dx * cells * CELL_SIZE,
                    start[1] + dy * cells * CELL_SIZE,
                    start[2],
                ];
                if !bounds.contains(point) || !self.can_retrace_threshold(start, point)? {
                    continue;
                }
                let ahead = [point[0] + dx * 32, point[1] + dy * 32, point[2]];
                if !bounds.contains(ahead) || !self.can_merge(point, ahead)? {
                    continue;
                }
                let Some(floor) = self.node_at(ahead)? else {
                    continue;
                };
                if floor.z.abs_diff(start[2]) <= 32 {
                    let score = ((FLAG_ALL & !floor.nswe).count_ones(), cells, point);
                    best = Some(best.map_or(score, |old| std::cmp::min(old, score)));
                }
            }
        }
        if let Some((_, _, point)) = best {
            return Ok(Some(point));
        }
        if let Some(exit) = self.gap_exit(start, bounds)? {
            return Ok(Some(exit));
        }
        self.observed_level_exit(start, bounds)
    }

    pub(crate) fn city_route_failure(&mut self, goal: Position) -> Result<&'static str, String> {
        let Some(node) = self.node_at(goal)? else {
            return Ok("no_matching_layer");
        };
        Ok(
            match self.returnable.as_ref().and_then(|nodes| nodes.get(&node)) {
                None => "outside_return_area",
                Some(&RETURN_ONLY) => "outside_start_area",
                Some(_) => "no_passable_route",
            },
        )
    }

    pub(crate) fn costly_layer_detour(
        &self,
        from: Position,
        to: Position,
        points: &[Position],
    ) -> bool {
        let direct = (distance_squared(from, to) as f64).sqrt();
        from[2].abs_diff(to[2]) > 128
            && direct <= 1600.0
            && passages::route_cost(from, points) > (direct * 2.0).max(960.0)
    }

    // Считаем отклонение от коридора высот и максимальное удаление
    // от цели. Для единственного пути к NPC эти штрафы не применяются.
    pub(crate) fn sector_cost(from: Position, to: Position, points: &[Position]) -> f64 {
        let direct = (distance_squared(from, to) as f64).sqrt();
        let mut away = 0.0_f64;
        let mut excursion = 0;
        for &point in points {
            away = away.max((distance_squared(point, to) as f64).sqrt() - direct);
            let level = point[2].clamp(from[2].min(to[2]), from[2].max(to[2]));
            excursion = excursion.max(point[2].abs_diff(level));
        }
        passages::route_cost(from, points) + away + 4.0 * f64::from(excursion.saturating_sub(96))
    }

    pub(crate) fn sector_detour(from: Position, to: Position, points: &[Position]) -> bool {
        let direct = (distance_squared(from, to) as f64).sqrt();
        Self::sector_cost(from, to, points) > (direct * 2.5).max(1536.0)
    }

    // Короткая разведка не меняет план проходов. Отсутствие результата
    // в малом поле не доказывает недоступность точки.
    pub(crate) fn bounded_path(
        &mut self,
        from: Position,
        to: Position,
        radius: u32,
    ) -> Result<Option<Vec<Position>>, String> {
        if self
            .bounds
            .is_some_and(|bounds| !bounds.contains(from) || !bounds.contains(to))
        {
            return Ok(None);
        }
        let (Some(start), Some(goal)) = (self.node_at(from)?, self.node_at(to)?) else {
            return Ok(None);
        };
        let finish = Finish {
            radius,
            sides: ApproachSides::default(),
        };
        match self.search(start, goal, from, to, finish, (SEARCH_MARGINS[0], 4096))? {
            Route::Found(points) => Ok(Some(points)),
            _ => Ok(None),
        }
    }

    pub(crate) fn excessive_detour(from: Position, to: Position, points: &[Position]) -> bool {
        let direct = (distance_squared(from, to) as f64).sqrt();
        passages::route_cost(from, points) > (direct * 4.0).max(1536.0)
    }

    // До центра NPC проход может отсутствовать. Движение заканчивается
    // на проверенном полу со стороны посетителя, дальше нужен ответ NPC.
    pub(crate) fn dialog_approach(
        &mut self,
        from: Position,
        to: Position,
        retry: bool,
    ) -> Result<Route, String> {
        self.dialog_goal = None;
        self.approach_guard = None;
        self.passages.planned.clear();
        if self.bounds.is_some_and(|bounds| !bounds.contains(to)) {
            return Ok(Route::Unreachable);
        }
        if !retry && self.dialog_position(from, to)? {
            self.dialog_goal = Some((to, from));
            return Ok(Route::Found(Vec::new()));
        }

        if distance_squared(from, to) <= 512 * 512 {
            if let Some(path) = self.local_dialog(from, to, retry)? {
                self.dialog_goal = Some((to, *path.last().unwrap()));
                return Ok(Route::Found(path));
            }
        }
        let mut candidates = Vec::new();
        let mut outer = None;
        for (dx, dy) in DIRECTIONS {
            for steps in 2..=9 {
                let x = world_x(geo_x(to[0]) + steps * dx);
                let y = world_y(geo_y(to[1]) + steps * dy);
                let Some(node) = self.node_at([x, y, to[2]])? else {
                    continue;
                };
                let point = world_position(node);
                let travel = distance_squared(from, point);
                if (retry && travel < 56 * 56)
                    || self
                        .returnable
                        .as_ref()
                        .is_some_and(|map| map.get(&node) == Some(&RETURN_ONLY))
                    || !self.dialog_position(point, to)?
                {
                    continue;
                }
                // Сначала обычная дальность разговора, затем край прилавка.
                let extended = distance_squared(point, to) > 80 * 80;
                if extended {
                    if outer.is_none_or(|(_, previous, _)| travel < previous) {
                        outer = Some((extended, travel, point));
                    }
                } else {
                    candidates.push((extended, travel, point));
                }
            }
        }
        candidates.sort_unstable();
        // Внутренние клетки могут быть заперты за стойкой вместе с NPC.
        // Оставляем одну из трёх проверок для внешней стороны.
        if let Some(point) = outer {
            candidates.truncate(2);
            candidates.push(point);
        }
        let mut best = None;
        let mut failure = Route::Unreachable;
        for (_, _, point) in candidates.into_iter().take(3) {
            match self.route_with_passages(from, point, 0, &mut |_| Ok(()))? {
                Route::Found(points) => {
                    let cost = passages::route_cost(from, &points);
                    if best
                        .as_ref()
                        .is_none_or(|(previous, _, _)| cost < *previous)
                    {
                        best = Some((cost, points, self.passages.planned.clone()));
                    }
                }
                Route::Unreachable => {}
                error => failure = error,
            }
        }
        if let Some((_, points, planned)) = best {
            self.passages.planned = planned;
            self.dialog_goal = Some((to, points.last().copied().unwrap_or(from)));
            return Ok(Route::Found(points));
        }
        Ok(failure)
    }

    pub(crate) fn can_request_dialog(
        &mut self,
        from: Position,
        to: Position,
    ) -> Result<bool, String> {
        Ok(self.dialog_goal.is_some_and(|(npc, _)| npc == to) && self.dialog_position(from, to)?)
    }

    pub(crate) fn dialog_position(&mut self, from: Position, to: Position) -> Result<bool, String> {
        // 150 — предел пробы, а не доказательство досягаемости через препятствие.
        Ok(from[2].abs_diff(to[2]) <= 40
            && distance_squared(from, to) <= 150 * 150
            && self.bounds.is_none_or(|bounds| bounds.contains(from))
            && self.doors.clear(from, to)
            && self.actors_clear(from, from)
            && self
                .node_at(from)?
                .is_some_and(|floor| floor.z.abs_diff(to[2]) <= 40))
    }

    pub(crate) fn update_actors(&mut self, positions: impl Iterator<Item = Position>) {
        self.actors.clear();
        self.actors.extend(positions);
        // Один индекс на снимок вместо перебора всей сцены на каждом ребре A*.
        self.actors.sort_unstable_by_key(|point| point[0]);
    }

    pub(crate) fn actors_clear(&self, from: Position, to: Position) -> bool {
        self.actors_clear_at(from, to, ACTOR_CLEARANCE)
    }

    fn actors_clear_at(&self, from: Position, to: Position, clearance: i32) -> bool {
        if !self.doors.clear(from, to) {
            return false;
        }
        if self
            .approach_guard
            .is_some_and(|(target, gap)| crosses_actor(from, to, target, gap))
        {
            return false;
        }
        if self
            .obstructions
            .iter()
            .any(|area| crosses_actor(from, to, area.center, area.radius))
        {
            return false;
        }
        if self.actors.is_empty() {
            return true;
        }
        let min_x = from[0].min(to[0]).saturating_sub(clearance);
        let max_x = from[0].max(to[0]).saturating_add(clearance);
        let first = self.actors.partition_point(|point| point[0] < min_x);
        for &actor in &self.actors[first..] {
            if actor[0] > max_x {
                break;
            }
            if actor[1] < from[1].min(to[1]).saturating_sub(clearance)
                || actor[1] > from[1].max(to[1]).saturating_add(clearance)
            {
                continue;
            }
            if crosses_actor(from, to, actor, clearance) {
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
        self.expire_obstruction();
        self.approach_guard = None;
        let search_limit = self
            .bounds
            .map_or((SEARCH_MARGINS[2] * CELL_SIZE) as u32, |bounds| {
                bounds.radius * 2
            });
        if self
            .bounds
            .is_some_and(|bounds| !bounds.contains(from) || !bounds.contains(to))
        {
            return Ok(Route::Unreachable);
        }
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
        if self.returnable.as_ref().is_some_and(|nodes| {
            !nodes.contains_key(&goal) && !self.passages.same_area(start, goal)
        }) {
            return Ok(Route::Unreachable);
        }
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
        let mut direct = None;
        let mut risk = 0;
        let mut steps = line_steps(from, to);
        loop {
            let point = world_position(current);
            if distance_squared(point, to) <= radius_squared
                && self.actors_clear(from, point)
                && self.clear_shortcut(from, start, point, current)?
                && self.clear_shortcut(point, current, to, goal)?
            {
                let end = self.finish_point(from, point, to, radius)?;
                // На коротком выходе из дверей лишний поворот опаснее близости стены.
                if risk < 10 || (risk < 20 && distance_squared(from, point) <= 96 * 96) {
                    return Ok(Route::Found(vec![end]));
                }
                direct = Some(end);
                break;
            }
            let Some((dx, dy)) = steps.next() else {
                break;
            };
            let mut missing = false;
            let Some(next) = self.step(current, dx, dy, &mut missing)? else {
                break;
            };
            if risk < 20 {
                risk = risk.max(self.terrain_cost(current, next) + self.edge_cost(current)?);
            }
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
            let extent = if margin == SEARCH_MARGINS[2] && self.bounds.is_some() {
                (search_limit as i32).div_euclid(CELL_SIZE) + 1
            } else {
                margin
            };
            let finish = Finish {
                radius,
                sides: ApproachSides::default(),
            };
            match self.search(start, goal, from, to, finish, (extent, MAX_EXPANDED))? {
                Route::Found(mut waypoints) => {
                    if let Some((last, prefix)) = waypoints.split_last_mut() {
                        let previous = prefix.last().copied().unwrap_or(from);
                        *last = self.finish_point(previous, *last, to, radius)?;
                    }
                    return Ok(Route::Found(waypoints));
                }
                _ if direct.is_some() => return Ok(Route::Found(direct.into_iter().collect())),
                Route::BudgetExceeded => return Ok(Route::BudgetExceeded),
                other => outcome = other,
            }
        }
        Ok(outcome)
    }

    /// Один локальный A* выбирает доступный финиш среди всех оставшихся направлений.
    pub(crate) fn alternate_approach(
        &mut self,
        from: Position,
        target: Position,
        radius: u32,
        sides: ApproachSides,
    ) -> Result<Route, String> {
        self.passages.planned.clear();
        self.approach_guard = None;
        if self
            .bounds
            .is_some_and(|bounds| !bounds.contains(from) || !bounds.contains(target))
        {
            return Ok(Route::Unreachable);
        }
        if !self.covers_route(from, target, radius)? {
            return Ok(Route::UnknownArea);
        }
        let (Some(start), Some(goal)) = (self.node_at(from)?, self.node_at(target)?) else {
            return Ok(Route::Unreachable);
        };
        // IG не сообщает габариты. Оставляем место для финиша внутри радиуса
        // и защищаем центр от срезов и при поиске, и на ранних поворотах.
        let gap = (radius - radius / 3).min(ACTOR_CLEARANCE as u32);
        self.approach_guard = Some((target, gap as i32));
        let finish = Finish {
            radius: if radius <= ACTOR_CLEARANCE as u32 {
                radius
            } else {
                radius - (radius / 3).min(CELL_SIZE as u32)
            },
            sides,
        };
        let result = self.search(
            start,
            goal,
            from,
            target,
            finish,
            (SEARCH_MARGINS[0], MAX_EXPANDED),
        );
        if !matches!(&result, Ok(Route::Found(points)) if !points.is_empty()) {
            self.approach_guard = None;
        }
        result
    }

    // У границы радиуса последний отчёт клиента может отстать от точки.
    // Ищем запас в одну клетку без повторного A* и без сближения вплотную.
    fn finish_point(
        &mut self,
        previous: Position,
        end: Position,
        target: Position,
        radius: u32,
    ) -> Result<Position, String> {
        let margin = (radius / 3).min(CELL_SIZE as u32);
        let preferred = radius - margin;
        if radius == SECTOR_RADIUS && self.returnable.is_some() {
            return self.sector_finish(previous, end, target, radius - 2 * CELL_SIZE as u32);
        }
        let minimum = (radius / 2).min(ACTOR_CLEARANCE as u32);
        // Если достаточно дойти до центра стартовой клетки, сохраняем этот шаг.
        if margin == 0
            || (geo_x(previous[0]) == geo_x(end[0]) && geo_y(previous[1]) == geo_y(end[1]))
            || distance_squared(end, target) <= u128::from(preferred).pow(2)
        {
            return Ok(end);
        }
        let Some(node) = self.node_at(end)? else {
            return Ok(end);
        };
        for (dx, dy) in DIRECTIONS {
            let Some(neighbor) = self.step(node, dx, dy, &mut false)? else {
                continue;
            };
            let point = world_position(neighbor);
            let distance = distance_squared(point, target);
            if distance >= u128::from(minimum).pow(2)
                && distance_squared([point[0], point[1], target[2]], target)
                    >= (CELL_SIZE as u128 / 2).pow(2)
                && distance <= u128::from(preferred).pow(2)
                && self.can_walk(previous, point)?
                && self.clear_to_target(point, target)?
            {
                return Ok(point);
            }
        }
        Ok(end)
    }

    // Первый допустимый финиш на границе радиуса может попасть в тесный проход.
    // Сдвигаем его в сторону площадки, сохраняя проверенный последний отрезок.
    fn sector_finish(
        &mut self,
        previous: Position,
        end: Position,
        target: Position,
        preferred: u32,
    ) -> Result<Position, String> {
        let Some(mut node) = self.node_at(end)? else {
            return Ok(end);
        };
        let mut best = end;
        let Some(&initial_gap) = self.returnable.as_ref().and_then(|nodes| nodes.get(&node)) else {
            return Ok(end);
        };
        if initial_gap == RETURN_ONLY {
            return Ok(end);
        }
        let mut gap = initial_gap;
        let limit = u128::from(preferred).pow(2);
        for (dx, dy) in line_steps(end, target) {
            if gap == OPEN_STEPS && distance_squared(best, target) <= limit {
                break;
            }
            let Some(next) = self.step(node, dx, dy, &mut false)? else {
                break;
            };
            node = next;
            let point = world_position(node);
            let clearance = self.returnable.as_ref().unwrap()[&node];
            if clearance != RETURN_ONLY
                && (clearance >= gap || (clearance >= 2 && distance_squared(best, target) > limit))
                && (clearance > gap || distance_squared(best, target) > limit)
                && distance_squared(point, target) <= limit
                && self.can_walk(previous, point)?
                && self.clear_to_target(point, target)?
            {
                gap = clearance;
                best = point;
            }
        }
        Ok(best)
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
                let covered = if let Some(db) = &self.database {
                    self.tiles.has_region(db, region_x, region_y)?
                } else {
                    self.region_file(region_x, region_y)?.is_some()
                };
                if !covered {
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

    // Штрафы меняют приоритет A*, но сохраняют единственный выход.
    // У городского обхода уже есть расстояния до границ. На остальной
    // карте оцениваем опору вокруг текущей клетки без заливки всего региона.
    fn edge_cost(&mut self, node: Node) -> Result<u32, String> {
        if self.returnable.is_some() {
            return Ok(0);
        }
        for (index, &(dx, dy)) in DIRECTIONS[..4].iter().enumerate() {
            let neighbor = self.terrain_step(node, dx, dy, &mut false)?;
            if node.exposed_side(index, neighbor) {
                return Ok(EDGE_PENALTY);
            }
        }
        Ok(0)
    }

    fn terrain_cost(&self, from: Node, to: Node) -> u32 {
        let slope = from.z.abs_diff(to.z).saturating_sub(CELL_SIZE as u32);
        let gap = self
            .returnable
            .as_ref()
            .and_then(|map| map.get(&to))
            .copied();
        let walls = (FLAG_ALL & !to.nswe).count_ones();
        let narrow = gap.map_or(2 * walls, |width| 3 * u32::from(4u8.saturating_sub(width)));
        let stall = if self.difficult_area(to) { 40 } else { 0 };
        let transition = if self.risky_landings.is_empty() || self.ignore_history {
            0
        } else if self
            .risky_landings
            .contains(&(to, (to.z - from.z).signum()))
        {
            320
        } else if self.risky_boundary(from, to) {
            240
        } else {
            0
        };
        let cost = walls + narrow + slope + stall + transition;
        let cost = self.corridors.adjust_cost(to, cost) + self.collision_cost(world_position(to));
        if self.ignore_history {
            cost
        } else {
            let edge = (from, (to.geo_x - from.geo_x, to.geo_y - from.geo_y));
            let penalty = if !self.approaches.is_empty() && self.approaches.contains(&edge) {
                240
            } else {
                0
            };
            self.memory.adjust(from, to, cost) + penalty
        }
    }

    fn search(
        &mut self,
        start: Node,
        goal: Node,
        origin: Position,
        target: Position,
        finish: Finish,
        (margin, limit): (i32, usize),
    ) -> Result<Route, String> {
        let radius = finish.radius;
        // Координаты геодаты начинаются с нуля: за этой границей файлов нет
        // и быть не может, поэтому поле поиска туда не расширяем.
        let mut min_x = (start.geo_x.min(goal.geo_x) - margin).max(0);
        let mut max_x = start.geo_x.max(goal.geo_x) + margin;
        let mut min_y = (start.geo_y.min(goal.geo_y) - margin).max(0);
        let mut max_y = start.geo_y.max(goal.geo_y) + margin;
        if let Some(bounds) = self.bounds {
            let radius = bounds.radius as i32;
            min_x = min_x.max(geo_x(bounds.center[0] - radius));
            max_x = max_x.min(geo_x(bounds.center[0] + radius));
            min_y = min_y.max(geo_y(bounds.center[1] - radius));
            max_y = max_y.min(geo_y(bounds.center[1] + radius));
        }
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
                && finish.sides.allows(position, target)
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
            if expanded > limit {
                return Ok(Route::BudgetExceeded);
            }
            // Прямые шаги дают одновременно запас до кромки и опоры для диагоналей.
            let mut adjacent = [None; 4];
            let mut edge_cost = 0;
            for (index, &(dx, dy)) in DIRECTIONS[..4].iter().enumerate() {
                let x = node.geo_x + dx;
                let y = node.geo_y + dy;
                if x < min_x || x > max_x || y < min_y || y > max_y {
                    continue;
                }
                let neighbor = self.step(node, dx, dy, &mut unknown_area)?;
                adjacent[index] = neighbor;
                if self.returnable.is_none() && node.exposed_side(index, neighbor) {
                    edge_cost = EDGE_PENALTY;
                }
            }
            for (index_in_ring, (dx, dy)) in DIRECTIONS.into_iter().enumerate() {
                let next_x = node.geo_x + dx;
                let next_y = node.geo_y + dy;
                if next_x < min_x || next_x > max_x || next_y < min_y || next_y > max_y {
                    continue;
                }
                let neighbor = if index_in_ring < 4 {
                    adjacent[index_in_ring]
                } else {
                    let horizontal = adjacent[usize::from(dx < 0)];
                    let vertical = adjacent[2 + usize::from(dy < 0)];
                    self.diagonal(node, (dx, dy), horizontal, vertical, &mut unknown_area)?
                };
                let Some(next) = neighbor else {
                    continue;
                };
                let departure = if id == 0 { origin } else { position };
                if !self.actors_clear(departure, world_position(next)) {
                    continue;
                }
                let step_cost = if dx != 0 && dy != 0 { 14 } else { 10 };
                let candidate = cost + step_cost + edge_cost + self.terrain_cost(node, next);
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

    fn diagonal(
        &mut self,
        node: Node,
        direction: (i32, i32),
        horizontal: Option<Node>,
        vertical: Option<Node>,
        unknown_area: &mut bool,
    ) -> Result<Option<Node>, String> {
        let (Some(horizontal), Some(vertical)) = (horizontal, vertical) else {
            return Ok(None);
        };
        if self.exit_blocked(node, direction) {
            return Ok(None);
        }
        let (dx, dy) = direction;
        let first = self.step(horizontal, 0, dy, unknown_area)?;
        let second = self.step(vertical, dx, 0, unknown_area)?;
        Ok(first.filter(|next| {
            Some(*next) == second
                && node.allows_height(next.z)
                && self
                    .doors
                    .clear(world_position(node), world_position(*next))
        }))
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
            let horizontal = self.step(node, dx, 0, unknown_area)?;
            let vertical = self.step(node, 0, dy, unknown_area)?;
            return self.diagonal(node, (dx, dy), horizontal, vertical, unknown_area);
        }
        if self.exit_blocked(node, (dx, dy)) {
            return Ok(None);
        }
        let Some(next) = self.terrain_step(node, dx, dy, unknown_area)? else {
            return Ok(None);
        };
        if self.preferred_floor.is_some_and(|floor| next.z < floor)
            || !self.doors.clear(world_position(node), world_position(next))
            || self.returnable.as_ref().is_some_and(|nodes| {
                !nodes.contains_key(&next) && !self.passages.same_area(node, next)
            })
        {
            return Ok(None);
        }
        Ok(Some(next))
    }

    fn terrain_step(
        &mut self,
        node: Node,
        dx: i32,
        dy: i32,
        unknown_area: &mut bool,
    ) -> Result<Option<Node>, String> {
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
        if self
            .bounds
            .is_some_and(|bounds| !bounds.contains([world_x(next_x), world_y(next_y), node.z]))
        {
            return Ok(None);
        }
        match self.surface_below(next_x, next_y, node.z + MAX_CLIMB)? {
            // Для плоского блока и блока с одной высотой `surface_below`
            // возвращает слой без проверки предела подъёма, поэтому высоту
            // проверяем здесь. Спуск ограничен отдельно: через край обрыва
            // прямой переход запрещён.
            CellState::Surface(surface) if node.allows_height(surface.height) => {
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
        if !self.doors.clear(from, to) {
            return Ok(false);
        }
        // Длинный ровный пандус проходим одной командой. На гребне или
        // во впадине оставляем опору, даже если высоты концов совпадают.
        let start = current;
        let dx = i64::from(goal.geo_x - start.geo_x);
        let dy = i64::from(goal.geo_y - start.geo_y);
        let rise = i64::from(goal.z - start.z);
        let length_squared = dx * dx + dy * dy;
        let mut missing = false;
        for (step_x, step_y) in line_steps(from, to) {
            let Some(next) = self.step(current, step_x, step_y, &mut missing)? else {
                return Ok(false);
            };
            if rise != 0 || next.z != start.z {
                let projection = i64::from(next.geo_x - start.geo_x) * dx
                    + i64::from(next.geo_y - start.geo_y) * dy;
                let error = i64::from(next.z - start.z) * length_squared - rise * projection;
                if error.abs() > MAX_PROFILE_ERROR * length_squared {
                    return Ok(false);
                }
            }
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

    pub(crate) fn trail_floor(&mut self, point: Position) -> Result<Option<(i32, bool)>, String> {
        let Some(node) = self.node_at(point)? else {
            return Ok(None);
        };
        let open = node.nswe == FLAG_ALL
            && node.z.abs_diff(point[2]) <= 32
            && self.edge_cost(node)? == 0
            && self
                .returnable
                .as_ref()
                .is_none_or(|map| map.get(&node).is_some_and(|gap| *gap >= 3));
        Ok(Some((node.z, open)))
    }

    pub(crate) fn forget_floor(&mut self, point: Position) -> Result<(), String> {
        if !self.observations.is_empty() {
            if let Some(node) = self.node_at(point)? {
                self.observations.remove(&node);
            }
        }
        Ok(())
    }

    pub(crate) fn clear_observations(&mut self) {
        self.observations.clear();
    }

    pub(crate) fn observe_floor(
        &mut self,
        from: Position,
        point: Position,
    ) -> Result<bool, String> {
        let Some(node) = self.node_at(point)? else {
            return Ok(false);
        };
        self.observations.remove(&node);
        let offset = point[2] - node.z;
        if !(49..=96).contains(&offset.abs())
            || from[2].abs_diff(point[2]) > 16
            || !(16 * 16..=192 * 192).contains(&distance_squared(from, point))
        {
            return Ok(false);
        }
        let Some(start) = self.node_at(from)? else {
            return Ok(false);
        };
        if start == node
            || start.z.abs_diff(node.z) > 16
            || !self.can_walk(from, point)?
            || !self.can_walk(point, from)?
        {
            return Ok(false);
        }
        if self.observations.len() >= 63 {
            self.observations
                .retain(|_, (_, time)| time.elapsed() < Duration::from_secs(120));
            while self.observations.len() >= 63 {
                let key = *self
                    .observations
                    .iter()
                    .min_by_key(|(_, (_, time))| *time)
                    .unwrap()
                    .0;
                self.observations.remove(&key);
            }
        }
        let now = Instant::now();
        self.observations.insert(start, (from[2], now));
        self.observations.insert(node, (point[2], now));
        Ok(true)
    }

    // После локальной ошибки высоты проверяем ближайшие четыре клетки.
    // Соседние слои не расширяют допустимый перепад для обычного маршрута.
    pub(crate) fn height_probe(
        &mut self,
        from: Position,
        to: Position,
    ) -> Result<Option<Position>, String> {
        if self.passage_to(to).is_some() || distance_squared(from, to) <= 96 * 96 {
            return Ok(None);
        }
        let Some(mut node) = self.node_at(from)? else {
            return Ok(None);
        };
        let start = node;
        let mut point = None;
        for (dx, dy) in line_steps(from, to).take(4) {
            let Some(next) = self.step(node, dx, dy, &mut false)? else {
                break;
            };
            if next.z.abs_diff(start.z) > 16 || self.step(next, -dx, -dy, &mut false)? != Some(node)
            {
                break;
            }
            node = next;
            let candidate = [world_x(node.geo_x), world_y(node.geo_y), from[2]];
            if distance_squared(from, candidate) >= 32 * 32
                && self.node_at(candidate)? == Some(node)
                && self.can_walk(from, candidate)?
                && self.can_walk(candidate, from)?
            {
                point = Some(candidate);
            }
        }
        Ok(point)
    }

    pub(crate) fn observed_waypoint(
        &mut self,
        from: Position,
        mut point: Position,
    ) -> Result<Position, String> {
        if self.observations.is_empty() || self.passage_to(point).is_some() {
            return Ok(point);
        }
        if let Some(node) = self.node_at(point)? {
            if let Some(&(height, time)) = self.observations.get(&node) {
                let adjusted = [point[0], point[1], height];
                if time.elapsed() < Duration::from_secs(120)
                    && height.abs_diff(from[2]) <= 32
                    && self.node_at(adjusted)? == Some(node)
                    && self.can_walk(from, adjusted)?
                {
                    point = adjusted;
                }
            }
        }
        Ok(point)
    }

    // Короткая проба по ровному соседнему участку допустима только при
    // подтверждённом расхождении. Запреты переходов и дверей сохраняются.
    fn offset_exit(
        &mut self,
        origin: Position,
        start: Node,
        axis: usize,
        tried: &[Position],
        target: Option<Position>,
    ) -> Result<Option<Position>, String> {
        if self.observed_waypoint(origin, world_position(start))?[2].abs_diff(origin[2]) > 16 {
            return Ok(None);
        }
        let mut best = None;
        for (dx, dy) in DIRECTIONS {
            let mut last = start;
            for cells in 1i32..=6 {
                let Some(next) = self.step(last, dx, dy, &mut false)? else {
                    break;
                };
                let point = [world_x(next.geo_x), world_y(next.geo_y), origin[2]];
                if next.z.abs_diff(start.z) > 16
                    || self.node_at(point)? != Some(next)
                    || self.step(next, -dx, -dy, &mut false)? != Some(last)
                    || !self.can_walk(origin, point)?
                    || !self.can_walk(point, origin)?
                    || target
                        .is_some_and(|actor| crosses_actor(origin, point, actor, ACTOR_CLEARANCE))
                    || self.passage_to(point).is_some()
                    || distance_squared(origin, point) > 128 * 128
                {
                    break;
                }
                last = next;
                if cells < 2
                    || next.nswe != FLAG_ALL
                    || !self.supports_side_exit(next, dx, dy)?
                    || tried
                        .iter()
                        .any(|old| distance_squared(*old, point) < 32 * 32)
                {
                    continue;
                }
                let score = ([dx, dy][axis] != 0, cells.abs_diff(3), point);
                best = Some(best.map_or(score, |prior| std::cmp::min(prior, score)));
            }
        }
        Ok(best.map(|(_, _, point)| point))
    }

    // Локальный поиск не запускает A* к дальней цели. Сначала проверяем
    // поперечные направления, затем остальные лучи с теми же ограничениями.
    pub(crate) fn lateral_exit(
        &mut self,
        origin: Position,
        axis: usize,
        tried: &[Position],
        target: Option<Position>,
    ) -> Result<Option<Position>, String> {
        let Some(start) = self.node_at(origin)? else {
            return Ok(None);
        };
        let mut best = None;
        for (dx, dy) in DIRECTIONS {
            let sideways = [dx, dy][axis] == 0;
            let mut previous = start;
            let mut checked_from = origin;
            for cells in 1..=8 {
                let x = start.geo_x + dx * cells;
                let y = start.geo_y + dy * cells;
                let point = [world_x(x), world_y(y), origin[2]];
                if self.bounds.is_some_and(|bounds| !bounds.contains(point))
                    || !self.actors_clear(origin, point)
                    || target
                        .is_some_and(|actor| crosses_actor(origin, point, actor, ACTOR_CLEARANCE))
                {
                    break;
                }
                let Some(floor) = self.node_at(point)? else {
                    break;
                };
                if floor.z.abs_diff(origin[2]) > 32 {
                    break;
                }
                if self.step(previous, dx, dy, &mut false)? != Some(floor) {
                    // На краю просадки исходная клетка может принадлежать нижнему
                    // слою. Допускаем только первое ребро на ровную площадку,
                    // с открытым обратным переходом и опорами по обеим сторонам.
                    if cells != 1
                        || !sideways
                        || !(MAX_CLIMB + 1..=MAX_DROP).contains(&origin[2].saturating_sub(start.z))
                        || self.exit_blocked(start, (dx, dy))
                        || floor.nswe != FLAG_ALL
                        || self.terrain_step(floor, -dx, -dy, &mut false)? != Some(start)
                        || !self.supports_side_exit(floor, dx, dy)?
                    {
                        break;
                    }
                    checked_from = point;
                }
                previous = floor;
                if !matches!(cells, 1 | 2 | 3 | 4 | 6 | 8)
                    || distance_squared(origin, point) > 128 * 128
                    || !self.can_walk(checked_from, point)?
                    || self.passage_to(point).is_some()
                    || tried
                        .iter()
                        .any(|old| distance_squared(*old, point) < 32 * 32)
                {
                    continue;
                }
                let score = (
                    !sideways,
                    cells == 1,
                    (FLAG_ALL & !floor.nswe).count_ones(),
                    cells.abs_diff(3),
                    point,
                );
                best = Some(best.map_or(score, |old| std::cmp::min(old, score)));
            }
        }
        if best.is_none() && (49..=96).contains(&start.z.abs_diff(origin[2])) {
            return self.offset_exit(origin, start, axis, tried, target);
        }
        Ok(best.map(|(_, _, _, _, point)| point))
    }

    fn supports_side_exit(&mut self, floor: Node, dx: i32, dy: i32) -> Result<bool, String> {
        for (x, y) in [(dx, dy), (-dy, dx), (dy, -dx)] {
            if !self
                .step(floor, x, y, &mut false)?
                .is_some_and(|next| next.z.abs_diff(floor.z) <= 16)
            {
                return Ok(false);
            }
        }
        Ok(true)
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
            if side.z.abs_diff(start.z) >= MAX_CLIMB as u32 {
                return Ok(false);
            }
            let offset = [from[0] + dx * CELL_SIZE, from[1] + dy * CELL_SIZE, side.z];
            if !self.clear_segment(offset, side, to, goal)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(crate) fn same_cell(
        &mut self,
        position: Position,
        waypoint: Position,
    ) -> Result<bool, String> {
        let Some(current) = self.node_at(position)? else {
            return Ok(false);
        };
        Ok(Some(current) == self.node_at(waypoint)?)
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
            || (self.same_cell(position, waypoint)? && !self.turn_clearance(waypoint, next)?))
    }

    pub(crate) fn can_merge(&mut self, from: Position, to: Position) -> Result<bool, String> {
        Ok(self.actors_clear_at(from, to, PREFERRED_CLEARANCE)
            && self.clear_to_target(from, to)?
            && self.turn_clearance(from, to)?)
    }

    // Удаляем почти прямой изгиб только на ровном свободном участке.
    // Срез через узкий проход или участок с историей остановок не нужен.
    pub(crate) fn can_straighten(&mut self, from: Position, to: Position) -> Result<bool, String> {
        if distance_squared(from, to) > 2 * 1024 * 1024 || !self.can_merge(from, to)? {
            return Ok(false);
        }
        let Some(node) = self.node_at(from)? else {
            return Ok(false);
        };
        self.shortcut_within_cost(from, node, to, 6)
    }

    // Конец команды должен оставаться безопасным и при пропуске отчёта.
    // Проверяем реальную прямую от Pawn, а не только добавленный хвост.
    pub(crate) fn turn_extension(
        &mut self,
        from: Position,
        pivot: Position,
        next: Position,
        target: Option<Position>,
        reserve: u32,
    ) -> Result<Option<Position>, String> {
        if reserve < 32
            || self.precise()
            || self.corridor_point(pivot)
            || self.passage_to(pivot).is_some()
            || self.passage_to(next).is_some()
            || pivot[2].abs_diff(next[2]) > 32
            || from[2].abs_diff(pivot[2]) > 48
        {
            return Ok(None);
        }
        let dx = f64::from(pivot[0]) - f64::from(from[0]);
        let dy = f64::from(pivot[1]) - f64::from(from[1]);
        let length = dx.hypot(dy);
        if length < 32.0 || !self.can_merge(pivot, next)? {
            return Ok(None);
        }
        let Some(start) = self.node_at(pivot)? else {
            return Ok(None);
        };
        const MAX_RESERVE: u32 = 192;
        const COUNT: usize = (MAX_RESERVE / CELL_SIZE as u32 - 1) as usize;
        let mut candidates = [[0; 3]; COUNT];
        let mut count = 0;
        for step in (2 * CELL_SIZE as u32..=reserve.min(MAX_RESERVE)).step_by(CELL_SIZE as usize) {
            let scale = f64::from(step) / length;
            let mut end = [
                pivot[0].saturating_add((dx * scale).round() as i32),
                pivot[1].saturating_add((dy * scale).round() as i32),
                pivot[2],
            ];
            let Some(node) = self.node_at(end)? else {
                break;
            };
            end[2] = node.z;
            if start.z.abs_diff(node.z) > 16
                || distance_squared(end, next) < 48 * 48
                || target.is_some_and(|actor| crosses_actor(pivot, end, actor, PREFERRED_CLEARANCE))
                || !self.actors_clear_at(pivot, end, PREFERRED_CLEARANCE)
                || !self.clear_shortcut(pivot, start, end, node)?
                || !self.shortcut_within_cost(pivot, start, end, 6)?
                || !self.turn_clearance(end, pivot)?
            {
                break;
            }
            candidates[count] = end;
            count += 1;
        }
        // Сокращаем запас, если длинная диагональ задевает угол.
        while count > 0 {
            let end = candidates[count - 1];
            if self.actors_clear_at(from, end, PREFERRED_CLEARANCE)
                && self.clear_to_target(from, end)?
                && self.can_merge(end, next)?
            {
                return Ok(Some(end));
            }
            count /= 2;
        }
        Ok(None)
    }

    fn wider_turn(
        &mut self,
        previous: Position,
        pivot: Position,
        next: Position,
    ) -> Result<Option<Position>, String> {
        // Не удлиняем переход на соседнюю клетку поперёк узкого прохода.
        if distance_squared(pivot, next) <= (CELL_SIZE as u128).pow(2) {
            return Ok(None);
        }
        let wall_clear = self.turn_clearance(pivot, next)?;
        if wall_clear && self.actors_clear_at(pivot, next, PREFERRED_CLEARANCE) {
            return Ok(None);
        }
        let Some(node) = self.node_at(pivot)? else {
            return Ok(None);
        };
        // Если рядом с NPC тесно, сохраняем возможность отойти от стены.
        let mut fallback = None;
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
                if self.actors_clear_at(point, next, PREFERRED_CLEARANCE) {
                    return Ok(Some(point));
                }
                if !wall_clear && fallback.is_none() {
                    fallback = Some(point);
                }
            }
        }
        Ok(fallback)
    }

    // Долгая память меняет только цену ребра. Даже единственный выход остаётся доступен.
    pub(crate) fn remember_collision(&mut self, center: Position) -> i32 {
        self.expire_obstruction();
        let mut area = Obstruction {
            center,
            radius: 48,
            until: Instant::now() + Duration::from_secs(600),
        };
        if let Some(i) = self
            .collisions
            .iter()
            .position(|old| distance_squared(old.center, center) <= 32 * 32)
        {
            let old = self.collisions.remove(i);
            area.center = old.center;
            area.radius = (old.radius * 2).min(128);
        } else if self.collisions.len() == 64 {
            let first = self
                .collisions
                .iter()
                .enumerate()
                .min_by_key(|(_, area)| area.until)
                .unwrap()
                .0;
            self.collisions.remove(first);
        }
        let index = self
            .collisions
            .partition_point(|old| old.center[0] < area.center[0]);
        self.collisions.insert(index, area);
        area.radius
    }

    fn collision_cost(&self, point: Position) -> u32 {
        if self.collisions.is_empty() || self.ignore_history {
            return 0;
        }
        let first = self
            .collisions
            .partition_point(|area| area.center[0] < point[0].saturating_sub(128));
        if self.collisions[first..]
            .iter()
            .take_while(|area| area.center[0] <= point[0].saturating_add(128))
            .any(|area| {
                area.center[2].abs_diff(point[2]) <= 48
                    && distance_squared(area.center, point) <= area.radius.pow(2) as u128
            })
        {
            160
        } else {
            0
        }
    }

    pub(crate) fn avoid_after_retreat(&mut self, position: Position) -> String {
        let (_, event) = self.remember_obstruction(position, ACTOR_CLEARANCE);
        event
    }

    pub(crate) fn avoid_obstruction(
        &mut self,
        center: Position,
        after_retreat: bool,
    ) -> (i32, String) {
        self.remember_obstruction(center, if after_retreat { 96 } else { 64 })
    }

    fn remember_obstruction(&mut self, center: Position, radius: i32) -> (i32, String) {
        self.expire_obstruction();
        let mut area = Obstruction {
            center,
            radius,
            until: Instant::now() + Duration::from_secs(30),
        };
        // Не сдвигаем центр вслед за Pawn при повторных ударах об один край.
        let mut action = if let Some(index) = self
            .obstructions
            .iter()
            .rposition(|old| distance_squared(old.center, center) <= 32 * 32)
        {
            let old = self.obstructions.remove(index);
            if old.radius >= radius {
                area.center = old.center;
            }
            area.radius = old.radius.max(radius).max(64);
            "merge"
        } else {
            "add"
        };
        // Внутренний круг с более ранним сроком уже покрыт новым. Его центр
        // мог бы запретить выход из большого круга по проверенному пути назад.
        let count = self.obstructions.len();
        self.obstructions.retain(|old| {
            old.radius > area.radius
                || distance_squared(old.center, area.center)
                    > (area.radius - old.radius).unsigned_abs().pow(2) as u128
        });
        if self.obstructions.len() < count {
            action = "merge";
        } else if count == MAX_OBSTRUCTIONS {
            self.obstructions.remove(0);
            action = "replace_oldest";
        }
        self.obstructions.push(area);
        let event = format!(
            "event=route_obstacle_memory action={action} center={:?} radius={} count={} ttl_s=30",
            area.center,
            area.radius,
            self.obstructions.len()
        );
        (area.radius, event)
    }

    pub(crate) fn repeated_stall(&self, position: Position, goal: Position) -> bool {
        let now = Instant::now();
        self.obstructions.iter().any(|area| {
            now < area.until
                && area.center[2].abs_diff(position[2]) <= 48
                && distance_squared(area.center, position) <= 96 * 96
                && (distance_squared(position, goal) as f64).sqrt() + 32.0
                    > (distance_squared(area.center, goal) as f64).sqrt()
        })
    }

    // Часы читаем на границе поиска, а не для каждого ребра A*.
    fn expire_obstruction(&mut self) {
        self.approaches.expire();
        let now = Instant::now();
        self.obstructions.retain(|area| now < area.until);
        self.collisions.retain(|area| now < area.until);
    }

    pub(crate) fn reset_obstacles(&mut self) {
        self.corridors.reset_plan();
        self.dialog_goal = None;
        self.passages.attempted.clear();
        self.ignore_history = false;
        self.memory.expire();
        self.approaches.expire();
        self.previous_failures.expire();
        self.risky_landings.expire();
        self.recent_stalls.expire();
        self.difficult_areas.expire();
        self.repeated_failures.expire();
        self.obstructions.clear();
        self.approach_guard = None;
        // Только два независимых подхода с подтверждённым отказом закрепляют
        // временный запрет направленного перехода между целями.
        self.passages.planned.clear();
        let failures = std::mem::take(&mut self.blocked);
        if self.bounds.is_some() {
            for exit in failures {
                if !self.previous_failures.insert(exit) {
                    // Не закрепляем запрет последнего выхода даже в узком проходе.
                    if DIRECTIONS[..4].iter().any(|&(dx, dy)| {
                        (dx, dy) != exit.1
                            && matches!(self.step(exit.0, dx, dy, &mut false), Ok(Some(_)))
                    }) {
                        self.repeated_failures.insert(exit);
                    }
                }
            }
        }
    }

    fn exit_blocked(&self, node: Node, direction: (i32, i32)) -> bool {
        self.blocked.contains(&(node, direction))
            || (!self.ignore_history && self.repeated_failures.contains(&(node, direction)))
    }

    // Штраф действует только по направлению к неудачному входу.
    // Единственный выход остаётся доступен, в том числе при повторном поиске.
    pub(crate) fn penalize_approach(
        &mut self,
        start: Position,
        failed: Position,
    ) -> Result<(), String> {
        let Some(mut node) = self.node_at(start)? else {
            return Ok(());
        };
        for (dx, dy) in line_steps(start, failed).take(8) {
            self.approaches.insert((node, (dx, dy)));
            let Some(next) = self.step(node, dx, dy, &mut false)? else {
                break;
            };
            node = next;
        }
        Ok(())
    }

    /// Исключаем только наблюдавшийся выход с этого слоя.
    pub(crate) fn observe_blockage(&mut self, from: Position, to: Position) -> Result<(), String> {
        if let (Some(node), Some(direction)) = (self.node_at(from)?, line_steps(from, to).next()) {
            // Подвижная помеха или закрытая дверь не характеризует рельеф.
            if self.actors_clear(from, to) {
                self.memory.observe(node, direction, false, false);
            }
        }
        Ok(())
    }

    pub(crate) fn block_exit(&mut self, from: Position, to: Position) -> Result<bool, String> {
        let (Some(node), Some(direction)) = (self.node_at(from)?, line_steps(from, to).next())
        else {
            return Ok(false);
        };
        if self.exit_blocked(node, direction) {
            return Ok(false);
        }
        self.blocked.push((node, direction));
        Ok(true)
    }

    // При сглаживании сохраняем выигрыш от обхода тесного места.
    fn shortcut_within_cost(
        &mut self,
        from: Position,
        mut node: Node,
        to: Position,
        limit: u32,
    ) -> Result<bool, String> {
        for (dx, dy) in line_steps(from, to) {
            let Some(next) = self.step(node, dx, dy, &mut false)? else {
                return Ok(false);
            };
            if self.terrain_cost(node, next) + self.edge_cost(node)? > limit {
                return Ok(false);
            }
            node = next;
        }
        Ok(true)
    }

    fn smooth(&mut self, origin: Position, nodes: &[Node]) -> Result<Vec<Position>, String> {
        let mut waypoints = Vec::new();
        let mut position = origin;
        let mut anchor = 0;
        while anchor + 1 < nodes.len() {
            let mut farthest = anchor;
            let last = (anchor + MAX_SMOOTH_STEPS).min(nodes.len() - 1);
            let mut limits = [0; MAX_SMOOTH_STEPS + 1];
            for index in anchor + 1..=last {
                let previous = nodes[index - 1];
                let cost = self.terrain_cost(previous, nodes[index]) + self.edge_cost(previous)?;
                limits[index - anchor] = limits[index - anchor - 1].max(cost);
            }
            for candidate in (anchor + 1..=last).rev() {
                let point = world_position(nodes[candidate]);
                if self.actors_clear(position, point)
                    && self.clear_shortcut(position, nodes[anchor], point, nodes[candidate])?
                    && (candidate == anchor + 1
                        || self.shortcut_within_cost(
                            position,
                            nodes[anchor],
                            point,
                            limits[candidate - anchor].max(6),
                        )?)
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
        if let Some(db) = &self.database {
            return self.tiles.get(db, geo_x, geo_y);
        }
        self.region_file(region_x, region_y)
    }

    fn region_file(&mut self, region_x: i32, region_y: i32) -> Result<Option<&Region>, String> {
        let key = (region_x, region_y);
        if let Some(index) = self.regions.iter().position(|(id, _)| *id == key) {
            return Ok(self.regions[index].1.as_ref());
        }
        let name = format!("{region_x}_{region_y}.l2j");
        let path = self.directory.join(&name);
        let region = {
            match fs::read(&path) {
                Ok(bytes) => Some(parse_region(bytes, &name)?),
                Err(error) if error.kind() == ErrorKind::NotFound => None,
                Err(error) => {
                    return Err(format!(
                        "ERR-IG-034: не удалось прочитать файл геодаты {}: {error}",
                        path.display()
                    ))
                }
            }
        };
        self.regions.push((key, region));
        Ok(self.regions.last().and_then(|(_, region)| region.as_ref()))
    }
}

/// Проверяем ближайшую к центру объекта точку отрезка, включая его концы.
/// Если объект уже вплотную, разрешаем только движение без дальнейшего сближения.
fn crosses_actor(from: Position, to: Position, actor: Position, clearance: i32) -> bool {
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
    nearest_squared < f64::from(clearance).powi(2)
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
#[cfg_attr(test, derive(Debug))]
struct Node {
    geo_x: i32,
    geo_y: i32,
    z: i32,
    nswe: u8,
}

impl Node {
    fn allows_height(self, height: i32) -> bool {
        height - self.z < MAX_CLIMB && self.z - height <= MAX_DROP
    }

    // Закрытые стороны уже входят в цену стен. Добавка нужна там, где маска
    // разрешает выход, но рядом нет опоры для обратного шага.
    fn exposed_side(self, index: usize, neighbor: Option<Node>) -> bool {
        let outward = [FLAG_E, FLAG_W, FLAG_S, FLAG_N][index];
        let reverse = [FLAG_W, FLAG_E, FLAG_N, FLAG_S][index];
        self.nswe & outward != 0
            && neighbor.is_none_or(|side| {
                side.nswe & reverse == 0 || side.z.abs_diff(self.z) >= MAX_CLIMB as u32
            })
    }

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
        let stride = if self.blocks.len() == REGION_BLOCKS {
            BLOCKS_PER_REGION
        } else {
            32
        };
        let side = (stride * BLOCK_CELLS) as i32;
        let local_x = geo_x % side;
        let local_y = geo_y % side;
        let block = &self.blocks[(local_x / BLOCK_CELLS as i32) as usize * stride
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

#[cfg(test)]
#[path = "hierarchy.rs"]
mod hierarchy;

#[test]
fn reverse_checks_layer_direction_and_cost_even_with_a_missing_floor() {
    let mut nav = Navigator::new("");
    let mut blocks: Vec<_> = (0..REGION_BLOCKS)
        .map(|_| Block::Flat(Surface::flat(0)))
        .collect();
    blocks[1] = Block::Flat(Surface::flat(-64));
    nav.regions.push((
        (20, 18),
        Some(Region {
            bytes: Vec::new(),
            blocks,
        }),
    ));

    let from = [56, 56, 0];
    let to = [72, 56, 0];
    let start = nav.node_at(from).unwrap().unwrap();
    let end = nav.node_at(to).unwrap().unwrap();
    let cost = nav.terrain_cost(start, end);
    nav.penalize_approach(from, to).unwrap();
    assert!(nav.terrain_cost(start, end) > cost);
    assert_eq!(nav.terrain_cost(end, start), cost);
    assert!(nav.can_walk(from, to).unwrap());
    nav.ignore_history = true;
    assert_eq!(nav.terrain_cost(start, end), cost);
    assert!(nav.traced_step([56, 56, 160], [72, 56, 160]).unwrap());
    assert!(!nav.traced_step([56, 56, 400], [72, 56, 400]).unwrap());
    assert!(!nav.traced_step([56, 136, 160], [56, 120, 160]).unwrap());
    assert!(!nav.traced_step([56, 120, 160], [56, 136, 160]).unwrap());
    let probe = nav.height_probe(from, [520, 56, 0]).unwrap().unwrap();
    assert_eq!(probe, [120, 56, 0]);
    nav.update_actors(std::iter::once(to));
    assert!(nav.height_probe(from, [520, 56, 0]).unwrap().is_none());
}

#[test]
fn temporary_areas_expire_independently_and_release_the_only_exit() {
    let mut nav = Navigator::new("");
    let first = [0, 0, 0];
    let second = [256, 0, 0];
    nav.avoid_after_retreat(first);
    nav.avoid_after_retreat(second);
    assert!(nav.avoid_after_retreat([16, 0, 0]).contains("action=merge"));
    assert_eq!(nav.obstructions.len(), 2);
    for expected in [48, 96, 128, 128] {
        assert_eq!(nav.remember_collision([100, 100, 0]), expected);
    }
    assert!(nav.collision_cost([100, 100, 0]) > 0);
    assert_eq!(nav.collision_cost([100, 100, 80]), 0);
    nav.collisions[0].until = Instant::now();
    nav.expire_obstruction();
    assert_eq!(nav.collision_cost([100, 100, 0]), 0);
    assert_eq!(nav.obstructions[1].radius, 64);
    nav.obstructions[1].until = Instant::now();
    nav.expire_obstruction();
    assert!(nav.actors_clear([-80, 0, 0], [80, 0, 0]));
    assert!(!nav.actors_clear([176, 0, 0], [336, 0, 0]));
    for index in 1..=8 {
        nav.avoid_after_retreat([256, index * 128, 0]);
    }
    assert_eq!(nav.obstructions.len(), 8);
    assert!(nav.actors_clear([176, 0, 0], [336, 0, 0]));
}

#[path = "navigation_tests.rs"]
#[cfg(test)]
mod tests;
