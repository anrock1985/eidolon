//! Память одного навигатора. Время монотонное, данные не переживают сессию.
use super::{distance_squared, Navigator, Position, Route};
use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::time::{Duration, Instant};

pub(super) struct History<K, const LIMIT: usize, const TTL: u64>(HashMap<K, Instant>);

impl<K, const LIMIT: usize, const TTL: u64> Default for History<K, LIMIT, TTL> {
    fn default() -> Self {
        Self(HashMap::new())
    }
}

impl<K: Copy + Eq + Hash, const LIMIT: usize, const TTL: u64> History<K, LIMIT, TTL> {
    pub(super) fn insert(&mut self, key: K) -> bool {
        self.expire();
        if self.0.len() == LIMIT && !self.contains(&key) {
            if let Some((&oldest, _)) = self.0.iter().min_by_key(|(_, time)| **time) {
                self.remove(&oldest);
            }
        }
        self.0.insert(key, Instant::now()).is_none()
    }

    // Снимок на один поиск. Не вызываем часы для каждого ребра A*.
    pub(super) fn expire(&mut self) {
        let now = Instant::now();
        self.0
            .retain(|_, time| now.duration_since(*time) < Duration::from_secs(TTL));
    }

    pub(super) fn has_other_than(&self, excluded: &std::collections::HashSet<K>) -> bool {
        self.0.keys().any(|key| !excluded.contains(key))
    }

    pub(super) fn contains(&self, key: &K) -> bool {
        self.0.contains_key(key)
    }

