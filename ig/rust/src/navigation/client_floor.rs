//! Короткий выход с ошибочно заниженной поверхности.
use super::*;

impl Navigator {
    pub(crate) fn client_exit_valid(
        &mut self,
        here: Position,
        point: Position,
    ) -> Result<bool, String> {
        let (Some(start), Some(end)) = (self.node_at(here)?, self.node_at(point)?) else {
            return Ok(false);
        };
        if here[2] != point[2]
            || !(49..=96).contains(&(here[2] - start.z))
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
        if (dx == 0) == (dy == 0) || self.blocked.contains(&(start, (dx.signum(), dy.signum()))) {
            return Ok(false);
        }
        // Нижний слой не допускает подъём на 72, хотя Pawn уже стоит наверху.
        // Только один такой стык, с открытой верхней стороны и обратным проходом.
        let length = dx.abs().max(dy.abs());
        if end.z.abs_diff(here[2]) <= 24 && length <= 32 && end.nswe == FLAG_ALL {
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
        Ok(length <= 32 && start.z.abs_diff(end.z) <= 16 && self.can_walk(here, point)?)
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
