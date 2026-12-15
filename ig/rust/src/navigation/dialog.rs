//! Поиск доступной позиции для диалога в пределах досягаемости NPC.
use super::{
    geo_x, geo_y, passages, world_position, world_x, world_y, Navigator, Route, DIRECTIONS,
    RETURN_ONLY,
};
use crate::world::{distance_squared, Position};

// 150 — жёсткий предел пробы. Оставляем запас на остановку раньше
// команды, сохраняя дальнюю точку, если стойка не даёт подойти ближе.
pub(super) fn stand_penalty(point: Position, npc: Position) -> u32 {
    let distance = distance_squared(point, npc).isqrt() as u32;
    distance.saturating_sub(80) * 2 + distance.saturating_sub(120) * 4
}

impl Navigator {
    pub(crate) fn dialog_goal(&self) -> Option<(Position, Position)> {
        self.dialog_goal
    }

    pub(crate) fn begin_dialog_probe(
        &mut self,
        from: Position,
        to: Position,
    ) -> Result<bool, String> {
        if !self.dialog_position(from, to)? {
            return Ok(false);
        }
        self.dialog_goal = Some((to, from));
        Ok(true)
    }

    pub(crate) fn clear_dialog_goal(&mut self) {
        self.dialog_goal = None;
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
        let mut outer = [None; 2];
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
                let distance = distance_squared(point, to);
                if distance > 80 * 80 {
                    let band = usize::from(distance > 120 * 120);
                    if outer[band].is_none_or(|(previous, _)| travel < previous) {
                        outer[band] = Some((travel, point));
                    }
                } else {
                    candidates.push((travel, point));
                }
            }
        }
        candidates.sort_unstable();
        // Внутренние клетки могут быть заперты за стойкой вместе с NPC.
        // Проверяем и подход с запасом, и самый край досягаемости.
        candidates.truncate(3 - outer.iter().flatten().count());
        candidates.extend(outer.into_iter().flatten());
        let mut best = None;
        let mut failure = Route::Unreachable;
        for (_, point) in candidates.into_iter().take(3) {
            match self.route_with_passages(from, point, 0, &mut |_| Ok(()))? {
                Route::Found(points) => {
                    let stand = points.last().copied().unwrap_or(from);
                    let cost =
                        passages::route_cost(from, &points) + f64::from(stand_penalty(stand, to));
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
}
