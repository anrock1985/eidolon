//! Локальный поиск целей и пересечение узких мест на непрерывном полу.
use super::{
    distance_squared, line_steps, world_position, History, Navigator, Node, Position, DIRECTIONS,
    RETURN_ONLY,
};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};

const SEARCH_LIMIT: usize = 8192;
const PAGE: usize = 32;
const SLOTS: usize = 128;

#[derive(Clone, Copy)]
enum Section {
    Unknown,
    Wide,
    Narrow(i8),
}

#[derive(Clone, Copy)]
struct Cell {
    node: Node,
    exits: [Option<Node>; 4],
    sections: [Section; 2],
}

type Page = Box<[Option<Cell>]>;
const _: () = assert!(
    size_of::<Option<Cell>>() * PAGE * PAGE * SLOTS + size_of::<Analysis>() <= 16 * 1024 * 1024
);

#[derive(Clone, Copy)]
struct Crossing {
    center: Node,
    entry: Position,
    exit: Position,
}

#[derive(Default)]
pub(super) struct Analysis {
    pages: Vec<Option<Page>>,
    hits: usize,
    misses: usize,
    planned: Vec<Crossing>,
    narrow_legs: std::collections::HashSet<Position>,
    precise: bool,
    locked: Option<Node>,
    traces: std::collections::VecDeque<(Node, Position, Position)>,
    entered: Option<(Node, Position)>,
    passed: History<Node, 64, 900>,
    failed: History<Node, 32, 60>,
}

pub(crate) struct Choice {
    pub(crate) id: u32,
    pub(crate) crossings: u32,
    pub(crate) cost: u32,
    pub(crate) expanded: usize,
}

impl Analysis {
    pub(super) fn has_penalties(&self) -> bool {
        !self.failed.is_empty()
    }

    pub(super) fn reset_plan(&mut self) {
        self.planned.clear();
        self.narrow_legs.clear();
        self.precise = false;
        self.entered = None;
        self.locked = None;
        self.passed.expire();
        self.failed.expire();
    }

    pub(super) fn adjust_cost(&self, node: Node, cost: u32) -> u32 {
        if self.has_penalties() && self.failed.contains(&node) {
            cost + 240
        } else if cost >= 10 && self.passed.contains(&node) {
            // Сохраняем порог проверки прямой и цену сложного рельефа.
            cost.saturating_sub(4).max(10)
        } else {
            cost
        }
    }
}

impl Navigator {
    // В кэше только рельеф. При совпадении слота проверяем слой и координаты.
    // Двери и история отказов меняются независимо от содержимого страницы.
    fn local_cell(&mut self, node: Node) -> Result<&mut Cell, String> {
        let x = node.geo_x as usize;
        let y = node.geo_y as usize;
        let page = ((x / PAGE) + 17 * (y / PAGE)) % SLOTS;
        let offset = x % PAGE + PAGE * (y % PAGE);
        let cache = &mut self.corridors;
        if cache.pages.is_empty() {
            cache.pages.resize_with(SLOTS, || None);
        }
        let cells =
            cache.pages[page].get_or_insert_with(|| vec![None; PAGE * PAGE].into_boxed_slice());
        if cells[offset].is_some_and(|cell| cell.node == node) {
            cache.hits += 1;
        } else {
            cache.misses += 1;
            let mut exits = [None; 4];
            for (index, &(dx, dy)) in DIRECTIONS[..4].iter().enumerate() {
                exits[index] = self.terrain_step(node, dx, dy, &mut false)?;
            }
            self.corridors.pages[page].as_mut().unwrap()[offset] = Some(Cell {
                node,
                exits,
                sections: [Section::Unknown; 2],
            });
        }
        Ok(self.corridors.pages[page].as_mut().unwrap()[offset]
            .as_mut()
            .unwrap())
    }

    pub(crate) fn analysis_stats(&self) -> String {
        let cache = &self.corridors;
        let pages = cache.pages.iter().flatten().count();
        let bytes = pages * PAGE * PAGE * size_of::<Option<Cell>>()
            + cache.pages.capacity() * size_of::<Option<Page>>();
        format!(
            "analysis_bytes={bytes} hits={} misses={}",
            cache.hits, cache.misses
        )
    }

