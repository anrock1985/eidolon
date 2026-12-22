//! Короткий выход с ошибочно заниженной поверхности.
use super::*;

impl Navigator {
    // При движении вдоль края собственной временной зоны округление
    // координат может дать короткое сближение с центром. Допускаем
    // потерю не более единицы по радиусу и только с удалением в конце.
    fn tangential_exit(area: &Obstruction, here: Position, point: Position) -> bool {
        let start = distance_squared(here, area.center);
        if start >= area.radius.pow(2) as u128 || distance_squared(point, area.center) <= start {
            return false;
        }
        let axis = usize::from(here[0] == point[0]);
        let mut closest = here;
        closest[axis] =
            area.center[axis].clamp(here[axis].min(point[axis]), here[axis].max(point[axis]));
        let nearest = distance_squared(closest, area.center);
        (nearest as f64).sqrt() + 1.0 >= (start as f64).sqrt()
    }

    pub(crate) fn client_exit_valid(
        &mut self,
        here: Position,
        point: Position,
    ) -> Result<bool, String> {
        if here[2] != point[2]
            || (here[0] == point[0]) == (here[1] == point[1])
            || distance_squared(here, point) > 32 * 32
        {
            return Ok(false);
        }
        if !self
            .obstructions
            .iter()
            .any(|area| Self::tangential_exit(area, here, point))
        {
            return self.check_client_exit(here, point);
        }
        let saved = self.obstructions.clone();
        self.obstructions
            .retain(|area| !Self::tangential_exit(area, here, point));
        let result = self.check_client_exit(here, point);
        self.obstructions = saved;
        result
    }

    fn check_client_exit(&mut self, here: Position, point: Position) -> Result<bool, String> {
        let (Some(start), Some(end)) = (self.node_at(here)?, self.node_at(point)?) else {
            return Ok(false);
        };
        if !(49..=96).contains(&(here[2] - start.z))
            || self.bounds.is_some_and(|b| !b.contains(point))
            || self.passage_to(point).is_some()
            || !self.actors_clear(here, point)
        {
            return Ok(false);
        }
        // При проверке обратного направления разрешаем вернуться в собственную
        // временную зону. Персонажи и двери по-прежнему проверяются.
        let zones = std::mem::take(&mut self.obstructions);
        let reverse = self.can_walk(point, here);
        self.obstructions = zones;
        if !reverse? {
            return Ok(false);
        }
        let dx = point[0] - here[0];
        let dy = point[1] - here[1];
        if self.blocked.contains(&(start, (dx.signum(), dy.signum()))) {
            return Ok(false);
        }
        // Нижний слой не допускает подъём на 72, хотя Pawn уже стоит наверху.
        // Только один такой стык, с открытой верхней стороны и обратным проходом.
        if end.z.abs_diff(here[2]) <= 24 && end.nswe == FLAG_ALL {
            let adjacent = [
                here[0] + 16 * dx.signum(),
                here[1] + 16 * dy.signum(),
                here[2],
            ];
            let Some(upper) = self.node_at(adjacent)? else {
                return Ok(false);
            };
            return Ok(upper.nswe == FLAG_ALL
                && upper.z.abs_diff(here[2]) <= 24
                && self.supports_side_exit(upper, dx.signum(), dy.signum())?
                && self.can_walk(adjacent, point)?);
        }
        Ok(start.z.abs_diff(end.z) <= 16 && self.can_walk(here, point)?)
    }

    pub(crate) fn client_exit(
        &mut self,
        here: Position,
        tried: &[Position],
        hints: &[Position],
    ) -> Result<Option<Position>, String> {
        let mut best = None;
        for &(dx, dy) in &DIRECTIONS[..4] {
            for length in [32, 16] {
                let point = [here[0] + dx * length, here[1] + dy * length, here[2]];
                if tried.iter().any(|&old| same_heading(here, old, point))
                    || !self.client_exit_valid(here, point)?
                {
                    continue;
                }
                let gap = self.nearest_height(point)?.unwrap().abs_diff(here[2]);
                let known = hints.iter().any(|&p| distance_squared(point, p) <= 16 * 16);
                let score = (gap > 24, !known, Reverse(length), gap, point);
                best = Some(best.map_or(score, |prior| score.min(prior)));
            }
        }
        Ok(best.map(|(_, _, _, _, p)| p))
    }
}

#[test]
fn tangential_exit_rejects_reentry_and_a_cut_through_the_zone() {
    let area = Obstruction {
        center: [0; 3],
        radius: 64,
        until: Instant::now(),
    };
    assert!(Navigator::tangential_exit(&area, [5, 46, 0], [-27, 46, 0]));
    assert!(!Navigator::tangential_exit(
        &area,
        [12, 46, 0],
        [-20, 46, 0]
    ));
    assert!(!Navigator::tangential_exit(&area, [-27, 46, 0], [5, 46, 0]));
    assert!(!Navigator::tangential_exit(&area, [5, 64, 0], [-27, 64, 0]));
}

#[test]
#[ignore = "Нужна геодата Gludin"]
fn gludin_083() {
    let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    for (x, y) in [
        (-84810, 151950),
        (-84808, 151953),
        (-84808, 151969),
        (-84808, 151966),
    ] {
        let here = [x, y, -3129];
        let west = [x - 32, y, -3129];
        assert_eq!(nav.client_exit(here, &[], &[]).unwrap(), Some(west));
        assert!(!nav.client_exit_valid(here, [-84792, y, -3129]).unwrap());
        assert_ne!(nav.client_exit(here, &[west], &[west]).unwrap(), Some(west));
        nav.update_actors(std::iter::once(west));
        assert_ne!(nav.client_exit(here, &[], &[west]).unwrap(), Some(west));
        nav.update_actors(std::iter::empty());
    }
}
