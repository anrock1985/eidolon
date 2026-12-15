//! Один локальный поиск для подхода к NPC и выхода из тесного места.
use super::*;

enum Goal<'a> {
    Dialog(Position, bool),
    Escape(&'a [Position]),
}

pub(crate) fn same_heading(origin: Position, a: Position, b: Position) -> bool {
    let vector = |p: Position| {
        (
            i128::from(p[0]) - i128::from(origin[0]),
            i128::from(p[1]) - i128::from(origin[1]),
        )
    };
    let ((x, y), (u, v)) = (vector(a), vector(b));
    let dot = x * u + y * v;
    dot > 0 && 2 * dot * dot >= (x * x + y * y) * (u * u + v * v)
}

impl Navigator {
    pub(super) fn local_dialog(
        &mut self,
        origin: Position,
        npc: Position,
        retry: bool,
    ) -> Result<Option<Vec<Position>>, String> {
        self.local_path(origin, Goal::Dialog(npc, retry), 512)
    }

    pub(crate) fn escape_step(
        &mut self,
        origin: Position,
        tried: &[Position],
    ) -> Result<Option<(Position, u32)>, String> {
        for radius in [128, 256, 512] {
            if let Some(path) = self.local_path(origin, Goal::Escape(tried), radius)? {
                return Ok(Some((path[0], radius)));
            }
        }
        Ok(None)
    }

    // Перед выводом о тупике перепроверяем даже единственный проход.
    // Двери, занятость, геометрия и реальные отказы этой попытки остаются.
    pub(crate) fn recheck_exit(
        &mut self,
        origin: Position,
        tried: &[Position],
    ) -> Result<Option<Position>, String> {
        let saved = self.ignore_history;
        self.ignore_history = true;
        let result = self.find_small_exit(origin, tried, true);
        self.ignore_history = saved;
        result
    }

    // В тупике может не быть площадки с четырьмя выходами. Ищем
    // небольшой обратимый шаг, включая диагональ возле колонны.
    pub(crate) fn small_exit(
        &mut self,
        origin: Position,
        tried: &[Position],
    ) -> Result<Option<Position>, String> {
        self.find_small_exit(origin, tried, false)
    }

    fn find_small_exit(
        &mut self,
        origin: Position,
        tried: &[Position],
        recheck: bool,
    ) -> Result<Option<Position>, String> {
        let Some(start) = self.node_at(origin)? else {
            return Ok(None);
        };
        for length in [64, 48, 32, 16] {
            for (dx, dy) in DIRECTIONS {
                let mut point = [origin[0] + dx * length, origin[1] + dy * length, origin[2]];
                if tried.iter().any(|&old| {
                    let x = i64::from(old[0]) - i64::from(origin[0]);
                    let y = i64::from(old[1]) - i64::from(origin[1]);
                    let dot = x * i64::from(dx) + y * i64::from(dy);
                    let cross = x * i64::from(dy) - y * i64::from(dx);
                    dot > 0 && cross.abs() * 3 <= dot
                }) || self.bounds.is_some_and(|b| !b.contains(point))
                {
                    continue;
                }
                let Some(floor) = self.node_at(point)? else {
                    continue;
                };
                if floor.z.abs_diff(origin[2]) > 32 {
                    continue;
                }
                // На ровном участке сохраняем фактическую высоту клиента.
                if floor.z != start.z {
                    point[2] = floor.z;
                }
                if self.passage_to(point).is_some() || !self.can_walk(origin, point)? {
                    continue;
                }
                // Pawn может уже стоять внутри временной отметки. Она
                // запрещает вход, но не должна отменять выход из неё.
                let reversible = if recheck {
                    let saved = std::mem::take(&mut self.obstructions);
                    let result = self.can_walk(point, origin);
                    self.obstructions = saved;
                    result?
                } else {
                    self.can_walk(point, origin)?
                };
                if reversible {
                    return Ok(Some(point));
                }
            }
        }
        Ok(None)
    }

    // У ворот клиент после уточнения стоит на 86 единиц выше карты.
    // Нужны два согласованных наблюдения, обратимый шаг и тот же слой
    // на всём отрезке. Высоту нижней поверхности в команду не подставляем.
    pub(crate) fn level_step(
        &mut self,
        origin: Position,
        tried: &[Position],
    ) -> Result<Option<Position>, String> {
        let Some(start) = self.node_at(origin)? else {
            return Ok(None);
        };
        if !(49..=96).contains(&start.z.abs_diff(origin[2])) {
            return Ok(None);
        }
        self.offset_exit(origin, start, 0, tried, None)
    }