    pub(super) fn remove(&mut self, key: &K) {
        self.0.remove(key);
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

struct Trail {
    time: Instant,
    points: Vec<Position>,
}

#[derive(Default)]
pub(super) struct Routes(VecDeque<Trail>);

impl Navigator {
    // Сохраняем мягкий штраф на том же слое, даже если следующий NPC другой.
    pub(super) fn area(node: super::Node) -> Position {
        [
            node.geo_x.div_euclid(4),
            node.geo_y.div_euclid(4),
            node.z.div_euclid(64),
        ]
    }

    pub(super) fn difficult_area(&self, node: super::Node) -> bool {
        !self.difficult_areas.is_empty() && self.difficult_areas.contains(&Self::area(node))
    }

    pub(crate) fn record_stall(&mut self, position: Position) -> Result<bool, String> {
        let Some(node) = self.node_at(position)? else {
            return Ok(false);
        };
        let area = Self::area(node);
        if self.recent_stalls.insert(area) {
            return Ok(false);
        }
        Ok(self.difficult_areas.insert(area))
    }

    // Сохраняем наиболее резкую ступень на оставшемся пути к точке.
    // Первый отказ влияет на цену, повторный — на конкретное направление.
    pub(crate) fn failed_transition(
        &mut self,
        from: Position,
        to: Position,
    ) -> Result<Option<Position>, String> {
        let Some(mut node) = self.node_at(from)? else {
            return Ok(None);
        };
        let mut edge = None;
        let mut largest = 0;
        for (dx, dy) in super::line_steps(from, to).take(8) {
            let Some(next) = self.step(node, dx, dy, &mut false)? else {
                break;
            };
            let rise = node.z.abs_diff(next.z);
            if rise > largest && (next.z - node.z).signum() == (to[2] - from[2]).signum() {
                edge = Some((node, (dx, dy), next));
                largest = rise;
            }
            node = next;
        }
        let Some((origin, direction, landing)) = edge else {
            return Ok(None);
        };
        let key = (landing, (landing.z - origin.z).signum());
        if !self.risky_landings.insert(key) {
            self.repeated_failures.insert((origin, direction));
        }
        Ok(Some(super::world_position(landing)))
    }

    pub(crate) fn remember_route(&mut self, points: Vec<Position>) {
        if !(2..=128).contains(&points.len()) {
            return;
        }
        let routes = &mut self.routes.0;
        routes.retain(|trail| trail.points != points);
        routes.push_front(Trail {
            time: Instant::now(),
            points,
        });
        routes.truncate(32);
    }

    // Проверяем только близкий хвост пройденного пути. Специальные переходы
    // требуют собственного подтверждения и в обычный маршрут не попадают.
    pub(super) fn reuse_route(
        &mut self,
        from: Position,
        to: Position,
        radius: u32,
    ) -> Result<Option<Route>, String> {
        let limit = u128::from(radius).pow(2);
        if self
            .bounds
            .is_some_and(|bounds| !bounds.contains(from) || !bounds.contains(to))
            || distance_squared(from, to) <= limit
            || !self.blocked.is_empty()
            || self.retreat_obstacle.is_some()
        {
            return Ok(None);
        }
        self.routes
            .0
            .retain(|trail| trail.time.elapsed() < Duration::from_secs(900));
        for index in 0..self.routes.0.len() {
            let points = &self.routes.0[index].points;
            let end = *points.last().unwrap();
            if distance_squared(end, to) > limit || end[2].abs_diff(to[2]) > 48 {
                continue;
            }
            let Some(join) = points
                .iter()
                .rposition(|&point| distance_squared(point, from) <= 64 * 64)
            else {
                continue;
            };
            let mut suffix = points[join..].to_vec();
            if suffix[0] == from {
                suffix.remove(0);
            }
            if suffix.is_empty()
                || Self::excessive_detour(from, to, &suffix)
                || !self.clear_to_target(end, to)?
            {
                continue;
            }
            let mut previous = from;
            let mut valid = true;
            for &point in &suffix {
                let Some(start) = self.node_at(previous)? else {
                    valid = false;
                    break;
                };
                if !self.can_walk(previous, point)?
                    || ((!self.risky_landings.is_empty()
                        || !self.difficult_areas.is_empty()
                        || self.corridors.has_penalties())
                        && !self.shortcut_within_cost(previous, start, point, 39)?)
                {
                    valid = false;
                    break;
                }
                previous = point;
            }
            if valid {
                self.cache_hits += 1;
                return Ok(Some(Route::Found(suffix)));
            }
        }
        Ok(None)
    }

    pub(crate) fn confirm_segment(
        &mut self,
        from: Position,
        to: Position,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        if self.previous_failures.is_empty()
            && self.repeated_failures.is_empty()
            && self.blocked.is_empty()
            && self.risky_landings.is_empty()
        {
            return Ok(());
        }
        let before = self.repeated_failures.0.len();
        if let Some(mut node) = self.node_at(from)? {
            for (dx, dy) in super::line_steps(from, to) {
                let key = (node, (dx, dy));
                self.previous_failures.remove(&key);
                self.repeated_failures.remove(&key);
                self.blocked.retain(|exit| *exit != key);
                let Some(next) = self.step(node, dx, dy, &mut false)? else {
                    break;
                };
                self.risky_landings
                    .remove(&(next, (next.z - node.z).signum()));
                node = next;
            }
        }
        let removed = before - self.repeated_failures.0.len();
        if removed > 0 {
            record(&format!(
                "event=route_cache_cleared from={from:?} to={to:?} count={removed}"
            ))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembered_segment_rechecks_dynamic_obstacles_on_its_floor() {
        let root =
            crate::run_log::create_run_directory(&std::env::temp_dir(), "route-cache").unwrap();
        std::fs::write(root.join("20_18.l2j"), vec![0; 256 * 256 * 3]).unwrap();
        let mut nav = Navigator::new(&root);
        let from = [152, 152, 0];
        let to = [552, 152, 0];
        nav.remember_route(vec![from, to]);
        for (height, allowed) in [(256, true), (0, false), (256, true)] {
            nav.update_actors(std::iter::once([352, 152, height]));
            assert_eq!(nav.reuse_route(from, to, 32).unwrap().is_some(), allowed);
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[ignore = "Нужна локальная геодата Gludin"]
    fn gludin_routes_of_0_2_53() {
        let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        nav.city_sectors(
            [-80008, 154376, -3168],
            super::super::CityBounds {
                center: [-82000, 151000],
                radius: 4096,
            },
        )
        .unwrap();
        nav.avoid_after_retreat([-84822, 151857, -3129]);
        let Route::Found(detour) = nav
            .route_with_passages(
                [-84761, 151677, -3129],
                [-85019, 152592, -3178],
                80,
                &mut |_| Ok(()),
            )
            .unwrap()
        else {
            panic!("Нет обхода узкого выхода")
        };
        assert!(detour.iter().all(|p| p[2] >= -3258));
        assert!(detour[0][1] < 151677);
        let origin = [-80421, 153470, -3178];
        let pair = [[-80387, 153328, -3176], [-80386, 153282, -3176]];
        for goal in pair {
            nav.reset_obstacles();
            nav.update_actors(
                pair.into_iter()
                    .filter(|p| *p != goal)
                    .chain([[-80448, 153408, -3176], [-80448, 153208, -3176]]),
            );
            assert_eq!(nav.route(origin, goal, 80).unwrap(), Route::Unreachable);
            let Route::Found(points) = nav.dialog_approach(origin, goal, false).unwrap() else {
                panic!("Нет позиции для диалога")
            };
            assert_eq!(points.is_empty(), goal == pair[0]);
            let last = points.last().copied().unwrap_or(origin);
            assert!(nav.can_request_dialog(last, goal).unwrap());
            assert!(!nav
                .can_request_dialog([last[0], last[1], last[2] + 160], goal)
                .unwrap());
        }
        nav.reset_obstacles();
        nav.update_actors(std::iter::empty());
        let from = [-80487, 153262, -3178];
        let goal = [-79369, 153318, -3159];
        let mut links = Vec::new();
        for _ in 0..2 {
            let Route::Found(points) = nav
                .route_with_passages(from, goal, 80, &mut |_| Ok(()))
                .unwrap()
            else {
                panic!("Нет прохода")
            };
            let link = points.into_iter().find_map(|p| nav.passage_to(p)).unwrap();
            links.push(link);
            nav.record_passage(link, false);
        }
        assert_ne!(links[0], links[1]);
        assert!(links[1].contains([-79757, 153629, -3161]));
        assert!(!links[1].contains([-79602, 153629, -3161]));
        assert!(Navigator::excessive_detour(
            [-79745, 153722, -3178],
            [-79384, 153624, -3360],
            &[[-84152, 154168, -3168], [-79544, 153688, -3360]]
        ));
    }

    #[test]
    fn stalls_are_local_to_a_layer_and_expire() {
        let mut nav = Navigator::new("");
        let node = super::super::Node::new(8, 8, super::super::Surface::flat(0));
        let other_floor = super::super::Node { z: 128, ..node };
        let key = Navigator::area(node);
        nav.difficult_areas.insert(key);
        nav.reset_obstacles();
        assert!(nav.difficult_area(node));
        assert!(!nav.difficult_area(other_floor));
        *nav.difficult_areas.0.get_mut(&key).unwrap() -= Duration::from_secs(180);
        nav.reset_obstacles();
        assert!(!nav.difficult_area(node));
    }

    #[test]
    fn history_expires_and_evicts_oldest() {
        let mut history = History::<u32, 2, 30>::default();
        history.insert(1);
        *history.0.get_mut(&1).unwrap() -= Duration::from_secs(10);
        history.insert(2);
        history.insert(3);
        assert!(!history.contains(&1));
        *history.0.get_mut(&2).unwrap() -= Duration::from_secs(30);
        history.expire();
        assert!(!history.contains(&2));
        assert!(history.contains(&3));
    }
}
