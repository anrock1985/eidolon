//! Растеризация одного региона в координатах клиента. Внутренний индекс
//! x*2048+y совпадает с порядком осей блоков L2J.
use super::{parallel, Result};

pub(super) type Point = [f64; 3];
pub(super) type Triangle = [Point; 3];
const SIDE: usize = 2048;
const CELLS: usize = SIDE * SIDE;
const EMPTY: u32 = u32::MAX;
const VOID: i16 = i16::MIN;
pub(super) const CALIBRATION: f64 = 43.35;

pub(super) struct Terrain {
    pub origin: Point,
    pub scale: Point,
    pub samples: Vec<u16>,
}

fn center(cell: usize) -> f64 {
    (cell * 16 + 8) as f64
}
impl Terrain {
    fn at(&self, x: usize, y: usize) -> i16 {
        let coordinate = |i: usize, axis: usize| {
            ((center(i) - self.origin[axis]) / 128.0 + 128.0).clamp(0.0, 255.0)
        };
        let u = coordinate(x, 0);
        let v = coordinate(y, 1);
        let a = u as usize;
        let b = v as usize;
        let line = |row: usize| {
            let z = self.samples[row * 256 + a] as f64;
            z + (self.samples[row * 256 + (a + 1).min(255)] as f64 - z) * u.fract()
        };
        let z = line(b) + (line((b + 1).min(255)) - line(b)) * v.fract();
        (self.origin[2] + CALIBRATION + (z - 32768.0) * self.scale[2] / 256.0)
            .round_ties_even()
            .clamp(-16384.0, 16376.0) as i16
    }
}
pub(super) fn subtract(a: Point, b: Point) -> Point {
    std::array::from_fn(|i| a[i] - b[i])
}
fn cross([a, b, c]: Point, [x, y, z]: Point) -> Point {
    [b * z - c * y, c * x - a * z, a * y - b * x]
}
fn dot(a: Point, b: Point) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

struct Wall {
    start: Point,
    u: Point,
    v: Point,
    volume: bool,
    low: f64,
    high: f64,
}
impl Wall {
    fn blocks(&self, point: Point, direction: Point) -> bool {
        if self.low >= point[2] + 32.0 || self.high <= point[2] + 10.0 {
            return false;
        }
        let normal = cross(direction, self.v);
        let det = dot(normal, self.u);
        if det.abs() < 1e-9 {
            return false;
        }
        let inv = det.recip();
        let mut origin = subtract(point, self.start);
        let lateral = usize::from(direction[0] != 0.0);
        for side in [-7.0, 0.0, 7.0] {
            origin[lateral] = point[lateral] - self.start[lateral] + side;
            for height in [12.0, 20.0, 28.0] {
                origin[2] = point[2] - self.start[2] + height;
                let u = dot(origin, normal) * inv;
                if !(0.0..=1.0).contains(&u) {
                    continue;
                }
                let q = cross(origin, self.u);
                let v = dot(direction, q) * inv;
                if v >= 0.0 && u + v <= 1.0 && (0.0..=1.0).contains(&(dot(self.v, q) * inv)) {
                    return true;
                }
            }
        }
        false
    }
}

pub(super) struct Grid {
    floors: Vec<u32>,
    hits: Vec<(i16, u32)>,
    walls: Vec<Wall>,
    wall_heads: Vec<u32>,
    links: Vec<(u32, u32)>,
}
impl Grid {
    pub fn new() -> Self {
        Self {
            floors: vec![EMPTY; CELLS],
            hits: Vec::new(),
            walls: Vec::new(),
            wall_heads: vec![EMPTY; CELLS],
            links: Vec::new(),
        }
    }
    pub fn add(&mut self, [a, b, c]: Triangle, volume: bool) -> Result<()> {
        let u = subtract(b, a);
        let v = subtract(c, a);
        let normal = cross(u, v);
        let magnitude = dot(normal, normal);
        if magnitude < 1e-9 {
            return Ok(());
        }
        let low: Point = std::array::from_fn(|i| a[i].min(b[i]).min(c[i]));
        let high: Point = std::array::from_fn(|i| a[i].max(b[i]).max(c[i]));
        let wall = normal[2] * normal[2] < 0.766 * 0.766 * magnitude;
        if wall && high[2] - low[2] <= 16.0
            || !wall && (volume || high[0] - low[0] > 4096.0 || high[1] - low[1] > 4096.0)
        {
            return Ok(());
        }
        let range = |axis: usize| {
            let start = (low[axis] / 16.0).floor() as i32;
            let end = (high[axis] / 16.0).floor() as i32;
            start.max(0)..=end.min(2047)
        };
        if range(0).is_empty() || range(1).is_empty() {
            return Ok(());
        }
        let wall_id = self.walls.len() as u32;
        if wall {
            self.walls.push(Wall {
                start: a,
                u,
                v,
                volume,
                low: low[2],
                high: high[2],
            });
        }
        for x in range(0) {
            let dx = center(x as usize) - a[0];
            for y in range(1) {
                let cell = x as usize * SIDE + y as usize;
                if self.links.len() + self.hits.len() > 24_000_000 || self.walls.len() > 3_000_000 {
                    return Err("Слишком сложная геометрия региона".into());
                }
                if wall {
                    self.links.push((wall_id, self.wall_heads[cell]));
                    self.wall_heads[cell] = (self.links.len() - 1) as u32;
                    continue;
                }
                let dy = center(y as usize) - a[1];
                let s = (dx * v[1] - dy * v[0]) / normal[2];
                let t = (dy * u[0] - dx * u[1]) / normal[2];
                if s >= -0.02 && t >= -0.02 && s + t <= 1.02 {
                    let z = a[2] + s * u[2] + t * v[2];
                    if (-16384.0..=16376.0).contains(&z) {
                        self.hits.push((z as i16, self.floors[cell]));
                        self.floors[cell] = (self.hits.len() - 1) as u32;
                    }
                }
            }
        }
        Ok(())
    }

