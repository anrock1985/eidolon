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
        let Some(&gap) = self.returnable.as_ref().and_then(|area| area.get(&node)) else {
            return Ok(false);
        };
        if gap > 2 {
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
                if gap.is_none_or(|&gap| gap == RETURN_ONLY)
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

    pub(crate) fn align_corridors(
        &mut self,
        origin: Position,
        path: &mut Vec<Position>,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        self.corridors.planned.clear();
        if self.returnable.is_none() || self.has_passages() {
            return Ok(());
        }
        let mut index = 0;
        let mut protected = 0;
        while index < path.len() {
            let from = if index == 0 { origin } else { path[index - 1] };
            let to = path[index];
            let Some(mut node) = self.node_at(from)? else {
                break;
            };
            let mut found = None;
            for (dx, dy) in line_steps(from, to) {
                let Some(next) = self.step(node, dx, dy, &mut false)? else {
                    break;
                };
                node = next;
                if (dx == 0 || dy == 0) && self.throat(node, dx != 0)? {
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
            if end == path.len() || (path[end][axis] - gate.exit[axis]) * sign < 0 {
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
        } else if distance_squared(position, center) <= 128 * 128 {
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