    fn local_path(
        &mut self,
        origin: Position,
        goal: Goal,
        radius: u32,
    ) -> Result<Option<Vec<Position>>, String> {
        let Some(start) = self.node_at(origin)? else {
            return Ok(None);
        };
        let mut frontier = BinaryHeap::from([Reverse((0u32, start))]);
        let mut reached = HashMap::from([(start, (0u32, None))]);
        let mut best = None;
        while let Some(Reverse((cost, node))) = frontier.pop() {
            if best.is_some_and(|(score, _)| cost >= score) || reached.len() > 4096 {
                break;
            }
            if reached[&node].0 != cost {
                continue;
            }
            let point = world_position(node);
            let travel = distance_squared(origin, point);
            let edge_cost = self.edge_cost(node)?;
            let mut exits = 0;
            for (dx, dy) in DIRECTIONS {
                let Some(next) = self.step(node, dx, dy, &mut false)? else {
                    continue;
                };
                let dest = world_position(next);
                let distance = distance_squared(origin, dest);
                if distance > u128::from(radius).pow(2)
                    || self.bounds.is_some_and(|bounds| !bounds.contains(dest))
                    || !self.actors_clear(if node == start { origin } else { point }, dest)
                {
                    continue;
                }
                if let Goal::Escape(tried) = goal {
                    if node == start && tried.iter().any(|&p| same_heading(origin, p, dest)) {
                        continue;
                    }
                    if self.step(next, -dx, -dy, &mut false)? != Some(node) {
                        continue;
                    }
                    // На пандусе суммарный перепад может превышать высоту
                    // ступени. За пределами обычного допуска нужен плавный
                    // обратимый склон с набором не более 1 на 2 по горизонтали.
                    let rise = dest[2].abs_diff(origin[2]);
                    if rise > 32 {
                        let horizontal = [dest[0], dest[1], origin[2]];
                        if rise > 128
                            || node.z.abs_diff(next.z) > CELL_SIZE as u32
                            || u128::from(rise * 2).pow(2) > distance_squared(origin, horizontal)
                        {
                            continue;
                        }
                    }
                } else if dest[2].abs_diff(origin[2]) > 32 {
                    continue;
                }
                exits += 1;
                let step_cost = if dx * dy == 0 { 10 } else { 14 };
                let weight = cost + edge_cost + step_cost + self.terrain_cost(node, next);
                if reached.get(&next).is_none_or(|&(old, _)| weight < old) {
                    reached.insert(next, (weight, Some(node)));
                    frontier.push(Reverse((weight, next)));
                }
            }
            if node == start
                || self
                    .returnable
                    .as_ref()
                    .is_some_and(|map| map.get(&node) == Some(&RETURN_ONLY))
            {
                continue;
            }
            let penalty = match goal {
                Goal::Escape(tried) if travel >= 80 * 80 && exits >= 4 => {
                    (8 - exits) * 24
                        + if tried.iter().any(|&p| same_heading(origin, p, point)) {
                            60
                        } else {
                            0
                        }
                }
                Goal::Dialog(npc, retry)
                    if (!retry || travel >= 56 * 56) && self.dialog_position(point, npc)? =>
                {
                    (8 - exits) * 5 + dialog::stand_penalty(point, npc)
                }
                _ => continue,
            };
            if best.is_none_or(|(score, _)| cost + penalty < score) {
                best = Some((cost + penalty, node));
            }
        }
        let Some((_, mut node)) = best else {
            return Ok(None);
        };
        let mut path = vec![node];
        while let Some(parent) = reached[&node].1 {
            path.push(parent);
            node = parent;
        }
        path.reverse();
        if let Goal::Escape(tried) = goal {
            // За первым поворотом путь может вернуться к прежней оси.
            // Срезать этот поворот в сторону застревания нельзя.
            for &step in path.iter().skip(1).take(8).rev() {
                let p = world_position(step);
                if distance_squared(origin, p) >= 12 * 12
                    && !tried.iter().any(|&q| same_heading(origin, p, q))
                    && self.can_walk(origin, p)?
                    && self.can_walk(p, origin)?
                {
                    return Ok(Some(vec![p]));
                }
            }
            return Ok(None);
        }
        self.smooth(origin, &path)
    }
}