    fn columns(&self, terrain: &Terrain, cells: std::ops::Range<usize>) -> Result<Columns> {
        let mut columns = Columns {
            offsets: Vec::with_capacity(cells.len() + 1),
            values: Vec::with_capacity(cells.len()),
        };
        let mut candidates = Vec::new();
        for cell in cells {
            columns.offsets.push(columns.values.len() as u32);
            let base = terrain.at(cell / SIDE, cell % SIDE);
            let mut cursor = self.floors[cell];
            if cursor == EMPTY {
                columns.values.push(base);
                continue;
            }
            candidates.clear();
            if base != VOID {
                candidates.push(base);
            }
            while cursor != EMPTY {
                let (z, next) = self.hits[cursor as usize];
                candidates.push(z);
                cursor = next;
            }
            candidates.sort_unstable_by(|a, b| b.cmp(a));
            let mut last = 32768;
            for (i, &height) in candidates.iter().enumerate() {
                let z = i32::from(height);
                if last - z < (if height == base { 128 } else { 24 }) {
                    continue;
                }
                if height != base
                    && candidates[..i]
                        .iter()
                        .rev()
                        .any(|&upper| (25..128).contains(&(i32::from(upper) - z)))
                {
                    continue;
                }
                columns.values.push(height);
                last = z;
            }
            if columns.values.len() - *columns.offsets.last().unwrap() as usize > 120 {
                return Err("Слишком много этажей в ячейке".into());
            }
        }
        columns.offsets.push(columns.values.len() as u32);
        Ok(columns)
    }

    fn mask(&self, columns: &Columns, cell: usize, z: i16) -> u8 {
        if z == VOID {
            return 0;
        }
        let x = cell / SIDE;
        let y = cell % SIDE;
        let mut mask = 15;
        let mut decor = 0;
        for (axis, positive, bit) in [(0, true, 1), (0, false, 2), (1, true, 4), (1, false, 8)] {
            let coord = if axis == 0 { x } else { y };
            if coord == if positive { SIDE - 1 } else { 0 } {
                continue;
            }
            let step = if axis == 0 { SIDE } else { 1 };
            let next = if positive { cell + step } else { cell - step };
            if !columns
                .get(next)
                .iter()
                .any(|&h| h != VOID && (-96..=16).contains(&(i32::from(h) - i32::from(z))))
            {
                mask &= !bit;
                continue;
            }
            let mut dir = [0.0; 3];
            dir[axis] = if positive { 16.0 } else { -16.0 };
            'walls: for idx in [cell, next] {
                let mut link = self.wall_heads[idx];
                while link != EMPTY {
                    let (id, tail) = self.links[link as usize];
                    let wall = &self.walls[id as usize];
                    if wall.blocks([center(x), center(y), z.into()], dir) {
                        mask &= !bit;
                        if wall.volume {
                            decor &= !bit;
                            break 'walls;
                        }
                        decor |= bit;
                    }
                    link = tail;
                }
            }
        }
        if mask == 0 {
            decor
        } else {
            mask
        }
    }

    pub fn render(mut self, terrain: &Terrain, width: usize) -> Result<Vec<u8>> {
        let mut parts = parallel::ranges(CELLS, width, |range| self.columns(terrain, range))?;
        let mut columns = if parts.len() == 1 {
            parts.pop().unwrap()
        } else {
            let count = parts.iter().map(|p| p.values.len()).sum();
            let mut offsets = Vec::with_capacity(CELLS + 1);
            let mut values = Vec::with_capacity(count);
            for mut part in parts {
                let base = values.len() as u32;
                part.offsets.pop();
                offsets.extend(part.offsets.into_iter().map(|i| i + base));
                values.append(&mut part.values);
            }
            offsets.push(values.len() as u32);
            Columns { offsets, values }
        };
        // Отсечение изолированных площадок учитывает связь через границы полос.
        if !self.hits.is_empty() {
            self.hits = Vec::new();
            columns.prune(terrain, &self.floors);
        }
        self.floors = Vec::new();
        let mut strips = parallel::ranges(256, width, |range| Ok(self.blocks(&columns, range)))?;
        if strips.len() == 1 {
            Ok(strips.pop().unwrap())
        } else {
            Ok(strips.concat())
        }
    }

    fn blocks(&self, columns: &Columns, rows: std::ops::Range<usize>) -> Vec<u8> {
        let mut output = Vec::with_capacity(rows.len() * 8 * SIDE * 2);
        let mut block = Vec::with_capacity(256);
        for bx in rows {
            for by in 0..256 {
                let start = bx * 8 * SIDE + by * 8;
                let index = |i: usize| start + i / 8 * SIDE + i % 8;
                let multi = (0..64).any(|i| columns.get(index(i)).len() > 1);
                let first = columns.get(start)[0];
                let mut flat = !multi;
                block.clear();
                for i in 0..64 {
                    let cell = index(i);
                    let heights = columns.get(cell);
                    if multi {
                        block.push(heights.len() as u8);
                    }
                    for &z in heights {
                        let mask = self.mask(columns, cell, z);
                        flat &= mask == 15 && z >> 3 == first >> 3;
                        let word = ((z.clamp(-16384, 16376) << 1) & !15) | i16::from(mask);
                        block.extend_from_slice(&word.to_le_bytes());
                    }
                }
                if flat {
                    output.push(0);
                    output.extend_from_slice(&first.to_le_bytes());
                } else {
                    output.push(if multi { 2 } else { 1 });
                    output.extend_from_slice(&block);
                }
            }
        }
        output
    }
}
struct Columns {
    offsets: Vec<u32>,
    values: Vec<i16>,
}
impl Columns {
    fn adjacent(cell: usize) -> impl Iterator<Item = usize> {
        let x = cell / SIDE;
        let y = cell % SIDE;
        [
            (x > 0, cell.wrapping_sub(SIDE)),
            (x + 1 < SIDE, cell + SIDE),
            (y > 0, cell.wrapping_sub(1)),
            (y + 1 < SIDE, cell + 1),
        ]
        .into_iter()
        .filter_map(|(inside, next)| inside.then_some(next))
    }

