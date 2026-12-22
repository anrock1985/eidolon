//! Геометрия промежуточного поворота и калибровка одной сессии.
use super::{trail, MovementObservation, Navigator, Position, RouteLeg, LEG_TOLERANCE};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Precision {
    Free,
    Normal,
    Precise,
    Critical,
    Recovery,
}

// Наблюдения за всю сессию отделены от скользящего допуска управления.
#[derive(Default)]
pub(super) struct ArrivalStats(std::collections::BTreeMap<Precision, Distribution>);

#[derive(Default)]
struct Distribution {
    residual: [u32; 32],
    lateral: [u32; 32],
    overshot: u32,
    short: u32,
    corrected: u32,
    missing: u32,
    replans: u32,
    timeouts: u32,
}

fn percentile(bins: &[u32; 32], percent: u64) -> usize {
    let count = bins.iter().map(|&v| u64::from(v)).sum::<u64>();
    let rank = (count * percent).div_ceil(100);
    let mut total = 0;
    for (index, &value) in bins.iter().enumerate() {
        total += u64::from(value);
        if total >= rank {
            return index;
        }
    }
    31
}

impl ArrivalStats {
    pub(super) fn observe(
        &mut self,
        mode: Precision,
        origin: Position,
        observation: MovementObservation,
        position: Option<Position>,
        action: &str,
    ) {
        let data = self.0.entry(mode).or_default();
        data.timeouts += u32::from(action == "timeout");
        data.replans += u32::from(action == "replan");
        data.corrected += u32::from(observation.actual.is_some());
        let (Some(end), Some(point)) = (observation.destination, position) else {
            data.missing += 1;
            return;
        };
        let (along, across) = Arrival::offsets(origin, end, point);
        data.overshot += u32::from(along < 0.);
        data.short += u32::from(along > 0.);
        let xy = (trail::xy(point, end) as f64).sqrt();
        data.residual[xy.ceil().min(31.) as usize] += 1;
        data.lateral[across.abs().ceil().min(31.) as usize] += 1;
    }

