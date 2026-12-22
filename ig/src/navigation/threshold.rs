//! Локальный выход с порога и проверка обратного пути по наблюдениям.
use super::{
    geo_x, geo_y, line_steps, world_position, CellState, CityBounds, Level, Navigator, Node,
    CELL_SIZE, DIRECTIONS, FLAG_ALL, FLAG_E, FLAG_N, FLAG_S, FLAG_W, FLOOR_TOLERANCE, MAX_CLIMB,
};
use crate::world::{distance_squared, Position};

impl Navigator {
    // Временная зона и история прошлых отказов предсказывают риск входа.
    // Для обратного хода по фактическому следу сохраняем свежие блокировки,
    // геометрию, занятость и двери. Состояние возвращаем даже при ошибке карты.
    fn check_observed_return(
        &mut self,
        check: impl FnOnce(&mut Self) -> Result<bool, String>,
    ) -> Result<bool, String> {
        let areas = std::mem::take(&mut self.obstructions);
        let previous = self.ignore_history;
        self.ignore_history = true;
        let result = check(self);
        self.ignore_history = previous;
        self.obstructions = areas;
        result
    }

    // Только для обратного хода по двум отчётам одной команды. Слой ниже
    // Pawn проверяем на препятствия, но не используем как высоту назначения.
    pub(crate) fn can_reverse_trace(
        &mut self,
        current: Position,
        back: Position,
    ) -> Result<bool, String> {
        self.check_observed_return(|nav| nav.reverse_threshold_trace(current, back))
    }

    fn reverse_threshold_trace(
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
        self.check_observed_return(|nav| nav.reverse_segment(here, back))
    }

    fn reverse_segment(&mut self, here: Position, back: Position) -> Result<bool, String> {
        if here[2].abs_diff(back[2]) > 12
            || distance_squared(here, back) > 320 * 320
            || !self.actors_clear(here, back)
            || !self.doors.clear(here, back)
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
}