    // Кроны, верхушки декора и небольшие крыши дают ложные этажи.
    // Сначала отмечаем пути с рельефа, затем сохраняем также крупные
    // изолированные площадки прежнего генератора (от 1200 ячеек).
    fn prune(&mut self, terrain: &Terrain, floors: &[u32]) {
        const ISLAND: usize = 1200;
        let mut seen = vec![false; self.values.len()];
        let mut queue = std::collections::VecDeque::new();
        let indices = |cell: usize| self.offsets[cell] as usize..self.offsets[cell + 1] as usize;
        let step =
            |a: i16, b: i16| a != VOID && (-96..=16).contains(&(i32::from(b) - i32::from(a)));
        for (cell, &head) in floors.iter().enumerate() {
            if head == EMPTY {
                continue;
            }
            let base = terrain.at(cell / SIDE, cell % SIDE);
            for i in indices(cell) {
                let z = self.values[i];
                if step(base, z)
                    || Self::adjacent(cell).any(|j| floors[j] == EMPTY && step(self.get(j)[0], z))
                {
                    seen[i] = true;
                    queue.push_back((cell, i));
                }
            }
        }
        let mut component = Vec::new();
        for seed in std::iter::once(None).chain(
            floors
                .iter()
                .enumerate()
                .filter(|(_, h)| **h != EMPTY)
                .flat_map(|(cell, _)| indices(cell).map(move |i| Some((cell, i)))),
        ) {
            if let Some((cell, i)) = seed {
                if seen[i] {
                    continue;
                }
                seen[i] = true;
                queue.push_back((cell, i));
            }
            component.clear();
            while let Some((cell, i)) = queue.pop_front() {
                if seed.is_some() && component.len() < ISLAND {
                    component.push(i);
                }
                let z = self.values[i];
                for next in Self::adjacent(cell) {
                    if floors[next] == EMPTY {
                        continue;
                    }
                    for k in indices(next) {
                        if seen[k] {
                            continue;
                        }
                        let h = self.values[k];
                        let reachable = if seed.is_some() {
                            z.abs_diff(h) <= 96
                        } else {
                            step(z, h)
                        };
                        if reachable {
                            seen[k] = true;
                            queue.push_back((next, k));
                        }
                    }
                }
            }
            if component.len() < ISLAND {
                for &i in &component {
                    self.values[i] = VOID;
                }
            }
        }
        let mut write = 0;
        for cell in 0..CELLS {
            let start = write;
            for i in self.offsets[cell] as usize..self.offsets[cell + 1] as usize {
                if self.values[i] != VOID {
                    self.values[write] = self.values[i];
                    write += 1;
                }
            }
            if write == start {
                self.values[write] = terrain.at(cell / SIDE, cell % SIDE);
                write += 1;
            }
            self.offsets[cell] = start as u32;
        }
        self.offsets[CELLS] = write as u32;
        self.values.truncate(write);
    }

    fn get(&self, cell: usize) -> &[i16] {
        &self.values[self.offsets[cell] as usize..self.offsets[cell + 1] as usize]
    }
}