    pub(super) fn log(
        &self,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        for (mode, data) in &self.0 {
            let measured = data.residual.iter().sum::<u32>();
            record(&format!(
                "event=route_arrival_stats mode={mode:?} measured={measured} missing={} corrected={} replans={} timeouts={} overshot={} short={} xy_p50={} xy_p95={} lateral_p95={} cap=31",
                data.missing, data.corrected, data.replans, data.timeouts, data.overshot, data.short,
                percentile(&data.residual,50), percentile(&data.residual,95), percentile(&data.lateral,95)
            ))?;
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Calibration {
    matches: u8,
    residuals: [u8; 32],
    count: usize,
    cursor: usize,
}

fn centered(point: Position) -> bool {
    point[0].rem_euclid(16) == 8 && point[1].rem_euclid(16) == 8
}

impl Calibration {
    pub(super) fn ready(&self) -> bool {
        self.matches >= 4
    }

    // Уже центрированная команда ничего не доказывает. Смена клетки
    // может означать остановку перед препятствием, её не используем как пример.
    pub(super) fn observe(&mut self, sent: Position, server: Position) {
        if !centered(server) {
            *self = Self::default();
        } else if !centered(sent)
            && sent[0].div_euclid(16) == server[0].div_euclid(16)
            && sent[1].div_euclid(16) == server[1].div_euclid(16)
            && sent[2].abs_diff(server[2]) <= 32
        {
            self.matches = self.matches.saturating_add(1);
        }
    }

    pub(super) fn record_residual(&mut self, actual: Position, server: Position) {
        let squared = trail::xy(actual, server);
        if squared <= 12 * 12 && actual[2].abs_diff(server[2]) <= 16 {
            self.residuals[self.cursor] = (squared as f64).sqrt().ceil() as u8;
            self.cursor = (self.cursor + 1) % self.residuals.len();
            self.count = (self.count + 1).min(self.residuals.len());
        }
    }

    // Остаток влияет только на запас при выборе точности. Он не меняет
    // допуск для диалога, высоты, прохода через дверь или возврата.
    fn margin(&self) -> u8 {
        if self.count < 8 {
            return 8;
        }
        let mut values = self.residuals;
        values[..self.count].sort_unstable();
        values[(9 * self.count).div_ceil(10) - 1].clamp(4, 12)
    }
}

pub(super) struct Arrival {
    pub(super) precision: Precision,
    pub(super) clearance: u8,
    pub(super) margin: u8,
    pub(super) predicted: Option<Position>,
}

impl Arrival {
    pub(super) fn plan(
        nav: Option<&mut Navigator>,
        leg: RouteLeg,
        calibration: &Calibration,
        recovery: bool,
        special: bool,
    ) -> Result<Self, String> {
        let mut plan = Self {
            precision: if recovery {
                Precision::Recovery
            } else {
                Precision::Critical
            },
            clearance: 0,
            margin: calibration.margin(),
            predicted: None,
        };
        let Some(nav) = nav else { return Ok(plan) };
        let Some(next) = leg.next else {
            return Ok(plan);
        };
        if recovery
            || special
            || nav.precise()
            || nav.corridor_point(leg.waypoint)
            || nav.passage_to(next).is_some()
            || nav.passage_to(leg.waypoint).is_some()
        {
            return Ok(plan);
        }
        plan.clearance = nav.arrival_clearance(leg.waypoint)?;
        let level = leg.waypoint[2].abs_diff(next[2]) <= 16
            && leg.origin[2].abs_diff(leg.waypoint[2]) <= 16;
        plan.precision = match plan.clearance.count_ones() {
            4 if level && plan.margin <= 8 => Precision::Free,
            4 => Precision::Normal,
            3 if level && plan.margin <= 8 => Precision::Normal,
            _ => Precision::Precise,
        };
        Ok(plan)
    }

    pub(super) fn reserve(&self, requested: u32) -> u32 {
        match self.precision {
            Precision::Free => requested,
            Precision::Normal => requested.min(64),
            _ => 0,
        }
    }

    pub(super) fn turn_limit(&self, requested: u32) -> u32 {
        match self.precision {
            Precision::Free => requested,
            Precision::Normal => requested.min(96),
            Precision::Precise => LEG_TOLERANCE,
            Precision::Critical | Precision::Recovery => requested,
        }
    }

    pub(super) fn normalize(
        &mut self,
        nav: &mut Navigator,
        leg: &mut RouteLeg,
        calibrated: bool,
        target: Option<Position>,
    ) -> Result<(), String> {
        let Some(next) = leg.next else { return Ok(()) };
        if !matches!(self.precision, Precision::Free | Precision::Normal) {
            return Ok(());
        }
        self.predicted = nav.floor_center(leg.waypoint)?;
        let Some(center) = self.predicted else {
            return Ok(());
        };
        if calibrated
            && !centered(leg.waypoint)
            && center[2].abs_diff(leg.waypoint[2]) <= 16
            && trail::xy(leg.origin, center) >= 32 * 32
            && trail::xy(center, next) >= 48 * 48
            && nav.safe_center(leg.origin, center, next, target)?
        {
            leg.waypoint = center;
        }
        Ok(())
    }

    // Знак продольного остатка отличает недоход от прохода за назначение.
    pub(super) fn offsets(origin: Position, end: Position, actual: Position) -> (f64, f64) {
        let dx = f64::from(end[0]) - f64::from(origin[0]);
        let dy = f64::from(end[1]) - f64::from(origin[1]);
        let x = f64::from(end[0]) - f64::from(actual[0]);
        let y = f64::from(end[1]) - f64::from(actual[1]);
        let length = dx.hypot(dy).max(1.0);
        ((x * dx + y * dy) / length, (x * dy - y * dx) / length)
    }

    // Короткий шаг восстановления может закончиться за центром клетки.
    // Проходимость остатка проверяет evaluate_position из фактической позиции.
    pub(super) fn floor_endpoint(
        nav: &mut Navigator,
        leg: &RouteLeg,
        observation: &MovementObservation,
    ) -> Result<bool, String> {
        let (Some(client), Some(end), None) = (
            observation.client,
            observation.destination,
            observation.actual,
        ) else {
            return Ok(false);
        };
        let (Some(sent), Some((tick, actual))) = (client.observed_tick, client.report) else {
            return Ok(false);
        };
        let (along, across) = Self::offsets(leg.origin, end, actual);
        Ok(leg.next.is_none()
            && tick > sent
            && client.origin == leg.origin
            && client.destination == leg.waypoint
            && along >= -8.0
            && across.abs() <= 8.0
            && trail::xy(actual, end) <= 12 * 12
            && trail::xy(actual, leg.waypoint) <= 16 * 16
            && trail::xy(end, leg.waypoint) <= 16 * 16
            && actual[2].abs_diff(end[2]) <= 16
            && actual[2].abs_diff(leg.waypoint[2]) <= 16
            && end[2].abs_diff(leg.waypoint[2]) <= 32
            && trail::advanced(leg.origin, actual, leg.waypoint)
            && nav.same_cell(end, leg.waypoint)?
            && nav.same_cell(actual, leg.waypoint)?)
    }

    // Разрешаем пересмотр поворота рядом с назначением сервера, даже
    // когда высота увеличивает трёхмерную дистанцию до исходной точки.
    // Команда и назначение сами по себе не подтверждают продвижение.
    pub(super) fn allows_turn(
        &self,
        nav: &mut Navigator,
        leg: &RouteLeg,
        observation: &MovementObservation,
    ) -> Result<bool, String> {
        let (Some(next), Some(client), Some(end), None) = (
            leg.next,
            observation.client,
            observation.destination,
            observation.actual,
        ) else {
            return Ok(false);
        };
        let (Some(sent), Some((tick, actual))) = (client.observed_tick, client.report) else {
            return Ok(false);
        };
        if !matches!(self.precision, Precision::Free | Precision::Normal)
            || tick <= sent
            || client.destination != leg.waypoint
            || client.origin != leg.origin
            || actual == leg.origin
            || trail::xy(actual, end) > 12 * 12
            || actual[2].abs_diff(end[2]) > 16
            || actual[2].abs_diff(leg.waypoint[2]) > 24
            || trail::xy(actual, leg.waypoint) > 24 * 24
            || !trail::advanced(leg.origin, actual, leg.waypoint)
            || !nav.same_cell(end, leg.waypoint)?
            || !nav.within_corridor(leg.origin, leg.waypoint, actual)?
        {
            return Ok(false);
        }
        nav.can_merge(actual, next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ig_api::live_actions::{tests::flat_navigation, WalkMode};

    fn leg() -> RouteLeg {
        RouteLeg {
            origin: [152, 152, 0],
            waypoint: [355, 151, 0],
            next: Some([600, 152, 0]),
            source: WalkMode::Route,
        }
    }

    #[test]
    fn arrival_stats_keep_failed_legs_separate_from_calibration() {
        let route = leg();
        let mut sample = MovementObservation::for_leg(1, 2, &route);
        let mut stats = ArrivalStats::default();
        stats.observe(Precision::Recovery, route.origin, sample, None, "timeout");
        sample.destination = Some([184, 152, 0]);
        stats.observe(
            Precision::Recovery,
            route.origin,
            sample,
            Some([188, 155, 0]),
            "arrived",
        );
        stats.observe(
            Precision::Recovery,
            route.origin,
            sample,
            Some(route.origin),
            "replan",
        );
        stats.observe(
            Precision::Free,
            route.origin,
            sample,
            Some([184, 152, 0]),
            "turn",
        );
        let mut lines = Vec::new();
        stats
            .log(&mut |line| {
                lines.push(line.to_owned());
                Ok(())
            })
            .unwrap();
        assert_eq!(lines.len(), 2);
        assert!(lines[1].contains("mode=Recovery measured=2 missing=1 corrected=0 replans=1 timeouts=1 overshot=1 short=1 xy_p50=5 xy_p95=31 lateral_p95=3"));
    }

    #[test]
    fn floor_endpoint_requires_fresh_progress_on_the_requested_layer() {
        let mut nav = flat_navigation().navigator.unwrap();
        let route = RouteLeg {
            waypoint: [152, 184, 0],
            next: None,
            ..leg()
        };
        let mut sample = MovementObservation::for_leg(1, 2, &route);
        sample.destination = Some(route.waypoint);
        sample.client.as_mut().unwrap().observed_tick = Some(100);
        for (tick, point) in [
            (100, [158, 188, -12]),
            (101, [160, 188, 0]),
            (102, [158, 188, 17]),
            (103, [152, 193, 0]),
        ] {
            sample.client.as_mut().unwrap().report = Some((tick, point));
            assert!(!Arrival::floor_endpoint(&mut nav, &route, &sample).unwrap());
        }
        sample.client.as_mut().unwrap().report = Some((104, [158, 188, -12]));
        assert!(Arrival::floor_endpoint(&mut nav, &route, &sample).unwrap());
        sample.actual = Some(("PositionValidated", route.origin));
        assert!(!Arrival::floor_endpoint(&mut nav, &route, &sample).unwrap());
    }

    #[test]
    fn calibration_needs_independent_evidence_and_resets_on_conflict() {
        let mut profile = Calibration::default();
        for _ in 0..8 {
            profile.observe([-80808, 150712, -3040], [-80808, 150712, -3040]);
            profile.observe([-80803, 150705, -3032], [-80824, 150712, -3040]);
        }
        assert!(!profile.ready());
        for _ in 0..4 {
            profile.observe([-80803, 150705, -3032], [-80808, 150712, -3040]);
        }
        assert!(profile.ready());
        for _ in 0..8 {
            profile.record_residual([11, 0, 0], [0, 0, 0]);
        }
        assert_eq!(profile.margin(), 11);
        for _ in 0..32 {
            profile.record_residual([3, 4, 0], [0, 0, 0]);
        }
        assert_eq!(profile.margin(), 5);
        profile.observe([152, 152, 0], [153, 152, 0]);
        assert!(!profile.ready());
        assert_eq!(profile.margin(), 8);
    }

    #[test]
    fn normalize_only_a_clear_intermediate_command() {
        let mut nav = flat_navigation().navigator.unwrap();
        let mut route = leg();
        let profile = Calibration::default();
        let mut arrival = Arrival::plan(Some(&mut nav), route, &profile, false, false).unwrap();
        assert_eq!(arrival.precision, Precision::Free);
        assert_eq!(arrival.clearance, 15);
        arrival
            .normalize(&mut nav, &mut route, false, None)
            .unwrap();
        assert_eq!(route.waypoint, leg().waypoint);
        assert_eq!(arrival.predicted, Some([360, 152, 0]));
        arrival
            .normalize(&mut nav, &mut route, true, Some([260, 152, 0]))
            .unwrap();
        assert_eq!(route.waypoint, leg().waypoint);
        arrival.normalize(&mut nav, &mut route, true, None).unwrap();
        assert_eq!(route.waypoint, [360, 152, 0]);
        for (mut path, recovery, special) in [
            (
                RouteLeg {
                    next: None,
                    ..leg()
                },
                false,
                false,
            ),
            (leg(), true, false),
            (leg(), false, true),
        ] {
            let mut plan =
                Arrival::plan(Some(&mut nav), path, &profile, recovery, special).unwrap();
            assert_eq!(plan.reserve(96), 0);
            plan.normalize(&mut nav, &mut path, true, None).unwrap();
            assert_eq!(path.waypoint, leg().waypoint);
        }
    }

    #[test]
    fn actual_exit_must_still_be_clear_after_planning() {
        let mut nav = flat_navigation().navigator.unwrap();
        let route = leg();
        let plan =
            Arrival::plan(Some(&mut nav), route, &Calibration::default(), false, false).unwrap();
        let mut sample = MovementObservation::for_leg(1, 2, &route);
        sample.destination = Some([360, 152, 0]);
        sample.client.as_mut().unwrap().observed_tick = Some(100);
        for (tick, point) in [
            (100, [354, 158, 0]),
            (101, [354, 158, 319]),
            (102, [152, 152, 0]),
        ] {
            sample.client.as_mut().unwrap().report = Some((tick, point));
            assert!(!plan.allows_turn(&mut nav, &route, &sample).unwrap());
        }
        sample.client.as_mut().unwrap().report = Some((103, [354, 158, 0]));
        assert!(!sample.near_endpoint());
        assert!(plan.allows_turn(&mut nav, &route, &sample).unwrap());
        sample.actual = Some(("PositionValidated", [100, 100, 0]));
        assert!(!plan.allows_turn(&mut nav, &route, &sample).unwrap());
        sample.actual = None;
        nav.update_actors([[472, 152, 0]].into_iter());
        assert!(!plan.allows_turn(&mut nav, &route, &sample).unwrap());
    }

    #[test]
    fn calibration_reduces_lookahead_without_expanding_tolerance() {
        let mut nav = flat_navigation().navigator.unwrap();
        let mut profile = Calibration::default();
        for _ in 0..8 {
            profile.record_residual([10, 0, 0], [0, 0, 0]);
        }
        let plan = Arrival::plan(Some(&mut nav), leg(), &profile, false, false).unwrap();
        assert_eq!(plan.precision, Precision::Normal);
        assert_eq!(plan.reserve(160), 64);
        assert_eq!(plan.turn_limit(224), 96);
        assert_eq!(
            Arrival::offsets([0, 0, 0], [10, 0, 0], [12, 3, 0]),
            (-2.0, 3.0)
        );
    }
}