    // Узкое сечение ограничено с двух сторон. Одна стена рядом с NPC
    // не отделяет его от остальных целей в комнате.
    fn throat(&mut self, node: Node, horizontal: bool) -> Result<bool, String> {
        if self
            .returnable
            .as_ref()
            .and_then(|area| area.get(&node))
            .is_some_and(|&gap| gap > 2 && gap != RETURN_ONLY)
        {
            return Ok(false);
        }
        let slot = usize::from(horizontal);
        let mut section = self.local_cell(node)?.sections[slot];
        if matches!(section, Section::Unknown) {
            section = self.measure_section(node, horizontal)?;
            self.local_cell(node)?.sections[slot] = section;
        }
        Ok(matches!(section, Section::Narrow(_)))
    }

    fn measure_section(&mut self, node: Node, horizontal: bool) -> Result<Section, String> {
        let axis = if horizontal { 0 } else { 2 };
        let edges = self.local_cell(node)?.exits;
        if edges[axis].is_none() || edges[axis + 1].is_none() {
            return Ok(Section::Wide);
        }
        let mut width = 1;
        let mut offset = 0i8;
        for side in [2 - axis, 3 - axis] {
            let mut cursor = node;
            while let Some(next) = self.local_cell(cursor)?.exits[side] {
                width += 1;
                if width > 5 {
                    return Ok(Section::Wide);
                }
                offset += if side % 2 == 0 { 1 } else { -1 };
                cursor = next;
            }
        }
        Ok(Section::Narrow(offset.div_euclid(2)))
    }

    // Одна волна для всех видимых кандидатов. Цена входа в теснину
    // прибавляется один раз за полосу. Это оценка порядка, не разрешение идти.
    pub(crate) fn local_choice(
        &mut self,
        origin: Position,
        candidates: &[(u32, Position)],
    ) -> Result<Option<Choice>, String> {
        if candidates.len() < 2 || self.returnable.is_none() {
            return Ok(None);
        }
        let Some(start) = self.node_at(origin)? else {
            return Ok(None);
        };
        let mut goals = HashMap::new();
        for &(id, point) in candidates {
            if let Some(node) = self.node_at(point)? {
                let key = (distance_squared(origin, point), id);
                let best = goals.entry(node).or_insert(key);
                *best = (*best).min(key);
            }
        }
        if goals.is_empty() {
            return Ok(None);
        }
        let mut pending = BinaryHeap::from([Reverse((0u32, 0u32, start, false))]);
        let mut best = HashMap::from([((start, false), (0, 0))]);
        let mut expanded = 0;
        while let Some(Reverse((cost, crossings, node, tight))) = pending.pop() {
            if best.get(&(node, tight)) != Some(&(cost, crossings)) {
                continue;
            }
            if let Some(&(_, id)) = goals.get(&node) {
                return Ok(Some(Choice {
                    id,
                    cost,
                    crossings,
                    expanded,
                }));
            }
            if expanded >= SEARCH_LIMIT {
                break;
            }
            expanded += 1;
            for (index, exit) in self.local_cell(node)?.exits.into_iter().enumerate() {
                let Some(next) = exit else { continue };
                let gap = self.returnable.as_ref().and_then(|map| map.get(&next));
                if (gap.is_none_or(|&gap| gap == RETURN_ONLY)
                    && !self.passages.same_area(node, next))
                    || self.exit_blocked(node, DIRECTIONS[index])
                    || self
                        .doors
                        .closed(world_position(node), world_position(next))
                        .is_some()
                {
                    continue;
                }
                let narrow = self.throat(next, index < 2)?;
                let entering = u32::from(narrow && !tight);
                let price = cost + 16 + self.terrain_cost(node, next) + 640 * entering;
                let rank = (price, crossings + entering);
                let old = best.entry((next, narrow)).or_insert((u32::MAX, u32::MAX));
                if rank < *old {
                    *old = rank;
                    pending.push(Reverse((price, rank.1, next, narrow)));
                }
            }
        }
        Ok(None)
    }

