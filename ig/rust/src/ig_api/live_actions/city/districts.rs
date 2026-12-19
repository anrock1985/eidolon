//! Район сохраняет исходный идентификатор при смене точки подхода.
use super::{
    distance_squared, AreaRefresh, HashMap, HashSet, Navigator, Position, Survey, SECTOR_RADIUS,
};
use std::collections::BTreeMap;

const ATTEMPTS_PER_PASS: usize = 3;

#[derive(Default)]
pub(super) struct Districts {
    trials: HashMap<Position, Vec<Position>>,
    deferred_routes: HashSet<Position>,
    unresolved: BTreeMap<Position, (Position, &'static str)>,
    rejected_sites: HashMap<Position, HashSet<Position>>,
    reconsidered: HashSet<Position>,
    direct_retries: HashSet<Position>,
    last_view: Option<Position>,
    reopened: usize,
    pub(super) changed: usize,
}

impl Districts {
    pub(super) fn tried(&self, primary: Position) -> Option<&[Position]> {
        self.trials.get(&primary).map(Vec::as_slice)
    }

    pub(super) fn reached(&mut self, primary: Position) {
        self.rejected_sites.remove(&primary);
        self.trials.remove(&primary);
        self.deferred_routes.remove(&primary);
        self.unresolved.remove(&primary);
    }

    // Считаем только полные отказы площадок. Отсутствие пути, лимит
    // поиска и пустая выборка сами по себе ничего не доказывают.
    pub(super) fn site_failure(
        &mut self,
        primary: Position,
        choices: &[Position],
        retry: bool,
    ) -> &'static str {
        if choices.is_empty() || self.trials.contains_key(&primary) {
            return "unsafe_site";
        }
        let sites = self.rejected_sites.entry(primary).or_default();
        let checked_primary = sites.contains(&primary);
        sites.extend(choices.iter().copied());
        if retry
            && checked_primary
            && choices.contains(&primary)
            && choices.len() >= 3
            && sites.len() >= 3
        {
            "no_safe_site"
        } else {
            "unsafe_site"
        }
    }

    pub(super) fn has_deferred_route(&self, primary: Position) -> bool {
        self.deferred_routes.contains(&primary)
    }

    pub(super) fn take_deferred_route(&mut self, primary: Position) -> bool {
        self.deferred_routes.remove(&primary)
    }

    pub(super) fn reopen(
        &mut self,
        sectors: &mut Vec<Position>,
        cause: &AreaRefresh,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        if let AreaRefresh::Expired(areas) = cause {
            return record(&format!(
                "event=city_sector_recheck expired=true areas={} retained={}",
                areas.len(),
                self.unresolved.len()
            ));
        }
        if !matches!(cause, AreaRefresh::Full) {
            return Ok(());
        }
        self.rejected_sites.clear();
        for (primary, _) in std::mem::take(&mut self.unresolved) {
            self.reached(primary);
            self.reopened += 1;
            sectors.push(primary);
            record(&format!(
                "event=city_sector_reopened point={primary:?} expired=false"
            ))?;
        }
        record("event=city_sector_recheck expired=false retained=0")
    }

    // Новая точка старта может дать другой путь. Не переоткрываем одну
    // и ту же цель на каждом развороте между двумя улицами.
    pub(super) fn reconsider(
        &mut self,
        here: Position,
        sectors: &mut Vec<Position>,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        let candidates: Vec<_> = self
            .unresolved
            .iter()
            .filter_map(|(&point, &(origin, reason))| {
                (!matches!(reason, "unsafe_site" | "no_safe_site")
                    && !self.reconsidered.contains(&point)
                    && super::super::trail::xy(here, origin) >= 640 * 640
                    && super::super::trail::xy(here, point).isqrt() + 320
                        <= super::super::trail::xy(origin, point).isqrt())
                .then_some(point)
            })
            .collect();
        for point in candidates {
            self.reconsidered.insert(point);
            self.reached(point);
            self.reopened += 1;
            sectors.push(point);
            record(&format!(
                "event=city_sector_reopened point={point:?} origin={here:?} reason=closer_origin"
            ))?;
        }
        Ok(())
    }

