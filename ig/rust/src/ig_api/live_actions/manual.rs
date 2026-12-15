//! Пауза между завершёнными запросами IG. Ответ на уже отправленную команду
//! дочитываем полностью, даже если игрок перехватил управление.
use super::*;

pub(super) const PAUSED: &str = "manual_override";
const QUIET: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(super) struct ManualOverride {
    started: Option<Instant>,
    last: Option<(Instant, u64)>,
    polling: bool,
    events: Vec<String>,
}

impl ManualOverride {
    pub(super) fn active(&self) -> bool {
        self.started.is_some()
    }

    pub(super) fn interrupted(&self) -> bool {
        self.active() && !self.polling
    }

    pub(super) fn observe(
        &mut self,
        tick: u64,
        origin: Position,
        destination: Position,
        now: Instant,
    ) {
        let phase = if self.active() { "extended" } else { "started" };
        self.started.get_or_insert(now);
        self.last = Some((now, tick));
        self.events.push(format!("event=manual_override_{phase} tick={tick} origin={origin:?} destination={destination:?} wait_ms=30000"));
    }

    fn ready(&self, now: Instant, report: Option<u64>) -> bool {
        self.last.is_some_and(|(last, tick)| {
            now.saturating_duration_since(last) >= QUIET && report.is_some_and(|value| value > tick)
        })
    }
}

impl ActionRun {
    pub(super) fn with_override<S: Read + Write, L: FnMut(&str) -> Result<(), String>, T>(
        &mut self,
        stream: &mut S,
        record: &mut L,
        mut action: impl FnMut(&mut Self, &mut S, &mut L) -> Result<T, String>,
    ) -> Result<T, String> {
        loop {
            match action(self, stream, record) {
                Err(error) if error == PAUSED => self.wait_for_player(stream, record)?,
                result => return result,
            }
        }
    }

    pub(super) fn wait_for_player(
        &mut self,
        stream: &mut (impl Read + Write),
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut count = 0;
        self.steering.manual.polling = true;
        self.steering.trail.disconnect();
        self.steering.recovery.reset();
        self.steering.local_motion = Default::default();
        self.steering.travel = None;
        self.interaction_target = None;
        if let Some(city) = &mut self.city {
            city.reset_escape();
            city.after_transfer();
        }
        if let Some(nav) = &mut self.navigator {
            nav.clear_dialog_goal();
            nav.reset_obstacles();
        }
        let mut previous = self.steering.manual.started.unwrap();
        loop {
            for event in self.steering.manual.events.drain(..) {
                count += 1;
                record(&event)?;
                println!("Ручное управление. Пауза на 30 секунд с последней команды.");
            }
            let now = Instant::now();
            if let Some(city) = &mut self.city {
                city.extend_pause(now.duration_since(previous));
            }
            previous = now;
            self.deadline = now + ACTION_TIMEOUT;
            let world = match self.snapshot(stream, &mut Evidence::Idle) {
                Ok(world) => world,
                Err(error) => {
                    self.steering.manual.polling = false;
                    return Err(error);
                }
            };
            if self.steering.manual.ready(Instant::now(), self.client_tick) {
                let elapsed = self.steering.manual.started.unwrap().elapsed();
                self.steering.manual = Default::default();
                self.update_actors(&world, 0);
                record(&format!(
                    "event=manual_override_finished commands={count} elapsed_ms={} position={:?}",
                    elapsed.as_millis(),
                    world.own.position
                ))?;
                println!("Ручное управление завершено. Продолжаю с текущей позиции.");
                return Ok(());
            }
            thread::sleep(POLL_INTERVAL);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_own_native_move_preempts_an_idle_snapshot() {
        let mut run = super::super::tests::flat_navigation();
        for (actor, synthetic, paused) in [(2u32, 0, false), (1, 1, false), (1, 0, true)] {
            let mut data = 1u32.to_le_bytes().to_vec();
            data.extend(2u32.to_le_bytes());
            data.extend(9u16.to_le_bytes());
            data.extend(1u32.to_le_bytes());
            data.extend(actor.to_le_bytes());
            data.extend(10u64.to_le_bytes());
            data.push(synthetic);
            data.extend([0; 24]);
            run.observe(&data, &mut Evidence::Idle).unwrap();
            assert_eq!(run.steering.manual.interrupted(), paused);
        }
        assert_eq!(run.next_seq(), Err(PAUSED.into()));
    }

    #[test]
    fn slope_return_uses_client_height_only_near_a_known_mark() {
        let leg = RouteLeg {
            origin: [-78215, 151825, -2949],
            waypoint: [-78218, 151949, -3010],
            next: None,
            source: WalkMode::Route,
        };
        let mut obs = MovementObservation::for_leg(1, 7567, &leg);
        obs.destination = Some([-78216, 151944, -3040]);
        let client = obs.client.as_mut().unwrap();
        client.observed_tick = Some(1);
        client.report = Some((2, [-78215, 151937, -3006]));
        assert!(!obs.near_endpoint());
        obs.returning = true;
        assert!(obs.near_endpoint());
        obs.client.as_mut().unwrap().report = Some((2, [-78215, 151937, -2990]));
        assert!(!obs.near_endpoint());
    }
    #[test]
    fn each_manual_command_requires_new_quiet_period_and_position() {
        let mut state = ManualOverride::default();
        let now = Instant::now();
        state.observe(1, [0; 3], [1; 3], now);
        state.observe(2, [1; 3], [2; 3], now + Duration::from_secs(20));
        assert!(state.interrupted());
        assert!(!state.ready(now + QUIET, Some(3)));
        assert!(!state.ready(now + Duration::from_secs(50), Some(2)));
        assert!(state.ready(now + Duration::from_secs(50), Some(3)));
    }
}