    // Ищем ось короткого проёма на уже проверенной ломаной. Оба плеча
    // проверяются из реальных координат, в том числе при обратном проходе.
    fn aligned_crossing(
        &mut self,
        center: Node,
        dx: i32,
        dy: i32,
    ) -> Result<Option<Crossing>, String> {
        let mut center = center;
        if let Section::Narrow(offset) = self.local_cell(center)?.sections[usize::from(dx != 0)] {
            let side = i32::from(offset.signum());
            for _ in 0..offset.unsigned_abs() {
                let Some(next) = self.step(center, dy.abs() * side, dx.abs() * side, &mut false)?
                else {
                    return Ok(None);
                };
                center = next;
            }
        }
        let mut ends = [world_position(center); 2];
        for (end, sign) in ends.iter_mut().zip([-1, 1]) {
            let mut cursor = center;
            let mut open = 0;
            for _ in 0..6 {
                let Some(next) = self.step(cursor, dx * sign, dy * sign, &mut false)? else {
                    return Ok(None);
                };
                cursor = next;
                if !self.throat(cursor, dx != 0)? {
                    open += 1;
                    if open == 2 {
                        break;
                    }
                } else {
                    open = 0;
                }
            }
            if open < 2 {
                return Ok(None);
            }
            *end = world_position(cursor);
        }
        // Ключ прохода одинаков с обеих сторон даже при чётной длине полосы.
        let axis = usize::from(dy != 0);
        let mut middle = world_position(center);
        middle[axis] = (ends[0][axis] + ends[1][axis]).div_euclid(2);
        let Some(center) = self.node_at(middle)? else {
            return Ok(None);
        };
        Ok(Some(Crossing {
            center,
            entry: ends[0],
            exit: ends[1],
        }))
    }