    pub(super) fn needs_view(&self, here: Position) -> bool {
        !self.unresolved.is_empty()
            && self.last_view.is_none_or(|old| {
                super::super::trail::xy(here, old) >= 160 * 160 || here[2].abs_diff(old[2]) > 32
            })
    }

    // Сбоку может открыться прямая дорога без заметного сокращения
    // расстояния до района. Проверяем только близкие неподтверждённые цели.
    pub(super) fn reconsider_visible(
        &mut self,
        here: Position,
        sectors: &mut Vec<Position>,
        nav: &mut Navigator,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        use super::super::trail::xy;
        self.last_view = Some(here);
        let mut visible = Vec::new();
        for (&point, &(origin, reason)) in &self.unresolved {
            if reason == "unconfirmed_approach"
                && !self.direct_retries.contains(&point)
                && xy(here, origin) >= 320 * 320
                && xy(here, point) <= 1280 * 1280
            {
                // Центр может быть за препятствием. Проверяем также уже известные
                // площадки, сохраняя прежний лимит одного возврата на весь район.
                let sites = self.tried(point).unwrap_or_default();
                for site in
                    std::iter::once(point).chain(sites.iter().copied().filter(|&p| p != point))
                {
                    if (site == point
                        || nav.same_sector(point, site) && site[2].abs_diff(point[2]) <= 32)
                        && xy(here, site) <= 1280 * 1280
                        && nav.can_walk(here, site)?
                    {
                        visible.push((point, site));
                        break;
                    }
                }
            }
        }
        for (point, site) in visible {
            self.direct_retries.insert(point);
            self.reached(point);
            self.reopened += 1;
            sectors.push(point);
            record(&format!(
                "event=city_sector_reopened point={point:?} origin={here:?} reason=direct_path site={site:?}"
            ))?;
        }
        Ok(())
    }

    pub(super) fn unavailable(&self) -> usize {
        self.unresolved
            .values()
            .filter(|(_, reason)| *reason == "no_safe_site")
            .count()
    }

    pub(super) fn stats(&self) -> String {
        format!(
            "event=city_district_stats alternatives={} reopened={} unresolved={} unavailable={}",
            self.changed,
            self.reopened,
            self.unresolved.len() - self.unavailable(),
            self.unavailable()
        )
    }

    pub(super) fn report(
        &self,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<usize, String> {
        for (primary, (origin, reason)) in &self.unresolved {
            if *reason == "no_safe_site" {
                let mut sites: Vec<_> = self.rejected_sites[primary].iter().copied().collect();
                sites.sort_unstable();
                let checked = sites.len();
                record(&format!("event=city_sector_unavailable point={primary:?} origin={origin:?} reason={reason} checked={checked} sites={sites:?}"))?;
                continue;
            }
            record(&format!(
                "event=city_sector_unresolved point={primary:?} origin={origin:?} reason={reason}"
            ))?;
        }
        Ok(self.unresolved.len() - self.unavailable())
    }
}

impl Survey {
    pub(super) fn cover_deferred(
        &mut self,
        position: Position,
        navigator: &mut Navigator,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut reached = Vec::new();
        for &primary in self
            .postponed
            .iter()
            .chain(self.districts.unresolved.keys())
        {
            if distance_squared(position, primary) <= u128::from(SECTOR_RADIUS).pow(2)
                && navigator.clear_to_target(position, primary)?
            {
                reached.push(primary);
            }
        }
        for primary in reached {
            self.postponed.retain(|&point| point != primary);
            self.districts.reached(primary);
            self.passing_sectors += 1;
            record(&format!("event=city_sector_reached point={primary:?} source=passing position={position:?} deferred=true"))?;
        }
        Ok(())
    }