    // Соседние полосы сравниваем только в пределах одного поперечного сечения.
    // Дальний участок пути остаётся прежним. Недоступный вариант не запрещает исходный.
    fn choose_corridor(
        &mut self,
        original: Crossing,
        from: Position,
        to: Position,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Crossing, String> {
        let axis = usize::from(original.entry[0] == original.exit[0]);
        let direction = (original.exit[axis] - original.entry[axis]).signum();
        let (dx, dy) = if axis == 0 {
            (direction, 0)
        } else {
            (0, direction)
        };
        let mut options = vec![original];
        for offset in -6..=6 {
            if offset == 0 {
                continue;
            }
            let mut point = world_position(original.center);
            point[1 - axis] += offset * super::CELL_SIZE;
            let Some(node) = self.node_at(point)? else {
                continue;
            };
            if node.z.abs_diff(original.center.z) > 32 || !self.throat(node, axis == 0)? {
                continue;
            }
            if let Some(other) = self.aligned_crossing(node, dx, dy)? {
                if !options.iter().any(|gate| gate.center == other.center) {
                    options.push(other);
                }
            }
        }
        let count = options.len();
        let mut best = None;
        for gate in options {
            let mut variants = vec![(gate, false)];
            if self.corridors.passed.contains(&gate.center) {
                if let Some(&(_, mut entry, mut exit)) = self
                    .corridors
                    .traces
                    .iter()
                    .find(|(node, _, _)| *node == gate.center)
                {
                    if (exit[axis] - entry[axis]).signum() != direction {
                        std::mem::swap(&mut entry, &mut exit);
                    }
                    if entry[1 - axis].abs_diff(gate.entry[1 - axis]) <= 8
                        && exit[1 - axis].abs_diff(gate.exit[1 - axis]) <= 8
                    {
                        variants.push((
                            Crossing {
                                entry,
                                exit,
                                ..gate
                            },
                            true,
                        ));
                    }
                }
            }
            for (candidate, reused) in variants {
                if !self.can_walk(from, candidate.entry)?
                    || !self.can_walk(candidate.entry, candidate.exit)?
                    || !self.can_walk(candidate.exit, to)?
                {
                    continue;
                }
                let mut score =
                    super::passages::route_cost(from, &[candidate.entry, candidate.exit, to]);
                if self.corridors.failed.contains(&gate.center) {
                    score += 384.0;
                }
                if self.corridors.locked == Some(gate.center) {
                    score -= 128.0;
                }
                if gate.center == original.center {
                    score -= 48.0;
                }
                if reused {
                    score -= 48.0;
                }
                if best.is_none_or(|(price, _, _)| score < price) {
                    best = Some((score, candidate, reused));
                }
            }
        }
        let Some((_, chosen, reused)) = best else {
            return Ok(original);
        };
        if count > 1 || reused {
            record(&format!(
                "event=route_corridor_group candidates={count} center={:?} reused={reused}",
                world_position(chosen.center)
            ))?;
        }
        Ok(chosen)
    }

    // При глубокой просадке опорой служит только непосредственно предыдущий
    // отчёт между двумя узкими полосами. Чужой нижний этаж не становится путём.
    pub(crate) fn can_reverse_gap(
        &mut self,
        current: Position,
        back: Position,
    ) -> Result<bool, String> {
        if !(16 * 16..=32 * 32).contains(&distance_squared(current, back))
            || current[2].abs_diff(back[2]) > 12
            || self
                .bounds
                .is_none_or(|bounds| !bounds.contains(back) || !bounds.contains(current))
            || !self.actors_clear(current, back)
            || self.doors.closed(current, back).is_some()
        {
            return Ok(false);
        }
        let Some(anchor) = self.node_at(back)? else {
            return Ok(false);
        };
        if anchor.z.abs_diff(back[2]) > 32 || self.has_start_layer(current)? {
            return Ok(false);
        }
        let super::CellState::Surface(floor) = self.surface_at(current, super::Level::Nearest)?
        else {
            return Ok(false);
        };
        if !(161..=352).contains(&(current[2] - floor.height)) || floor.nswe != super::FLAG_ALL {
            return Ok(false);
        }
        let axis = usize::from(current[1].abs_diff(back[1]) > current[0].abs_diff(back[0]));
        if current[1 - axis].abs_diff(back[1 - axis]) > 8 {
            return Ok(false);
        }
        for sign in [-1, 1] {
            let mut flank = false;
            for step in 1..=3 {
                let mut sample = current;
                sample[1 - axis] += sign * step * super::CELL_SIZE;
                if let Some(node) = self.node_at(sample)? {
                    if node.z.abs_diff(current[2]) <= 32 && self.throat(node, axis == 0)? {
                        flank = true;
                        break;
                    }
                }
            }
            if !flank {
                return Ok(false);
            }
        }
        for &(dx, dy) in &DIRECTIONS[..4] {
            if self.step(anchor, dx, dy, &mut false)?.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(crate) fn aligned_for_turn(&self, position: Position, waypoint: Position) -> bool {
        let Some(gate) = self
            .corridors
            .planned
            .iter()
            .find(|gate| gate.entry == waypoint)
        else {
            return true;
        };
        let transverse = usize::from(
            gate.entry[0].abs_diff(gate.exit[0]) > gate.entry[1].abs_diff(gate.exit[1]),
        );
        position[transverse].abs_diff(waypoint[transverse]) <= 8
    }

    // Сохранённая траектория может проходить сбоку от геометрической оси.
    // При округлении входа сверяем обе опоры и фактическую прямую через проём.
    pub(crate) fn can_enter_corridor(
        &mut self,
        position: Position,
        entry: Position,
        exit: Position,
    ) -> Result<bool, String> {
        if self.aligned_for_turn(position, entry) {
            return self.can_walk(position, exit);
        }
        let Some(gate) = self
            .corridors
            .planned
            .iter()
            .find(|gate| gate.entry == entry && gate.exit == exit)
            .copied()
        else {
            return Ok(false);
        };
        let axis = usize::from(entry[0].abs_diff(exit[0]) >= entry[1].abs_diff(exit[1]));
        let center = world_position(gate.center);
        if position[axis].abs_diff(center[axis]) > 8 || position[2].abs_diff(entry[2]) > 24 {
            return Ok(false);
        }
        self.can_walk(position, exit)
    }

    // На открытом месте проверяем отклонение поперёк пути со стороны
    // фактической позиции. У стены разрешаем только меньший свободный сдвиг.
    pub(crate) fn within_corridor(
        &mut self,
        origin: Position,
        target: Position,
        actual: Position,
    ) -> Result<bool, String> {
        let dx = f64::from(target[0]) - f64::from(origin[0]);
        let dy = f64::from(target[1]) - f64::from(origin[1]);
        let length = dx * dx + dy * dy;
        if length == 0.0 {
            return Ok(false);
        }
        let along = ((f64::from(actual[0]) - f64::from(origin[0])) * dx
            + (f64::from(actual[1]) - f64::from(origin[1])) * dy)
            / length;
        let projected = [
            (f64::from(origin[0]) + along.clamp(0.0, 1.0) * dx).round() as i32,
            (f64::from(origin[1]) + along.clamp(0.0, 1.0) * dy).round() as i32,
            actual[2],
        ];
        let width = if self.precise() { 16 } else { 64 };
        if distance_squared(projected, actual) > width * width {
            return Ok(false);
        }
        let Some(node) = self.node_at(actual)? else {
            return Ok(false);
        };
        if node.z.abs_diff(actual[2]) > 48 {
            return Ok(false);
        }
        Ok(actual == projected || self.can_walk(actual, projected)?)
    }

    pub(crate) fn precise(&self) -> bool {
        self.corridors.precise
    }

    pub(crate) fn begin_leg(
        &mut self,
        from: Position,
        to: Position,
        next: Option<Position>,
    ) -> Result<bool, String> {
        let mut tight = self.corridors.narrow_legs.contains(&to)
            || next.is_some_and(|point| self.corridors.narrow_legs.contains(&point))
            || self.passage_to(to).is_some()
            || next.is_some_and(|point| self.passage_to(point).is_some())
            || self.doors.crossing(from, to, false).is_some()
            || next.is_some_and(|point| self.doors.crossing(to, point, false).is_some());
        if let Some(gate) = self
            .corridors
            .planned
            .iter()
            .find(|gate| gate.entry == to || gate.exit == to || next == Some(gate.entry))
        {
            tight = true;
            self.corridors.locked = Some(gate.center);
        }
        if !tight {
            for point in [from, to] {
                let Some(node) = self.node_at(point)? else {
                    continue;
                };
                let gap = self
                    .returnable
                    .as_ref()
                    .and_then(|area| area.get(&node))
                    .copied();
                if self.difficult_area(node)
                    || self.recent_stalls.contains(&Self::area(node))
                    || (self.corridors.precise && gap.is_some_and(|g| g <= 3))
                    || self.throat(node, true)?
                    || self.throat(node, false)?
                {
                    tight = true;
                    break;
                }
            }
        }
        if !tight {
            self.corridors.locked = None;
        }
        self.corridors.precise = tight;
        Ok(tight)
    }

    // Короткое выравнивание по новому отчёту сохраняет проверенный хвост.
    pub(crate) fn realign(
        &mut self,
        position: Position,
        remaining: &[Position],
    ) -> Result<Option<Vec<Position>>, String> {
        let [entry, exit, ..] = remaining else {
            return Ok(None);
        };
        if !self
            .corridors
            .planned
            .iter()
            .any(|gate| gate.entry == *entry && gate.exit == *exit)
            || distance_squared(position, *entry) <= 16 * 16
            || distance_squared(position, *entry) > 96 * 96
            || !self.can_walk(position, *entry)?
            || !self.can_walk(*entry, *exit)?
        {
            return Ok(None);
        }
        Ok(Some(remaining.to_vec()))
    }

    pub(crate) fn align_corridors(
        &mut self,
        origin: Position,
        path: &mut Vec<Position>,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        self.corridors.planned.clear();
        self.corridors.narrow_legs.clear();
        let mut index = 0;
        let mut protected = 0;
        while index < path.len() {
            let from = if index == 0 { origin } else { path[index - 1] };
            let to = path[index];
            // Сохраняем обе опоры перехода через разрыв. Обычные участки
            // перед ним и после него могут содержать собственные проёмы.
            if self.passage_to(to).is_some() {
                index += 1;
                protected = index;
                continue;
            }
            let Some(mut node) = self.node_at(from)? else {
                index += 1;
                protected = index;
                continue;
            };
            let mut found = None;
            for (dx, dy) in line_steps(from, to) {
                let Some(next) = self.step(node, dx, dy, &mut false)? else {
                    break;
                };
                node = next;
                if (dx == 0 || dy == 0) && self.throat(node, dx != 0)? {
                    // Длинная теснина может не иметь пары открытых опор.
                    // Даже тогда не продлеваем команду за плановый поворот.
                    self.corridors.narrow_legs.insert(to);
                    if let Some(gate) = self.aligned_crossing(node, dx, dy)? {
                        found = Some(gate);
                        break;
                    }
                }
            }
            let Some(mut gate) = found else {
                index += 1;
                continue;
            };
            let axis = usize::from(gate.entry[0] == gate.exit[0]);
            let sign = (gate.exit[axis] - gate.entry[axis]).signum();
            let mut end = index;
            while end < path.len()
                && (path[end][axis] - gate.exit[axis]) * sign < 0
                && distance_squared(path[end], gate.exit) <= 144 * 144
            {
                end += 1;
            }
            if end == path.len()
                || (path[end][axis] - gate.exit[axis]) * sign < 0
                || path[index..=end]
                    .iter()
                    .any(|&point| self.passage_to(point).is_some())
            {
                index += 1;
                continue;
            }
            let mut start = index;
            while start > protected && distance_squared(path[start - 1], gate.entry) <= 48 * 48 {
                let previous = if start == 1 { origin } else { path[start - 2] };
                if !self.can_walk(previous, gate.entry)? {
                    break;
                }
                start -= 1;
            }
            let approach = if start == 0 { origin } else { path[start - 1] };
            gate = self.choose_corridor(gate, approach, path[end], record)?;
            if (approach[axis] - gate.entry[axis]) * sign >= 0
                && approach[1 - axis].abs_diff(gate.entry[1 - axis]) <= 8
            {
                gate.entry = approach;
            }
            if !self.can_walk(approach, gate.entry)?
                || !self.can_walk(gate.entry, gate.exit)?
                || !self.can_walk(gate.exit, path[end])?
            {
                index += 1;
                continue;
            }
            let mut points = Vec::new();
            if approach != gate.entry {
                points.push(gate.entry);
            }
            points.push(gate.exit);
            if path[end] == gate.exit {
                end += 1;
            }
            index = start + points.len();
            protected = index;
            path.splice(start..end, points);
            self.corridors.narrow_legs.remove(&to);
            record(&format!(
                "event=route_corridor entry={:?} exit={:?} known={} penalized={}",
                gate.entry,
                gate.exit,
                self.corridors.passed.contains(&gate.center),
                self.corridors.failed.contains(&gate.center)
            ))?;
            self.corridors.planned.push(gate);
        }
        Ok(())
    }

    pub(crate) fn corridor_point(&self, point: Position) -> bool {
        self.corridors
            .planned
            .iter()
            .any(|gate| gate.entry == point || gate.exit == point)
    }

    pub(crate) fn observe_corridor(
        &mut self,
        waypoint: Position,
        position: Position,
        success: bool,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        if success {
            if let Some(gate) = self
                .corridors
                .planned
                .iter()
                .find(|gate| gate.entry == waypoint)
            {
                self.corridors.entered = Some((gate.center, position));
            }
        }
        let Some(gate) = self
            .corridors
            .planned
            .iter()
            .find(|gate| gate.exit == waypoint || (!success && gate.entry == waypoint))
            .copied()
        else {
            return Ok(());
        };
        let center = world_position(gate.center);
        if success {
            let axis = usize::from(gate.entry[0] == gate.exit[0]);
            if distance_squared(position, gate.exit) > 48 * 48
                || (position[axis] - center[axis]) * (gate.exit[axis] - center[axis]) <= 0
            {
                return Ok(());
            }
            self.corridors.failed.remove(&gate.center);
            self.corridors.passed.insert(gate.center);
            if let Some((_, entry)) = self
                .corridors
                .entered
                .take()
                .filter(|(center, _)| *center == gate.center)
            {
                let traces = &mut self.corridors.traces;
                traces.retain(|(node, _, _)| *node != gate.center);
                if traces.len() >= 64 {
                    traces.pop_front();
                }
                traces.push_back((gate.center, entry, position));
            }
            self.corridors.locked = None;
        } else if distance_squared(position, center) <= 128 * 128 {
            self.corridors.locked = None;
            self.corridors
                .traces
                .retain(|(node, _, _)| *node != gate.center);
            self.corridors.passed.remove(&gate.center);
            self.corridors.failed.insert(gate.center);
        } else {
            return Ok(());
        }
        record(&format!(
            "event=route_corridor_result center={center:?} position={position:?} success={success}"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_slot_rechecks_layer_and_replaces_only_the_colliding_cell() {
        let mut nav = Navigator::new("unused");
        // Закрытая маска позволяет проверить адресацию без файла региона.
        let first = Node {
            geo_x: 32,
            geo_y: 32,
            z: 0,
            nswe: 0,
        };
        let above = Node { z: 128, ..first };
        let other = Node {
            geo_x: first.geo_x + (PAGE * SLOTS) as i32,
            ..first
        };
        let adjacent = Node { geo_x: 33, ..first };
        for node in [first, adjacent, above, other, first, adjacent, first] {
            assert!(nav.local_cell(node).unwrap().node == node);
        }
        assert_eq!(nav.corridors.hits, 2);
        assert_eq!(nav.corridors.misses, 5);
        assert_eq!(nav.corridors.pages.iter().flatten().count(), 1);
    }
}