    pub(super) fn retry_district(
        &mut self,
        primary: Position,
        point: Position,
        actual: Position,
        reason: &'static str,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        self.coverage.require_visit(primary);
        // Если маршрут был отложен только из-за цены или уклона, оставляем
        // его на повторный расчёт после проверки других площадок.
        if primary == point
            && !self.retrying_sectors
            && matches!(reason, "steep_climb" | "layer_detour")
        {
            self.districts.deferred_routes.insert(primary);
        }
        let tried = self.districts.trials.entry(primary).or_default();
        tried.push(point);
        let limit = if self.retrying_sectors {
            2 * ATTEMPTS_PER_PASS
        } else {
            ATTEMPTS_PER_PASS
        };
        if tried.len() >= limit {
            return self.defer_district(primary, actual, reason, record);
        }
        self.sectors.push(primary);
        record(&format!("event=city_sector_retry point={primary:?} failed={point:?} origin={actual:?} reason={reason} attempts={}", tried.len()))
    }

    pub(super) fn defer_district(
        &mut self,
        primary: Position,
        actual: Position,
        reason: &'static str,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        self.coverage.require_visit(primary);
        if self.retrying_sectors {
            self.districts.unresolved.insert(primary, (actual, reason));
            return record(&format!(
                "event=city_sector_pending point={primary:?} origin={actual:?} reason={reason}"
            ));
        }
        self.postponed.push(primary);
        record(&format!(
            "event=city_sector_postponed point={primary:?} origin={actual:?} reason={reason}"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sector_edge_does_not_trigger_a_return_or_credit_a_visit() {
        use super::super::{ActorSummary, Candidate, NavFailure, WalkMode};
        let mut run = super::super::super::tests::flat_navigation();
        let origin = [152, 152, 0];
        let goal = [352, 152, 0];
        run.city = Some(Survey::new(super::super::GLUDIN, vec![]));
        run.route_position = Some(origin);
        run.client_tick = Some(1);
        let candidate = Candidate {
            actor: ActorSummary {
                id: 0,
                position: goal,
                kind: 0,
                dead: false,
                attackable: false,
            },
            preview: Some(vec![[155, 152, 0]]),
        };
        let mut stream = std::io::Cursor::new(Vec::new());
        let mut events = Vec::new();
        let result = run.navigate(
            &mut stream,
            origin,
            candidate,
            SECTOR_RADIUS,
            WalkMode::Route,
            &mut |line| {
                events.push(line.to_owned());
                Ok(())
            },
        );
        assert_eq!(result, Err(NavFailure::SectorEscaped));
        assert!(
            events
                .iter()
                .any(|line| line.contains("event=city_sector_edge ")),
            "{events:?}"
        );
        assert!(stream.into_inner().is_empty());
        assert_eq!(run.route_position, Some(origin));
    }

    #[test]
    #[ignore = "Нужна геодата Gludin"]
    fn gludin_089_seven_short_finishes_are_on_the_supported_side_of_the_boundary() {
        let mut run = super::super::super::tests::flat_navigation();
        let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        nav.city_sectors([-83556, 153938, -3178], super::super::GLUDIN)
            .unwrap();
        run.navigator = Some(nav);
        run.city = Some(Survey::new(super::super::GLUDIN, vec![]));
        run.client_tick = Some(1);
        for (primary, here, end) in [
            (
                [-83864, 154264, -3168],
                [-83556, 153938, -3178],
                [-83560, 153944, -3168],
            ),
            (
                [-83256, 154312, -3168],
                [-83270, 153937, -3178],
                [-83272, 153944, -3168],
            ),
            (
                [-83176, 154792, -3168],
                [-83159, 154577, -3178],
                [-83160, 154584, -3168],
            ),
            (
                [-83176, 154792, -3168],
                [-83385, 154578, -3178],
                [-83384, 154584, -3168],
            ),
            (
                [-80120, 154632, -3168],
                [-80308, 154578, -3178],
                [-80312, 154584, -3168],
            ),
            (
                [-85784, 150424, -3042],
                [-85685, 150097, -3063],
                [-85688, 150104, -3048],
            ),
            (
                [-85784, 150424, -3042],
                [-85479, 150097, -3082],
                [-85480, 150104, -3072],
            ),
        ] {
            run.route_position = Some(here);
            assert!(run.redundant_sector_step(here, end).unwrap(), "{here:?}");
            let nav = run.navigator.as_mut().unwrap();
            assert!(!nav.same_sector(primary, here), "{here:?}");
            assert!(nav.same_sector(primary, end), "{end:?}");
        }
    }

    #[test]
    fn direct_alternative_reopens_a_district_without_crediting_it() {
        let mut nav = super::super::super::tests::flat_navigation()
            .navigator
            .unwrap();
        let mut districts = Districts::default();
        nav.city_sectors(
            [600, 600, 0],
            super::super::CityBounds {
                center: [1000, 1000],
                radius: 896,
            },
        )
        .unwrap();
        let point = [600, 600, 0];
        let here = [600, 200, 0];
        let site = [448, 520, 0];
        nav.update_actors(std::iter::once([600, 496, 0]));
        let mut queue = vec![];
        assert!(!nav.can_walk(here, point).unwrap());
        districts
            .unresolved
            .insert(point, ([200, 600, 0], "unconfirmed_approach"));
        districts.trials.insert(point, vec![point, site]);
        districts
            .reconsider_visible(here, &mut queue, &mut nav, &mut |_| Ok(()))
            .unwrap();
        assert_eq!(queue, [point]);
        assert!(districts.direct_retries.contains(&point));
    }

    #[test]
    fn skip_requires_two_site_checks_and_never_credits_a_visit() {
        let mut districts = Districts::default();
        let point = [0; 3];
        let choices = [point, [110, 0, 0], [240, 0, 0]];
        assert_eq!(
            districts.site_failure(point, &choices, false),
            "unsafe_site"
        );
        assert_eq!(districts.site_failure(point, &[], true), "unsafe_site");
        let reason = districts.site_failure(point, &choices, true);
        assert_eq!(reason, "no_safe_site");
        districts.unresolved.insert(point, (point, reason));
        assert_eq!(districts.unavailable(), 1);
        assert_eq!(districts.report(&mut |_| Ok(())).unwrap(), 0);
        districts.reached(point);
        assert_eq!(districts.unavailable(), 0);
        districts.trials.insert(point, vec![point]);
        assert_eq!(districts.site_failure(point, &choices, true), "unsafe_site");
    }

    #[test]
    fn expired_doors_preserve_all_failures_until_access_changes() {
        let mut districts = Districts::default();
        let mut sectors = Vec::new();
        let far = [2000, 0, 0];
        let near = [832, 0, 0];
        let route = [3000, 0, 0];
        districts.trials.insert(far, vec![far]);
        for point in [near, far] {
            districts.unresolved.insert(point, ([0; 3], "unsafe_site"));
        }
        districts
            .unresolved
            .insert(route, ([0; 3], "unsafe_approach"));
        let mut cause = AreaRefresh::Idle;
        cause.request(Some(vec![([-4000; 3], [-4000; 3])]));
        cause.request(Some(vec![([0; 3], [0; 3])]));
        districts
            .reopen(&mut sectors, &cause, &mut |_| Ok(()))
            .unwrap();
        assert!(sectors.is_empty());
        assert_eq!(districts.unresolved.len(), 3);
        assert!(districts.tried(far).is_some());
        cause.request(None);
        cause.request(Some(vec![([0; 3], [0; 3])]));
        districts
            .reopen(&mut sectors, &cause, &mut |_| Ok(()))
            .unwrap();
        assert_eq!(sectors, [near, far, route]);
        assert!(districts.tried(far).is_none());
    }

    #[test]
    fn new_origin_reopens_a_failed_approach_once_without_credit() {
        let mut districts = Districts::default();
        let mut sectors = vec![];
        let point = [2000, 0, 0];
        districts
            .unresolved
            .insert(point, ([0; 3], "unsafe_approach"));
        for here in [[0, 0, 800], [-700, 0, 0], [639, 0, 0], [200, 650, 0]] {
            districts
                .reconsider(here, &mut sectors, &mut |_| Ok(()))
                .unwrap();
            assert!(sectors.is_empty());
        }
        districts
            .reconsider([640, 0, 0], &mut sectors, &mut |_| Ok(()))
            .unwrap();
        assert_eq!(sectors.pop(), Some(point));
        districts
            .unresolved
            .insert(point, ([640, 0, 0], "unsafe_approach"));
        districts
            .reconsider([1400, 0, 0], &mut sectors, &mut |_| Ok(()))
            .unwrap();
        assert!(sectors.is_empty());
        assert_eq!(districts.report(&mut |_| Ok(())).unwrap(), 1);
    }

    #[test]
    fn direct_path_from_the_side_reopens_an_unconfirmed_district_only_once() {
        let mut nav = super::super::super::tests::flat_navigation()
            .navigator
            .unwrap();
        let mut districts = Districts::default();
        let point = [600, 600, 0];
        let from = [200, 600, 0];
        let here = [600, 200, 0];
        let mut sectors = Vec::new();
        for _ in 0..2 {
            districts
                .unresolved
                .insert(point, (from, "unconfirmed_approach"));
            districts
                .reconsider_visible(from, &mut sectors, &mut nav, &mut |_| Ok(()))
                .unwrap();
            districts
                .reconsider_visible(here, &mut sectors, &mut nav, &mut |_| Ok(()))
                .unwrap();
        }
        assert_eq!(sectors, [point]);
    }

    #[test]
    fn passing_retires_deferred_districts_once_and_only_on_the_right_floor() {
        let mut nav = super::super::super::tests::flat_navigation()
            .navigator
            .unwrap();
        let mut survey = Survey::new(super::super::GLUDIN, vec![]);
        let mut record = |_: &str| Ok(());
        let first = [520, 520, 0];
        let second = [1160, 520, 0];
        survey
            .defer_district(first, first, "terrain_detour", &mut record)
            .unwrap();
        survey
            .cover_deferred([520, 520, 240], &mut nav, &mut record)
            .unwrap();
        assert_eq!(survey.postponed, [first]);
        survey.cover_deferred(first, &mut nav, &mut record).unwrap();
        assert!(survey.postponed.is_empty());
        survey.retrying_sectors = true;
        survey
            .defer_district(second, first, "no_route", &mut record)
            .unwrap();
        for _ in 0..2 {
            survey
                .cover_deferred(second, &mut nav, &mut record)
                .unwrap();
        }
        assert_eq!(survey.passing_sectors, 2);
        assert_eq!(survey.districts.report(&mut record).unwrap(), 0);
    }

    #[test]
    fn only_a_planning_preference_can_restore_the_original_route_once() {
        let primary = [-82000, 151000, -3120];
        for reason in ["steep_climb", "layer_detour", "escaped", "no_route"] {
            let mut survey = Survey::new(super::super::GLUDIN, vec![]);
            survey
                .retry_district(primary, primary, primary, reason, &mut |_| Ok(()))
                .unwrap();
            assert_eq!(
                survey.districts.take_deferred_route(primary),
                matches!(reason, "steep_climb" | "layer_detour")
            );
            assert!(!survey.districts.take_deferred_route(primary));
        }
    }

    #[test]
    fn failed_approaches_keep_one_district_until_reached() {
        let primary = [-82000, 151000, -3120];
        let mut survey = Survey::new(super::super::GLUDIN, vec![]);
        let mut record = |_: &str| Ok(());
        for attempt in 0..6 {
            if attempt == 3 {
                assert!(survey.sectors.is_empty());
                assert_eq!(survey.postponed, [primary]);
                survey.sectors.append(&mut survey.postponed);
                survey.retrying_sectors = true;
            }
            if attempt > 0 {
                assert_eq!(survey.sectors.pop(), Some(primary));
            }
            let point = [primary[0] + attempt * 96, primary[1], primary[2]];
            survey
                .retry_district(primary, point, primary, "no_route", &mut record)
                .unwrap();
        }
        assert!(survey.sectors.is_empty() && survey.postponed.is_empty());
        assert_eq!(survey.districts.tried(primary).unwrap().len(), 6);
        assert_eq!(survey.districts.report(&mut record).unwrap(), 1);
        survey
            .districts
            .reopen(&mut survey.sectors, &AreaRefresh::Full, &mut record)
            .unwrap();
        assert_eq!(survey.sectors.pop(), Some(primary));
        assert!(survey.districts.tried(primary).is_none());
        survey.districts.reached(primary);
        assert_eq!(survey.districts.report(&mut record).unwrap(), 0);
    }
}
