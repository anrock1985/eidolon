#[cfg(test)]
use super::live_state::world_snapshot;
use super::live_state::{
    decode_world, read_actor, request_with_events, ActorSummary, WorldSnapshot,
};
use super::protocol::{put_string, take, take_string, Session, INVALID_FRAME};
use crate::navigation::{ApproachSides, Navigator, Passage, Route};
use crate::world::{distance_squared, Position};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

mod arrival;
pub(super) mod city;
mod door_sync;
mod interaction;
mod manual;
mod movement;
#[cfg(test)]
mod navigation_replay;
mod npc;
mod player;
mod recovery;
mod replan;
mod traffic;
mod trail;

use recovery::NavFailure;
use replan::{ReplanBudget, ReplanReason, MAX_REPLANS};

const DOOR_BLOCKED: &str = "ERR-IG-035: дверь перекрыла доступ к NPC";
const LEG_BLOCKED: &str = "ERR-IG-035: закрытая дверь на отрезке";

pub(super) const ACTION_TIMEOUT: Duration = Duration::from_secs(15);
#[cfg(windows)]
pub(super) const CLIENT_MOVEMENT_CAPABILITY: u32 = 0x0200;
const CHAT_TIMEOUT: Duration = Duration::from_secs(5);
/// До Martin по прямой 962 единицы, но по карте путь занимает почти 4000.
/// Общий запас на длинный обход не продлевает ожидание первого наблюдения.
pub(super) const NAVIGATION_TIMEOUT: Duration = Duration::from_secs(60);
/// Отрезок считается пройденным, когда клиент подошёл к точке настолько.
const LEG_TOLERANCE: u32 = 24;
const RECOVERY_RADIUS: u32 = 12;
const MAX_TURN_DISTANCE: u32 = 224;
const LEG_TOLERANCE_SQUARED: u128 = (LEG_TOLERANCE as u128) * (LEG_TOLERANCE as u128);
/// Застревание подтверждают только новые наблюдения без приближения к точке.
const LEG_STALL: Duration = Duration::from_millis(1500);
const MAX_REPORT_PAUSE: Duration = Duration::from_secs(5);
const NPC_NEIGHBORHOOD: u128 = 256 * 256;
const LEG_START_TIMEOUT: Duration = Duration::from_secs(5);
// В 0.2.45 после подтверждённой отправки первый отчёт пришёл через 32 секунды.
const FIRST_REPORT_TIMEOUT: Duration = Duration::from_secs(45);
const ROUTE_TARGETS: usize = 3;
const CHAT_TEXT: &str = "Eidolon: route check complete.";
const DIRECT_DISTANCE: u128 = 600;
const MAPPED_DISTANCE: u128 = 1_200;
const POLL_INTERVAL: Duration = Duration::from_millis(250);
const TIMEOUT: &str = "ERR-IG-025: истёк локальный срок действия до следующего запроса IG";

pub(super) fn approach_nearest(
    stream: &mut (impl Read + Write),
    session: &Session,
    initial: WorldSnapshot,
    radius: u32,
    release: Option<PathBuf>,
    mut record: impl FnMut(&str) -> Result<(), String>,
) -> Result<(), String> {
    let mut run = ActionRun::new(session, initial, release, &mut record)?;
    run.with_override(stream, &mut record, |run, io, log| {
        run.approach(io, radius, None, log)
    })
    .map(|_| ())
}

pub(super) const DIALOG_WAIT: Duration = Duration::from_secs(2);

pub(super) fn visit_npc(
    stream: &mut (impl Read + Write),
    session: &Session,
    initial: WorldSnapshot,
    radius: u32,
    release: Option<PathBuf>,
    mut record: impl FnMut(&str) -> Result<(), String>,
) -> Result<&'static str, String> {
    let release = release.ok_or("ERR-IG-034: не задан каталог для поиска геодаты")?;
    let mut run = ActionRun::new(session, initial, Some(release), &mut record)?;
    let (id, opened) = run.with_override(stream, &mut record, |run, io, log| {
        let id = run.approach(io, radius, None, &mut *log)?;
        let opened =
            run.interaction_target == Some(id) || run.try_dialog(io, id, radius, None, log)?;
        Ok((id, opened))
    })?;
    let result = if opened {
        "dialog_opened"
    } else {
        "close_enough"
    };
    record(&format!(
        "event=npc_visit_completed target_id={id} result={result}"
    ))?;
    run.steering.log_latency(&mut record)?;
    Ok(if opened {
        "approach=confirmed npc_result=dialog_opened"
    } else {
        "approach=confirmed npc_result=close_enough"
    })
}

pub(super) fn route_then_chat(
    stream: &mut (impl Read + Write),
    session: &Session,
    initial: WorldSnapshot,
    radius: u32,
    settle: Duration,
    release: Option<PathBuf>,
    mut record: impl FnMut(&str) -> Result<(), String>,
) -> Result<(), String> {
    let mut run = ActionRun::new(session, initial, release, &mut record)?;
    let mut visited = Vec::new();
    for step in 1..=ROUTE_TARGETS {
        record(&format!(
            "event=route_step_started step={step} total={ROUTE_TARGETS}"
        ))?;
        let target = run.with_override(stream, &mut record, |run, io, log| {
            run.approach(io, radius, Some(&visited), log)
        })?;
        visited.push(target);
        let result = if run.interaction_target == Some(target) {
            " result=dialog_opened"
        } else {
            ""
        };
        record(&format!(
            "event=route_step_confirmed step={step} target_id={target} radius={radius}{result}"
        ))?;
        // Пауза у цели нужна, чтобы наблюдать персонажа на месте и не
        // переходить к следующему отрезку в момент прибытия.
        record(&format!(
            "event=route_step_hold step={step} target_id={target} pause_ms={}",
            settle.as_millis()
        ))?;
        if !settle.is_zero() {
            thread::sleep(settle);
        }
    }
    run.steering.log_latency(&mut record)?;
    run.say_in_general_chat(stream, record)
}

#[cfg(any(test, windows))]
pub(super) fn visit_timeout() -> Duration {
    (ACTION_TIMEOUT + NAVIGATION_TIMEOUT + DIALOG_WAIT + POLL_INTERVAL * 2) * 2
}

#[cfg(any(test, windows))]
pub(super) fn route_timeout(settle: Duration) -> Duration {
    (visit_timeout() + settle) * ROUTE_TARGETS as u32 + CHAT_TIMEOUT
}

fn load_navigation(
    release: &Path,
    position: Position,
    record: &mut impl FnMut(&str) -> Result<(), String>,
) -> Result<Navigator, String> {
    if let Some((path, db)) =
        crate::geodata::database(release).map_err(|e| format!("ERR-IG-034: {e}"))?
    {
        record(&format!(
            "event=geodata_probe database={path:?} position={position:?}"
        ))?;
        let mut navigator = Navigator::from_database(&path, db);
        if !navigator.covers(position)? {
            return Err(format!(
                "ERR-IG-034: база {} не покрывает {position:?}",
                path.display()
            ));
        }
        record(&format!("event=geodata_database_loaded database={path:?}"))?;
        record(&format!("event=geodata_ready database={path:?}"))?;
        return Ok(navigator);
    }
    // Наборы разных версий клиента не смешиваем. Повреждение файла не скрываем.
    for root in std::iter::once(release).chain(release.parent()) {
        let directory = root.join("geodata");
        record(&format!(
            "event=geodata_probe directory={directory:?} position={position:?}"
        ))?;
        let mut navigator = Navigator::new(directory);
        if navigator.covers(position)? {
            record(&format!(
                "event=geodata_ready directory={:?}",
                navigator.directory()
            ))?;
            return Ok(navigator);
        }
    }
    Err(format!(
        "ERR-IG-034: нет геодаты XX_YY.l2j для {position:?} в geodata рядом с программой или уровнем выше ({})",
        release.display()
    ))
}

fn check_distance(squared: u128, limit: u128) -> Result<(), String> {
    if squared > limit.pow(2) {
        return Err(format!(
            "ERR-IG-025: цель дальше {limit} единиц, новое движение не запрашивалось"
        ));
    }
    Ok(())
}

/// Предел времени отрезка с запасом относительно скорости персонажа.
fn leg_timeout(origin: Position, waypoint: Position) -> Duration {
    let distance = (distance_squared(origin, waypoint) as f64).sqrt() as u64;
    (Duration::from_secs(6) + Duration::from_millis(distance.saturating_mul(10)))
        .min(Duration::from_secs(20))
}

fn current_target(snapshot: &WorldSnapshot, id: u32) -> Result<ActorSummary, String> {
    snapshot
        .actors
        .iter()
        .copied()
        .find(|actor| actor.id == id && !actor.dead && matches!(actor.kind, 1 | 2))
        .ok_or_else(|| "ERR-IG-022: цель больше не видна или недоступна".into())
}

enum Evidence {
    Idle,
    Dialog {
        target: u32,
        before: u32,
        release_previous: bool,
        opened: Option<u32>,
        approach: Option<u32>,
        linked: Option<(u32, u32)>,
    },
    Selection {
        target: u32,
        before: u32,
        approach: Option<u32>,
        dialog: Option<u32>,
        linked: Option<(u32, u32)>,
    },
    Movement(MovementObservation),
    Chat {
        confirmed: bool,
    },
}

impl Evidence {
    // Чужой идентификатор страницы допустим только после собственной команды,
    // подхода к нужному объекту и подтверждения выделения свежим снимком.
    fn confirmed_dialog(&self, world: &WorldSnapshot) -> Option<(u32, &'static str)> {
        let (target, exact, linked) = match *self {
            Self::Dialog {
                target,
                opened,
                linked,
                ..
            } => (target, opened, linked),
            Self::Selection {
                target,
                dialog,
                linked,
                ..
            } => (target, dialog, linked),
            _ => return None,
        };
        if world.target_id != 0 && world.target_id != target {
            return None;
        }
        if let Some(revision) = exact.filter(|&rev| rev <= world.revision) {
            return Some((revision, "object_id"));
        }
        linked
            .filter(|&(rev, id)| {
                rev <= world.revision
                    && world.target_id == target
                    && id != world.own.id
                    && !world.actors.iter().any(|actor| actor.id == id)
            })
            .map(|(rev, _)| (rev, "approach_and_selection"))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WalkMode {
    Single,
    Route,
}

const CLIENT_REPORT: &str = "ClientPositionReported";

// Содержимое диалога не сохраняем. У raw длина занимает четыре байта.
fn skip_dialog_text(payload: &mut &[u8]) -> Result<(), String> {
    let length = u32::from_le_bytes(take(payload)?) as usize;
    let (text, rest) = payload.split_at_checked(length).ok_or(INVALID_FRAME)?;
    std::str::from_utf8(text).map_err(|_| INVALID_FRAME)?;
    *payload = rest;
    Ok(())
}

struct Candidate {
    actor: ActorSummary,
    preview: Option<Vec<Position>>,
}

pub(super) fn obstacles(
    world: &WorldSnapshot,
    target_id: u32,
) -> impl Iterator<Item = Position> + '_ {
    world
        .actors
        .iter()
        .chain(world.excluded.iter().flatten().map(|(actor, _)| actor))
        .filter(move |actor| actor.id != 0 && actor.id != world.own.id && actor.id != target_id)
        .filter(|actor| !actor.dead && matches!(actor.kind, 1 | 2))
        .map(|actor| actor.position)
}

impl Candidate {
    fn check_preview_doors(&mut self, nav: Option<&Navigator>, position: Position) {
        if let (Some(nav), Some(points)) = (nav, &self.preview) {
            if nav.blocking_door(position, points).is_some() {
                self.preview = None;
            }
        }
    }

    fn confirm(&mut self, before: &WorldSnapshot, after: &WorldSnapshot) -> Result<(), String> {
        let current = current_target(after, self.actor.id)?;
        // Сам выбор меняет ревизию. Сверяем входы расчёта, а не номер снимка.
        if before.own.position != after.own.position
            || self.actor.position != current.position
            || !obstacles(before, current.id).eq(obstacles(after, current.id))
        {
            self.preview = None;
        }
        self.actor = current;
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct RouteLeg {
    origin: Position,
    waypoint: Position,
    next: Option<Position>,
    source: WalkMode,
}

struct LegSample {
    position: Position,
    source: &'static str,
    near_endpoint: bool,
    stalled: bool,
    turn_distance: u32,
}

impl RouteLeg {
    fn alignment(&self) -> Option<f64> {
        let next = self.next?;
        let dx = f64::from(self.waypoint[0]) - f64::from(self.origin[0]);
        let dy = f64::from(self.waypoint[1]) - f64::from(self.origin[1]);
        let nx = f64::from(next[0]) - f64::from(self.waypoint[0]);
        let ny = f64::from(next[1]) - f64::from(self.waypoint[1]);
        let lengths = dx.hypot(dy) * nx.hypot(ny);
        (lengths > 0.0).then(|| ((dx * nx + dy * ny) / lengths).clamp(-1.0, 1.0))
    }

    // На прямой можно использовать предыдущий отчёт клиента (около 1,2 с
    // между отчётами у Pawn). На крутом повороте оставляем меньше времени.
    fn turn_distance(&self, speed: f64) -> u32 {
        let Some(cosine) = self.alignment() else {
            return LEG_TOLERANCE;
        };
        let alignment = cosine.max(0.0);
        // На открытом прямом угле закладываем почти полный интервал отчётов.
        // Для разворота сохраняем короткое окно. Геометрию проверяет can_merge.
        let lead = speed
            * if cosine < 0.0 {
                0.5
            } else {
                0.85 + 0.65 * alignment
            };
        (lead as u32).clamp(LEG_TOLERANCE, MAX_TURN_DISTANCE)
    }
}

#[derive(Default)]
struct CorrectionHistory {
    check_height: bool,
    previous: Option<(Position, Position)>,
    last_destination: Option<(Position, Position)>,
    repeated: bool,
    recovered: bool,
}

impl CorrectionHistory {
    // Сравниваем места остановки клиента на разных попытках одного обхода.
    fn observe(&mut self, requested: Position, destination: Option<Position>) {
        self.last_destination = self.previous;
        self.refine(requested, destination);
    }

    fn refine(&mut self, requested: Position, destination: Option<Position>) {
        let clipped = destination.filter(|&point| {
            distance_squared(point, requested) >= 32 * 32 && point[2].abs_diff(requested[2]) <= 48
        });
        self.repeated = self
            .last_destination
            .zip(clipped)
            .is_some_and(|((old, end), point)| {
                old != requested && distance_squared(end, point) <= 8 * 8
            });
        self.previous = destination.map(|point| (requested, point));
    }

    fn obstacle(
        &self,
        client: ClientMovement,
        previous: Option<(u64, Position)>,
        destination: Option<Position>,
    ) -> Option<Position> {
        let (requested, end) = self.previous?;
        let (tick, point) = client.report?;
        let (old_tick, old) = previous?;
        let sent = client.observed_tick?;
        if requested != client.destination
            || destination != Some(end)
            || old_tick <= sent
            || tick <= old_tick
            || distance_squared(old, point) > 8 * 8
            || distance_squared(old, end) > 40 * 40
            || requested[2].abs_diff(end[2]) > 48
            || distance_squared(requested, end) < 32 * 32
            || distance_squared(point, end) > 40 * 40
            || distance_squared(point, requested) <= 32 * 32
        {
            return None;
        }
        // При повторном срезе пути достаточно двух раздельных отчётов
        // после окна старта. При одиночной коррекции ждём обычный срок простоя.
        let elapsed = Duration::from_millis(tick - sent);
        let interval = Duration::from_millis(tick - old_tick);
        // После продвижения требуем наблюдаемый простой, а не только возраст команды.
        let at_start = point == client.origin && old == client.origin;
        let stalled = if at_start {
            elapsed >= LEG_STALL
        } else {
            interval >= Duration::from_millis(500) && elapsed >= LEG_STALL
        };
        (stalled
            || (self.repeated
                && elapsed >= Duration::from_millis(750)
                && interval >= Duration::from_millis(if at_start { 100 } else { 400 })))
        .then_some(end)
    }
}

enum LegOutcome {
    Turn(Position),
    ReturnFromPassage {
        position: Position,
        link: Passage,
        target: Option<ActorSummary>,
        occupied: bool,
    },
    Arrived(Position, &'static str, Position),
    Replan {
        position: Position,
        target: ActorSummary,
        reason: ReplanReason,
    },
}

struct Progress {
    started: Instant,
    initial_distance: f64,
    speed_reset: Option<Instant>,
    best_distance: u128,
    last_progress: Instant,
    last_report: Option<Position>,
    last_report_at: Instant,
    pause_used: Duration,
    pause_logged: bool,
}

impl Progress {
    fn new(leg: &RouteLeg, now: Instant) -> Self {
        let distance = distance_squared(leg.origin, leg.waypoint);
        Self {
            started: now,
            initial_distance: (distance as f64).sqrt(),
            speed_reset: None,
            best_distance: distance,
            last_progress: now,
            last_report: None,
            last_report_at: now,
            pause_used: Duration::ZERO,
            pause_logged: false,
        }
    }

    // Скачок при сверке позиции не характеризует скорость ходьбы.
    // Бюджет отрезка и накопленные паузы оставляем без изменений.
    fn reset_speed(&mut self, now: Instant) {
        self.initial_distance = (self.best_distance as f64).sqrt();
        self.speed_reset = Some(now);
    }

    fn speed(&self) -> f64 {
        let elapsed = self
            .last_progress
            .duration_since(self.speed_reset.unwrap_or(self.started))
            .as_secs_f64();
        if elapsed < 0.1 {
            return 0.0;
        }
        (self.initial_distance - (self.best_distance as f64).sqrt()) / elapsed
    }

    fn poll_interval(&self, leg: &RouteLeg, now: Instant) -> Duration {
        let age = now.duration_since(self.last_progress);
        // Даже если команда продолжается за поворот, ускоряем опрос у самого
        // поворота. Прогноз не подменяет следующий отчёт о позиции.
        let remaining =
            (distance_squared(self.last_report.unwrap_or(leg.origin), leg.waypoint) as f64).sqrt();
        let speed = self.speed();
        let threshold = if leg.next.is_none() {
            128.0
        } else {
            f64::from(leg.turn_distance(speed)).max(96.0)
        };
        // Прогноз меняет только частоту опроса. Для команды нужна свежая позиция.
        if age < LEG_STALL && remaining <= threshold + speed * (age.as_secs_f64() + 0.25) {
            Duration::from_millis(20)
        } else {
            POLL_INTERVAL
        }
    }

    fn observed_turn_distance(&self, leg: &RouteLeg, interval: Duration, ack_ms: u128) -> u32 {
        let speed = self.speed();
        let base = leg.turn_distance(speed);
        if leg.next.is_none() || speed <= 0.0 || interval >= LEG_STALL {
            return base;
        }
        // Редкие отчёты оставляют меньше шансов поймать следующий поворот.
        // Не экстраполируем координаты и не переносим паузу связи в прогноз.
        let extra = (interval.as_secs_f64() - 0.5).max(0.0) + ack_ms.min(100) as f64 / 1000.0;
        (base + (speed * extra.min(0.35)) as u32).min(MAX_TURN_DISTANCE)
    }

    fn resume_after_delay(&mut self, now: Instant) -> bool {
        // Отделяем ожидание только при зарегистрированной задержке первого отчёта.
        if self.last_report.is_none() {
            self.started = now;
            return true;
        }
        false
    }

    // Время без отчётов после начала движения не доказывает застревание.
    // Все паузы делят один запас на отрезок. Срок подхода к цели не меняется.
    fn account_for_gap(
        &mut self,
        now: Instant,
        fresh: bool,
        target_id: u32,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Duration, String> {
        let silence = now.duration_since(self.last_report_at);
        if silence < LEG_STALL || self.pause_used >= MAX_REPORT_PAUSE {
            return Ok(Duration::ZERO);
        }
        let credit = silence.min(MAX_REPORT_PAUSE - self.pause_used);
        if !self.pause_logged {
            record(&format!(
                "event=route_report_gap target_id={target_id} last={:?} budget_ms={}",
                self.last_report,
                (MAX_REPORT_PAUSE - self.pause_used).as_millis()
            ))?;
            self.pause_logged = true;
        }
        if !fresh {
            return Ok(credit);
        }
        self.started += credit;
        if let Some(reset) = &mut self.speed_reset {
            *reset += credit;
        }
        self.last_progress += credit;
        self.pause_used += credit;
        self.pause_logged = false;
        record(&format!(
            "event=route_report_resumed target_id={target_id} gap_ms={} credited_ms={}",
            silence.as_millis(),
            credit.as_millis()
        ))?;
        Ok(Duration::ZERO)
    }

    fn advancing_on_long_leg(&self, now: Instant) -> bool {
        self.initial_distance >= 1400.0
            && self.speed_reset.is_none()
            && now.saturating_duration_since(self.last_progress) < LEG_STALL
            && now.saturating_duration_since(self.last_report_at) < LEG_STALL
            && self.last_report.is_some()
            && (self.best_distance as f64).sqrt() <= self.initial_distance / 2.0
    }

    // Оценка по средней скорости защищает длинные прямые от фиксированного
    // обрыва на 30-й секунде. Повторно продлевать один отрезок нельзя.
    fn extension(&self) -> Duration {
        let remaining = (self.best_distance as f64).sqrt();
        let seconds = (remaining / self.speed().max(1.0)).ceil() as u64;
        Duration::from_secs(seconds.saturating_add(3).clamp(10, 25))
    }

    fn observe(&mut self, position: Position, waypoint: Position, now: Instant) {
        let distance = distance_squared(position, waypoint);
        if self.last_report.is_none() || distance < self.best_distance {
            self.last_progress = now;
            self.best_distance = self.best_distance.min(distance);
        }
        self.last_report = Some(position);
        self.last_report_at = now;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct MovementObservation {
    returning: bool,
    before_command: u32,
    latest_revision: u32,
    destination: Option<Position>,
    actual: Option<(&'static str, Position)>,
    stale: u32,
    client: Option<ClientMovement>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ClientMovement {
    command_id: u32,
    origin: Position,
    destination: Position,
    requested_tick: Option<u64>,
    observed_tick: Option<u64>,
    report: Option<(u64, Position)>,
    progress_anchor: Option<(u64, Position)>,
    return_corridor: Option<Passage>,
}

fn trace_continues(back: Position, point: Position, leg: &RouteLeg, tick: u64, now: u64) -> bool {
    let elapsed = now.saturating_sub(tick);
    if !(1..=1500).contains(&elapsed)
        || back[2].abs_diff(point[2]) > 12
        || distance_squared(back, point) > u128::from(32 + elapsed / 3).pow(2)
    {
        return false;
    }
    let delta = |a: i32, b: i32| f64::from(a) - f64::from(b);
    let dx = delta(leg.waypoint[0], leg.origin[0]);
    let dy = delta(leg.waypoint[1], leg.origin[1]);
    let length = dx.hypot(dy);
    let along = |p: Position| {
        let x = delta(p[0], leg.origin[0]);
        let y = delta(p[1], leg.origin[1]);
        ((x * dy - y * dx).abs() <= 16.0 * length).then_some(x * dx + y * dy)
    };
    matches!((along(back), along(point)), (Some(a), Some(b))
        if a >= 0.0 && b > a && b <= length * (length + 16.0))
}

impl ClientMovement {
    // На крутом участке первый короткий шаг в противоположную сторону
    // по высоте позволяет проверить обход, но не доказывает коллизию.
    fn slope_mismatch(&self) -> bool {
        let (Some(sent), Some((tick, point))) = (self.observed_tick, self.report) else {
            return false;
        };
        let elapsed = tick.saturating_sub(sent);
        let rise = i64::from(self.destination[2]) - i64::from(self.origin[2]);
        let actual = i64::from(point[2]) - i64::from(self.origin[2]);
        let horizontal = [self.destination[0], self.destination[1], self.origin[2]];
        let moved = distance_squared(self.origin, point);
        (250..=1500).contains(&elapsed)
            && rise.abs() >= 96
            && u128::from(rise.unsigned_abs() * 3).pow(2)
                >= distance_squared(self.origin, horizontal)
            && (8..=32).contains(&actual.abs())
            && rise.signum() != actual.signum()
            && point[..2] != self.origin[..2]
            && moved <= 32 * 32
            && moved * 1000 * 1000 <= u128::from(elapsed * 80).pow(2)
            && distance_squared(point, self.destination) > 160 * 160
    }

    // После раннего поворота клиент иногда дважды сообщает конец прошлой
    // команды и замолкает. Это основание проверить другой выход на этом
    // подходе, но не доказательство постоянного препятствия.
    fn ended_at_previous_waypoint(&self, previous: Option<(Position, Position)>) -> bool {
        let (Some((end, turn)), Some(sent), Some((first, anchor)), Some((last, point))) = (
            previous,
            self.observed_tick,
            self.progress_anchor,
            self.report,
        ) else {
            return false;
        };
        turn == self.origin
            && first > sent
            && last > first
            && last - sent <= 300
            && point == anchor
            && point != turn
            && distance_squared(point, turn) <= 32 * 32
            && distance_squared(point, end) <= LEG_TOLERANCE_SQUARED
            && distance_squared(point, end) < distance_squared(turn, end)
            && distance_squared(point, self.destination) > 128 * 128
    }

    fn passage_stalled(&self, limit: Duration) -> bool {
        let (Some((start, _)), Some((tick, _))) = (self.progress_anchor, self.report) else {
            return false;
        };
        tick > start && Duration::from_millis(tick - start) >= limit
    }

    // События одной команды приходят по порядку. За одну отметку часов
    // клиент может прислать несколько уточнений, включая выход в соседнюю клетку.
    fn is_new_report(previous: Option<(u64, Position)>, tick: u64, position: Position) -> bool {
        previous.is_none_or(|(last, point)| tick > last || (tick == last && position != point))
    }

    fn observe(&mut self, event: u16, tick: u64, mut payload: &[u8]) -> Result<(), String> {
        match event {
            8 => self.requested_tick = Some(tick),
            9 => {
                let synthetic = take::<1>(&mut payload)? == [1];
                let destination = read_position(&mut payload)?;
                let origin = read_position(&mut payload)?;
                if self
                    .requested_tick
                    .is_some_and(|requested| tick >= requested)
                {
                    if !synthetic
                        || destination != self.destination
                        || origin != self.origin
                        || self.observed_tick.is_some_and(|observed| tick != observed)
                    {
                        return Err(
                            "ERR-IG-022: обнаружена другая команда движения персонажа".into()
                        );
                    }
                    self.observed_tick = Some(tick);
                }
            }
            10 => {
                let position = read_position(&mut payload)?;
                take::<4>(&mut payload)?; // Направление.
                if self.observed_tick.is_some_and(|observed| tick > observed)
                    && Self::is_new_report(self.report, tick, position)
                {
                    // Сравниваем с опорной позицией, чтобы несколько медленных
                    // шагов вдоль прохода накапливались. Поперечный дрейф не помогает.
                    if let Some(link) = self.return_corridor {
                        if self
                            .progress_anchor
                            .is_none_or(|(_, anchor)| link.advanced(anchor, position))
                        {
                            self.progress_anchor = Some((tick, position));
                        }
                    } else if self
                        .progress_anchor
                        .is_none_or(|(_, anchor)| distance_squared(anchor, position) > 8 * 8)
                    {
                        self.progress_anchor = Some((tick, position));
                    }
                    // Один опрос может содержать несколько отчётов. Даже краткий
                    // выход из коридора отменяет прямой возврат через разрыв.
                    self.return_corridor = self.return_corridor.filter(|link| {
                        link.contains(position) || Passage::near(position, self.origin)
                    });
                    self.report = Some((tick, position));
                }
            }
            _ => unreachable!(),
        }
        if !payload.is_empty() {
            return Err(INVALID_FRAME.into());
        }
        Ok(())
    }
}

fn read_position(payload: &mut &[u8]) -> Result<Position, String> {
    let mut position = [0; 3];
    for coordinate in &mut position {
        *coordinate = i32::from_le_bytes(take(payload)?);
    }
    Ok(position)
}

impl MovementObservation {
    // Время ожидания отправленной команды отделено от времени движения.
    fn position_timeout(&self, waiting_for_start: bool, leg_limit: Duration) -> Duration {
        let sent = self
            .client
            .is_some_and(|client| client.observed_tick.is_some());
        if !waiting_for_start {
            leg_limit
        } else if sent {
            FIRST_REPORT_TIMEOUT
        } else {
            LEG_START_TIMEOUT.min(leg_limit)
        }
    }

    fn for_leg(revision: u32, command_id: u32, leg: &RouteLeg) -> Self {
        let mut observation = Self::new(revision);
        observation.client = Some(ClientMovement {
            command_id,
            origin: leg.origin,
            destination: leg.waypoint,
            requested_tick: None,
            observed_tick: None,
            report: None,
            progress_anchor: None,
            return_corridor: None,
        });

        observation
    }

    // Moved может описывать промежуточный участок. Учитываем только
    // укорочение вдоль команды и только вместе с новой позицией клиента.
    fn clipped_endpoint(&self, waypoint: Position, position: Position) -> Option<Position> {
        let client = self.client?;
        let end = self.destination?;
        let origin = client.origin;
        let delta = |axis: usize, point: Position| f64::from(point[axis]) - f64::from(origin[axis]);
        let dx = delta(0, waypoint);
        let dy = delta(1, waypoint);
        let length = dx.hypot(dy);
        if length < 64.0 || distance_squared(position, end) > 16 * 16 {
            return None;
        }
        // Небольшое смещение после поворота часто относится к прошлой команде.
        if position != origin && delta(0, position).hypot(delta(1, position)) < 64.0 {
            return None;
        }
        let along = (dx * delta(0, end) + dy * delta(1, end)) / length;
        let across = (dx * delta(1, end) - dy * delta(0, end)) / length;
        (across.abs() <= 16.0 && (-16.0..=length - 48.0).contains(&along)).then_some(end)
    }

    // При отходе сервер может указывать высоту пола ниже позиции персонажа.
    // Достоверность слоя и остатка пути проверяет навигатор.
    fn recovery_endpoint(&self, nav: &mut Navigator, waypoint: Position) -> Result<bool, String> {
        let (Some(client), Some(end), None) = (self.client, self.destination, self.actual) else {
            return Ok(false);
        };
        let (Some(sent), Some((tick, point))) = (client.observed_tick, client.report) else {
            return Ok(false);
        };
        if tick <= sent
            || client.destination != waypoint
            || trail::xy(point, end) > 8 * 8
            || point[2].abs_diff(end[2]) > 24
            || trail::xy(point, waypoint) > 16 * 16
            || point[2].abs_diff(waypoint[2]) > 16
            || trail::xy(client.origin, point) < 16 * 16
            || trail::xy(client.origin, waypoint) <= trail::xy(point, waypoint)
            || nav.passage_to(waypoint).is_some()
        {
            return Ok(false);
        }
        Ok(nav.has_start_layer(point)?
            && nav.same_cell(point, end)?
            && nav.can_walk(point, waypoint)?
            && nav.can_walk(waypoint, point)?)
    }

    // В 0.2.76 последний отчёт часто отставал от назначения на 5–9 единиц.
    // Применяем только на свежем отчёте. Промежуточный Moved может смениться
    // через один опрос, поэтому сверяем его и с запрошенной точкой.
    fn near_endpoint(&self) -> bool {
        let (Some(client), Some(end), None) = (self.client, self.destination, self.actual) else {
            return false;
        };
        let (Some(sent), Some((tick, position))) = (client.observed_tick, client.report) else {
            return false;
        };
        let waypoint = client.destination;
        // На обратном пути опора уже известна. Окончательный допуск дополнительно
        // проверяет проходимость остатка до неё по текущей геодате.
        let close_to_mark = self.returning
            && trail::xy(position, waypoint) <= 16 * 16
            && position[2].abs_diff(waypoint[2]) <= 8
            && position[2].abs_diff(end[2]) <= 40;
        if tick <= sent
            || trail::xy(end, waypoint) > 24 * 24
            || end[2].abs_diff(waypoint[2]) > 32
            || trail::xy(position, end) > 12 * 12
            || (position[2].abs_diff(end[2]) > 16 && !close_to_mark)
            || position[2].abs_diff(waypoint[2]) > 40
            || trail::xy(position, waypoint) >= trail::xy(client.origin, waypoint)
        {
            return false;
        }

        // Остаток направлен по ходу движения. Боковой снос и проход
        // мимо точки не дают права расширять допуск.
        let dx = f64::from(end[0]) - f64::from(client.origin[0]);
        let dy = f64::from(end[1]) - f64::from(client.origin[1]);
        let x = f64::from(end[0]) - f64::from(position[0]);
        let y = f64::from(end[1]) - f64::from(position[1]);
        let length = dx.hypot(dy);
        if length < 16.0 {
            return false;
        }
        let along = (x * dx + y * dy) / length;
        let across = (x * dy - y * dx) / length;
        along >= 0.0 && length - along >= 16.0 && across.abs() <= 4.0
    }

    fn fresh_sample(&self, previous: Option<Self>) -> Option<(&'static str, Position)> {
        let (tick, position) = self.client?.report?;
        let last = previous.and_then(|old| old.client?.report);
        ClientMovement::is_new_report(last, tick, position).then_some((CLIENT_REPORT, position))
    }

    fn new(revision: u32) -> Self {
        Self {
            returning: false,
            before_command: revision,
            latest_revision: revision,
            destination: None,
            actual: None,
            stale: 0,
            client: None,
        }
    }

    fn accept(&mut self, revision: u32) -> bool {
        // Снимок не содержит источник позиции и не заменяет подтверждение движения.
        if revision <= self.before_command || revision < self.latest_revision {
            self.stale += 1;
            return false;
        }
        self.latest_revision = revision;
        true
    }
}

const TRAPPED: &str = "ERR-IG-036: нет подтверждённого выхода из локальной ловушки";

#[derive(Default)]
struct LocalMotion {
    last_leg: Option<(Position, Position)>,
    anchor: Option<Position>,
    span: [u32; 2],
    failures: u8,
    tried: Vec<Position>,
}

impl LocalMotion {
    fn advancing(&mut self, from: Position, to: Position, waypoint: Position) -> bool {
        if !trail::advanced(from, to, waypoint) {
            return false;
        }
        let reversed = self.last_leg.is_some_and(|(start, end)| {
            distance_squared(start, to) <= 32 * 32
                && distance_squared(end, from) <= 32 * 32
                && distance_squared(start, from) > 32 * 32
        });
        self.last_leg = Some((from, to));
        !reversed
    }

    // Смена цели сама по себе не означает выход из тесного места.
    fn observe(&mut self, position: Position) {
        let Some(anchor) = self.anchor else {
            return;
        };
        if distance_squared(anchor, position) > 128 * 128 {
            *self = Self::default();
            return;
        }
        for axis in 0..2 {
            self.span[axis] = self.span[axis].max(position[axis].abs_diff(anchor[axis]));
        }
    }

    fn failure(&mut self, position: Position, waypoint: Position) -> Option<usize> {
        self.observe(position);
        self.anchor.get_or_insert(position);
        self.failures += 1;
        if self.failures < 4 {
            return None;
        }
        self.failures = 0;
        let [x, y] = self.span;
        if x == y {
            return Some(usize::from(
                position[1].abs_diff(waypoint[1]) > position[0].abs_diff(waypoint[0]),
            ));
        }
        Some(usize::from(y > x))
    }
}

struct Transfer {
    revision: u32,
    from: Position,
    point: Position,
    pause: Duration,
    received: Instant,
}

impl Transfer {
    fn new(revision: u32, from: Position, point: Position) -> Self {
        use std::hash::BuildHasher;
        let random = std::collections::hash_map::RandomState::new().hash_one(());
        Self {
            revision,
            from,
            point,
            pause: Duration::from_millis(10_000 + random % 5001),
            received: Instant::now(),
        }
    }
}

#[derive(Default)]
struct Steering {
    summon_kind: bool,
    // Для диагностики сохраняем исходный снимок до проекции координат Pawn.
    world_position: Position,
    calibration: arrival::Calibration,
    arrival_stats: arrival::ArrivalStats,
    returning: bool,
    manual: manual::ManualOverride,
    teleport: Option<Transfer>,
    trail: trail::Trail,
    local_motion: LocalMotion,
    recovery: recovery::Recovery,
    fresh_samples: u64,
    travel: Option<f64>,
    searches: u32,
    search_us: u128,
    repairs: u32,
    corrections_kept: u32,
    recoveries: u32,
    reused: u32,
    turns: u32,
    extended: u32,
    early: u32,
    reports: u32,
    interval_ms: u64,
    world_resyncs: u32,
    search_times: Vec<u64>,
    server_observations: Vec<u64>,
    client_reports: Vec<u64>,
    first_positions: Vec<u64>,
    dialogs: Vec<u64>,
}

impl Steering {
    fn log_latency(
        &mut self,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        self.arrival_stats.log(record)?;
        record(&self.trail.stats())?;
        let mut line = format!(
            "event=ig_action_latency world_resyncs={}",
            self.world_resyncs
        );
        super::channel::append_latency(&mut line, "search", &mut self.search_times);
        super::channel::append_latency(&mut line, "server_observed", &mut self.server_observations);
        super::channel::append_latency(&mut line, "client_report", &mut self.client_reports);
        super::channel::append_latency(&mut line, "first_position", &mut self.first_positions);
        super::channel::append_latency(&mut line, "dialog", &mut self.dialogs);
        record(&line)
    }
    fn observe(&mut self, speed: f64, interval: Duration, ack_ms: u128) {
        if interval >= LEG_STALL {
            self.travel = None;
            return;
        }
        if interval < Duration::from_millis(100) || speed <= 0.0 {
            return;
        }
        self.interval_ms += interval.as_millis() as u64;
        self.reports += 1;
        // Прогноз определяет только длину команды. Источник координат
        // следующего отрезка всегда остаётся фактическим.
        let horizon = interval.as_secs_f64() + ack_ms.min(100) as f64 / 1000.0;
        let travel = (speed * horizon).clamp(48.0, 192.0);
        self.travel = Some(self.travel.map_or(travel, |old| old * 0.5 + travel * 0.5));
    }

    fn reserve(&self, leg: &RouteLeg) -> u32 {
        let Some(cosine) = leg.alignment() else {
            return 0;
        };
        if cosine < 0.0 {
            return 0;
        }
        let next = leg.next.unwrap();
        let length = (distance_squared(leg.waypoint, next) as f64).sqrt();
        let reserve = self.travel.unwrap_or(96.0) * (0.75 + cosine * 0.25);
        reserve.max(32.0).min(length * 0.5) as u32
    }
}

struct ActionRun {
    steering: Steering,
    traffic: Option<traffic::Traffic>,
    door_api: Option<door_sync::DoorSync>,
    world_lost: bool,
    session_id: u32,
    own_id: u32,
    own_name: String,
    generation: u32,
    oldest_revision: u32,
    next_seq: u32,
    deadline: Instant,
    route_position: Option<Position>,
    snapshot_position: Position,
    client_tick: Option<u64>,
    client_report_at: Option<Instant>,
    interaction_target: Option<u32>,
    city: Option<city::Survey>,
    navigator: Option<Navigator>,
}

impl ActionRun {
    fn new(
        session: &Session,
        initial: WorldSnapshot,
        release: Option<PathBuf>,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Self, String> {
        record(&format!(
            "event=navigation_origin source=initial_snapshot position={:?}",
            initial.own.position
        ))?;
        let mut navigator = release
            .as_ref()
            .map(|directory| load_navigation(directory, initial.own.position, record))
            .transpose()?;
        let mut traffic = None;
        let mut door_api = None;
        if let (Some(nav), Some((run, api)), Some(root)) =
            (&mut navigator, initial.run_dir, release)
        {
            nav.open_memory(record)?;
            traffic = Some(traffic::Traffic::new(&run, session.id, session.pid));
            nav.bind_doors(crate::doors::Doors::load(
                &crate::geodata::directory(&root)?,
                &run,
                session.id,
                session.pid,
                record,
            )?);
            if api {
                door_api = Some(door_sync::DoorSync::new(initial.doors_revision));
                record("event=door_source_ready source=ig_api")?;
            } else {
                record("event=door_api_unavailable fallback=session_log")?;
                nav.poll_doors(record)?;
            }
        }
        Ok(Self {
            steering: Steering {
                summon_kind: initial.excluded.is_some(),
                ..Default::default()
            },
            traffic,
            door_api,
            world_lost: false,
            session_id: session.id,
            own_id: initial.own.id,
            own_name: initial.own_name,
            generation: initial.generation,
            oldest_revision: initial.revision,
            next_seq: 6,
            deadline: Instant::now() + ACTION_TIMEOUT,
            route_position: None,
            snapshot_position: initial.own.position,
            client_tick: None,
            client_report_at: None,
            interaction_target: None,
            city: None,
            navigator,
        })
    }

    fn refresh_doors(
        &mut self,
        stream: &mut (impl Read + Write),
        evidence: &mut Evidence,
        position: Position,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<bool, String> {
        let changed = if self.door_api.is_some() {
            self.sync_doors(stream, evidence, record)?
        } else if let Some(nav) = &mut self.navigator {
            nav.poll_doors(record)?
        } else {
            return Ok(false);
        };
        if !changed {
            return Ok(false);
        }
        let nav = self.navigator.as_mut().unwrap();
        if let Some(city) = &mut self.city {
            city.restore_access(nav, record)?;
        }
        record(&format!("event=route_doors_updated position={position:?}"))?;
        Ok(true)
    }

    fn search_route(
        &mut self,
        position: Position,
        target: ActorSummary,
        radius: u32,
        attempt: u32,
        selecting: bool,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Option<Vec<Position>>, NavFailure> {
        let Some(navigator) = self.navigator.as_mut() else {
            // Прямой подход пункта 3 и протокольные тесты с заданной траекторией.
            return Ok(Some(vec![target.position]));
        };
        let started = Instant::now();
        let initial_exit = self.city.as_ref().and_then(city::Survey::initial_exit);
        if selecting {
            navigator.begin_selection();
        }
        let mut route = if let Some((npc, stand)) = navigator.dialog_goal() {
            if target.kind != 2
                || target.attackable
                || target.position != npc
                || !navigator.can_request_dialog(stand, npc)?
            {
                return Ok(None);
            }
            navigator.route_with_passages(position, stand, 0, record)?
        } else if initial_exit.is_some_and(|link| target.id == 0 && link.end == target.position) {
            navigator.route_to_exit(position, target.position, record)?
        } else if attempt == 0 {
            navigator.route_with_known_passages(position, target.position, radius, record)?
        } else {
            navigator.route_with_passages(position, target.position, radius, record)?
        };
        // Если центр без пола, можно сразу искать место посетителя.
        // Для обычных целей сначала сохраняем приоритет известных путей.
        if selecting
            && target.kind == 2
            && !target.attackable
            && route == Route::Unreachable
            && navigator.blocking_door_id().is_none()
            && (attempt > 0 || !navigator.has_start_layer(target.position)?)
        {
            route = navigator.dialog_approach(position, target.position, false)?;
            if let Some((_, stand)) = navigator.dialog_goal() {
                record(&format!(
                    "event=npc_dialog_approach target_id={} stand={stand:?}",
                    target.id
                ))?;
            }
        }
        self.steering.searches += 1;
        let search_us = started.elapsed().as_micros();
        self.steering.search_times.push(search_us as u64);
        self.steering.search_us += search_us;
        record(&format!(
            "event=route_search target_id={} attempt={attempt} origin={position:?} target={:?} elapsed_us={} result={}",
            target.id, target.position, started.elapsed().as_micros(), match &route {
                Route::Found(_) => "found",
                Route::UnknownArea => "unknown_area",
                Route::Unreachable => "unreachable",
                Route::BudgetExceeded => "budget_exceeded",
            }
        ))?;
        match route {
            Route::Found(points) => Ok(Some(points)),
            Route::Unreachable => Ok(None),
            Route::UnknownArea => Err(NavFailure::Fatal(format!(
                "ERR-IG-034: геодата не покрывает точку {position:?} на маршруте к цели {}; проверьте набор в пункте 11 или файлы XX_YY.l2j",
                target.id
            ))),
            Route::BudgetExceeded => Err(NavFailure::Unreachable(format!(
                "ERR-IG-035: поиск пути к цели {} исчерпал предел раскрытых точек",
                target.id
            ))),
        }
    }

    fn plan_route(
        &mut self,
        position: Position,
        target: ActorSummary,
        radius: u32,
        attempt: u32,
        preview: Option<Vec<Position>>,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Vec<Position>, NavFailure> {
        let route = if preview.is_some() {
            self.steering.reused += 1;
            record(&format!(
                "event=route_reused target_id={} attempt={attempt} origin={position:?}",
                target.id
            ))?;
            preview
        } else {
            self.search_route(position, target, radius, attempt, false, record)?
        };
        let Some(mut waypoints) = route else {
            return Err(NavFailure::Unreachable(format!(
                "ERR-IG-035: путь к цели {} не найден с учётом геодаты и занятых участков",
                target.id
            )));
        };
        // После уточнения финиша последний изгиб иногда уже можно пройти
        // напрямую. Ограничиваем длину обычной диагональю в 64 клетки.
        if let Some(navigator) = self.navigator.as_mut() {
            if !navigator.has_passages() {
                for index in (0..waypoints.len().saturating_sub(1)).rev() {
                    let origin = if index == 0 {
                        position
                    } else {
                        waypoints[index - 1]
                    };
                    let end = waypoints[index + 1];
                    let corner = RouteLeg {
                        origin,
                        waypoint: waypoints[index],
                        next: Some(end),
                        source: WalkMode::Route,
                    };
                    if corner.alignment().is_some_and(|cosine| cosine >= 0.99)
                        && navigator.can_straighten(origin, end)?
                    {
                        waypoints.remove(index);
                        record("event=route_straightened")?;
                    }
                }
            }
            if let [.., from, _, end] = waypoints.as_slice() {
                if !navigator.has_passages()
                    && distance_squared(*from, *end) <= 2 * 1024 * 1024
                    && navigator.can_merge(*from, *end)?
                {
                    waypoints.remove(waypoints.len() - 2);
                    record("event=route_finish_merged")?;
                }
            }
        }
        record(&format!(
            "event=route_planned target_id={} attempt={attempt} origin={position:?} points={}",
            target.id,
            waypoints.len()
        ))?;
        if waypoints.is_empty() {
            return Err(NavFailure::Unreachable(
                "ERR-IG-035: персонаж вне радиуса, но навигатор вернул пустой путь".into(),
            ));
        }
        Ok(waypoints)
    }

    fn redundant_sector_step(
        &mut self,
        position: Position,
        waypoint: Position,
    ) -> Result<bool, String> {
        let Some(nav) = self.navigator.as_mut() else {
            return Ok(false);
        };
        Ok(self.city.is_some()
            && self.route_position == Some(position)
            && self.client_tick.is_some()
            && trail::xy(position, waypoint) <= 8 * 8
            && position[2].abs_diff(waypoint[2]) <= 16
            && nav.passage_to(waypoint).is_none()
            && nav.same_cell(position, waypoint)?)
    }

    fn navigate(
        &mut self,
        stream: &mut (impl Read + Write),
        origin: Position,
        candidate: Candidate,
        radius: u32,
        source: WalkMode,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<u32, NavFailure> {
        let started = Instant::now();
        let sector = candidate.actor.id == 0 && radius == crate::navigation::SECTOR_RADIUS;
        let mut target_budget = (self.city.is_some() && (candidate.actor.id != 0 || sector))
            .then(|| city::TargetBudget::new(origin, candidate.actor.position, started, sector));
        if self.navigator.is_some() || source == WalkMode::Route {
            self.deadline = started + NAVIGATION_TIMEOUT;
        }
        let mut position = origin;
        let mut target = candidate.actor;
        if let Some(nav) = self.navigator.as_mut() {
            self.steering.recovery.goal = Some(target.position);
            self.steering
                .trail
                .observe(nav, origin, self.client_tick.is_some(), false, record)?;
        }
        let mut preview = candidate.preview;
        let mut sides = ApproachSides::default();
        let mut contact_attempted = false;
        let mut alternate = None;
        let mut retreated = false;
        let mut corrections = CorrectionHistory::default();
        let mut budget = if self
            .city
            .as_ref()
            .is_some_and(|city| city.initial_exit().is_some())
        {
            12
        } else {
            MAX_REPLANS
        };
        let mut tried = Vec::new();
        let mut last_turn: Option<Instant> = None;
        let mut trail = vec![origin];
        let mut attempt = 0;
        let mut counters = ReplanBudget::default();
        let mut failed_landing = None;
        let mut height_failures = 0;
        let mut last_height = None;
        let mut local_repairs = 0;
        let mut failed_pivot = None;
        'plan: loop {
            if attempt > 0 && !counters.charge(budget) {
                break;
            }
            attempt += 1;
            let search_started = Instant::now();
            // Повторное объединение последних отрезков могло бы срезать обход через NPC.
            let mut waypoints = match alternate.take() {
                Some(points) => points,
                None => {
                    match self.plan_route(position, target, radius, attempt, preview.take(), record)
                    {
                        Err(error)
                            if sector
                                && height_failures >= 2
                                && matches!(error, NavFailure::Unreachable(_))
                                && self.steering.trail.has_return(position) =>
                        {
                            record("event=route_boundary_return reason=no_alternative")?;
                            self.return_or_step(stream, position, record)?;
                            return Err(error);
                        }
                        result => result?,
                    }
                }
            };
            if let Some(nav) = self.navigator.as_mut() {
                nav.align_corridors(position, &mut waypoints, record)?;
                if sector
                    && self.city.is_some()
                    && !nav.survey_path_safe(
                        position,
                        target.position,
                        &waypoints,
                        self.city.as_ref().is_some_and(city::Survey::retrying),
                        record,
                    )?
                {
                    return Err(NavFailure::SectorEscaped);
                }
            }
            if let Some(timer) = &mut target_budget {
                timer.account_search(search_started.elapsed());
            }
            if self
                .navigator
                .as_ref()
                .is_some_and(|nav| nav.has_passages())
            {
                budget = budget.max(8);
            }
            if self.navigator.is_some() {
                let key = (
                    position,
                    target.position,
                    waypoints.first().copied(),
                    waypoints.get(1).copied(),
                );
                if let Some(&first) = waypoints.first() {
                    if failed_pivot.is_some_and(|(anchor, pivot)| {
                        anchor == position
                            && distance_squared(pivot, first) <= 8 * 8
                            && distance_squared(position, first) <= 16 * 16
                    }) {
                        record(&format!("event=route_duplicate_prevented origin={position:?} waypoint={first:?}"))?;
                        if !retreated
                            && target_budget
                                .as_ref()
                                .is_none_or(|timer| timer.expired(Instant::now()).is_none())
                        {
                            if let Some(back) = self.retreat(stream, position, first, record)? {
                                record(
                                    &self
                                        .navigator
                                        .as_mut()
                                        .unwrap()
                                        .avoid_after_retreat(position),
                                )?;
                                position = back;
                                retreated = true;
                                trail = vec![back];
                                continue 'plan;
                            }
                        }
                        break 'plan;
                    }
                }
                if tried.contains(&key) {
                    record(&format!(
                        "event=route_repeat_stopped origin={position:?} attempt={attempt}"
                    ))?;
                    break 'plan;
                }
                tried.push(key);
            }
            if let Some(previous) = failed_landing.take() {
                if !waypoints.contains(&previous) {
                    record(&format!("event=route_transition_avoided previous_waypoint={previous:?} attempt={attempt}"))?;
                }
            }
            if self.city.is_some() {
                if target.id == 0
                    && radius == crate::navigation::SECTOR_RADIUS
                    && Navigator::sector_detour(position, target.position, &waypoints)
                {
                    record(&format!(
                        "event=city_sector_detour origin={position:?} point={:?}",
                        target.position
                    ))?;
                    if height_failures >= 2 && self.steering.trail.has_return(position) {
                        record("event=route_boundary_return reason=detour")?;
                        self.return_or_step(stream, position, record)?;
                    }
                    return Err(NavFailure::Unreachable(
                        "ERR-IG-035: слишком длинный обход к точке района".into(),
                    ));
                }
                record(&format!(
                    "event=city_plan target_id={} attempt={attempt} origin={position:?} goal={:?} waypoints={waypoints:?}",
                    target.id, target.position
                ))?;
            }
            for (index, &waypoint) in waypoints.iter().enumerate() {
                let waypoint = match self.navigator.as_mut() {
                    Some(nav) => nav.observed_waypoint(position, waypoint)?,
                    None => waypoint,
                };
                if let Some(nav) = self.navigator.as_mut() {
                    let precise =
                        nav.begin_leg(position, waypoint, waypoints.get(index + 1).copied())?;
                    if precise != counters.is_precise() {
                        record(&format!("event=route_mode precise={precise} position={position:?} waypoint={waypoint:?}"))?;
                        local_repairs = 0;
                    }
                    counters.enter_leg(precise);
                    let (used, limit) = counters.usage(budget);
                    if index == 0 || precise {
                        record(&format!("event=route_budget attempt={attempt} replans={limit} used={used} precise={precise}"))?;
                    }
                }
                self.check_crossing(position, waypoint);
                let changed = self.refresh_doors(stream, &mut Evidence::Idle, position, record)?;
                if let Some(door) = self.navigator.as_ref().and_then(|nav| {
                    if changed {
                        nav.blocking_door(position, &waypoints[index..])
                    } else {
                        nav.blocking_door(position, &waypoints[index..=index])
                    }
                }) {
                    record(&format!(
                        "event=route_invalidated_door door_id={door} index={index}"
                    ))?;
                    tried.clear();
                    preview = None;
                    continue 'plan;
                }
                if changed {
                    record("event=route_kept_door")?;
                }
                if sector
                    && index + 1 == waypoints.len()
                    && self.redundant_sector_step(position, waypoint)?
                {
                    let inside = distance_squared(position, target.position)
                        <= u128::from(radius).pow(2)
                        && self.navigator.as_ref().unwrap().accepts_sector_end(
                            position,
                            target.position,
                            radius,
                        )
                        && self.clear_to_target(position, target.position)?;
                    record(&format!("event=city_sector_micro_step position={position:?} waypoint={waypoint:?} inside={inside}"))?;
                    if inside {
                        return Ok(0);
                    }
                    // Соседняя точка в той же клетке не доказывает ловушку.
                    // На подтверждённой опоре выбираем другую площадку без отката.
                    record(&format!(
                        "event=city_sector_edge position={position:?} waypoint={waypoint:?} next=alternate_site"
                    ))?;
                    return Err(NavFailure::SectorEscaped);
                }
                if let Some(timer) = &target_budget {
                    // После истечения бюджета не начинаем новый отрезок.
                    // Уже выданная команда и безопасный возврат имеют собственные
                    // таймауты подтверждения. Потеря связи остаётся ошибкой.
                    let now = Instant::now();
                    timer.check(target.id, position, now, record)?;
                    self.deadline = now + NAVIGATION_TIMEOUT;
                }
                let leg = RouteLeg {
                    origin: position,
                    waypoint,
                    next: waypoints.get(index + 1).copied(),
                    source,
                };
                if let Some(turn) = last_turn.take() {
                    record(&format!(
                        "event=route_turn_gap elapsed_us={} door_update={changed}",
                        turn.elapsed().as_micros()
                    ))?;
                }
                let crossing = self
                    .navigator
                    .as_ref()
                    .and_then(|nav| nav.passage_to(waypoint));
                let outcome =
                    self.walk_leg(stream, &leg, target, radius, Some(&mut corrections), record);
                if let Some(city) = &mut self.city {
                    let timed_out = matches!(&outcome, Err(error) if error.starts_with(crate::navigation::LEG_TIMEOUT_PREFIX));
                    city.observe_passage(target.id, crossing, timed_out);
                }
                let outcome = outcome?;
                if let Some(timer) = &mut target_budget {
                    match &outcome {
                        LegOutcome::Turn(turn) => {
                            timer.observe(*turn, crossing.is_some(), Instant::now());
                        }
                        LegOutcome::Replan {
                            position, reason, ..
                        } if *reason != ReplanReason::PassageRejected => {
                            timer.observe(*position, false, Instant::now());
                        }
                        _ => {}
                    }
                }
                match outcome {
                    LegOutcome::Turn(turn) => {
                        last_turn = Some(Instant::now());
                        if let Some(nav) = self.navigator.as_mut() {
                            if nav.passage_to(waypoint).is_some() {
                                trail.clear();
                            } else {
                                nav.observe_corridor(waypoint, turn, true, record)?;
                                nav.confirm_segment(position, turn, record)?;
                            }
                            trail.push(turn);
                        }
                        failed_pivot = None;
                        position = turn;
                    }
                    LegOutcome::ReturnFromPassage {
                        position: blocked,
                        link,
                        target: updated,
                        occupied,
                    } => {
                        record(&format!(
                            "event=passage_return_requested position={blocked:?} back={:?} occupied={occupied}",
                            leg.origin
                        ))?;
                        position =
                            self.walk_back(stream, blocked, leg.origin, LEG_TOLERANCE, record)?;
                        record(&format!(
                            "event=passage_return_confirmed position={position:?}"
                        ))?;
                        if !occupied {
                            self.navigator
                                .as_mut()
                                .unwrap()
                                .reject_passage(link, blocked, true, record)?;
                            record(&format!(
                                "event=passage_rejected position={blocked:?} start={:?} end={:?}",
                                link.start, link.end
                            ))?;
                        }
                        budget = budget.max(10);
                        trail = vec![position];
                        target = updated.ok_or(city::TARGET_LOST)?;
                        continue 'plan;
                    }
                    LegOutcome::Arrived(arrived, evidence, current_target) => {
                        let squared = distance_squared(arrived, current_target);
                        record(&format!(
                            "event=approach_confirmed target_id={} position={arrived:?} source={evidence} distance_squared={squared} radius={radius} moved={}",
                            target.id, arrived != origin
                        ))?;
                        self.route_position = Some(arrived);
                        if let Some(nav) = self.navigator.as_mut() {
                            if nav.passage_to(waypoint).is_none() && nav.dialog_goal().is_none() {
                                nav.observe_corridor(waypoint, arrived, true, record)?;
                                nav.confirm_segment(position, arrived, record)?;
                                trail.push(arrived);
                                nav.remember_route(trail);
                            }
                        }
                        return Ok(target.id);
                    }
                    LegOutcome::Replan {
                        position: observed,
                        target: updated,
                        reason,
                    } => {
                        if !counters.is_precise() {
                            budget = budget.max(reason.budget());
                        }
                        trail = vec![observed];
                        if self.city.is_some()
                            && !self.navigator.as_mut().unwrap().has_start_layer(observed)?
                        {
                            if self.city.as_ref().unwrap().trace_return().is_none() {
                                let world = self.snapshot(stream, &mut Evidence::Idle)?;
                                self.update_actors(&world, 0);
                            }
                            self.refresh_doors(stream, &mut Evidence::Idle, observed, record)?;
                            let current = self.route_position.unwrap_or(observed);
                            if self.navigator.as_mut().unwrap().has_start_layer(current)? {
                                position = current;
                            } else {
                                position = self.recover_threshold(stream, current, record)?;
                                let nav = self.navigator.as_mut().unwrap();
                                nav.penalize_approach(position, current)?;
                                record(&nav.avoid_after_retreat(current))?;
                                if sector {
                                    return Err(NavFailure::SectorEscaped);
                                }
                            }
                            trail = vec![position];
                            target = updated;
                            continue 'plan;
                        }
                        if reason == ReplanReason::HeightCorrection && sector {
                            if last_height
                                .is_none_or(|last| distance_squared(last, observed) > 160 * 160)
                            {
                                height_failures = 0;
                            }
                            last_height = Some(observed);
                            height_failures += 1;
                        }
                        if reason == ReplanReason::HeightCorrection
                            && height_failures < 2
                            && self
                                .steering
                                .local_motion
                                .advancing(position, observed, waypoint)
                        {
                            self.steering.trail.progress += 1;
                            corrections.check_height = true;
                            record(&format!("event=route_height_progress origin={position:?} position={observed:?} waypoint={waypoint:?}"))?;
                            // Пройденную часть пути не помечаем препятствием. Следующий
                            // отрезок всё ещё обязан пройти обычную проверку проходимости.
                            position = observed;
                            target = updated;
                            failed_pivot = None;
                            continue 'plan;
                        }
                        if matches!(
                            reason,
                            ReplanReason::NoProgress | ReplanReason::HeightCorrection
                        ) && self
                            .navigator
                            .as_ref()
                            .is_some_and(|nav| nav.passage_to(waypoint).is_none())
                        {
                            if let Some(axis) =
                                self.steering.local_motion.failure(observed, waypoint)
                            {
                                position =
                                    self.leave_trap(stream, observed, axis, updated, record)?;
                                if updated.id == 0
                                    && radius == crate::navigation::SECTOR_RADIUS
                                    && distance_squared(position, updated.position)
                                        <= u128::from(radius).pow(2)
                                    && self.navigator.as_ref().unwrap().accepts_sector_end(
                                        position,
                                        updated.position,
                                        radius,
                                    )
                                    && self.clear_to_target(position, updated.position)?
                                {
                                    record(&format!(
                                        "event=city_sector_after_escape position={position:?}"
                                    ))?;
                                    return Ok(0);
                                }
                                if sector && reason == ReplanReason::NoProgress {
                                    record(&format!(
                                        "event=city_sector_abandoned position={position:?} goal={:?}",
                                        updated.position
                                    ))?;
                                    return Err(NavFailure::SectorEscaped);
                                }
                                trail = vec![position];
                                target = updated;
                                failed_pivot = None;
                                corrections = CorrectionHistory::default();
                                continue 'plan;
                            }
                        }
                        if let ReplanReason::BlockedArea(center) = reason {
                            let risk = self.navigator.as_mut().unwrap().remember_collision(center);
                            record(&format!("event=route_collision_memory center={center:?} radius={risk} ttl_s=600"))?;
                            let repeated = corrections.recovered;
                            if let Some(timer) = &target_budget {
                                timer.check(target.id, observed, Instant::now(), record)?;
                            }
                            // Прежний запрет мог оказаться за спиной. Проверяем отход
                            // уже относительно уточнённого препятствия перед Pawn.
                            let (gap, event) = self
                                .navigator
                                .as_mut()
                                .unwrap()
                                .avoid_obstruction(center, retreated);
                            record(&event)?;
                            let back = self.retreat(stream, observed, waypoint, record)?;
                            if repeated {
                                record("event=route_obstacle_exhausted")?;
                                return Err(NavFailure::Unreachable(
                                    "ERR-IG-035: повторный отказ после обхода препятствия".into(),
                                ));
                            }
                            corrections.recovered = true;
                            record(&format!(
                                "event=route_obstacle center={center:?} radius={gap} ttl_s=30 retreat={}",
                                back.is_some()
                            ))?;
                            if retreated
                                && target.id == 0
                                && radius == crate::navigation::SECTOR_RADIUS
                            {
                                record("event=city_sector_obstructed reason=repeated_stall")?;
                                return Err(NavFailure::Unreachable(
                                    "ERR-IG-035: повторная остановка на пути к точке района".into(),
                                ));
                            }
                            if let Some(actual) = back {
                                retreated = true;
                                position = actual;
                            } else {
                                self.navigator
                                    .as_mut()
                                    .unwrap()
                                    .block_exit(observed, waypoint)?;
                                position = observed;
                            }
                            target = updated;
                            trail = vec![position];
                            continue 'plan;
                        }
                        let blocked_exit = matches!(reason, ReplanReason::NoProgress);
                        if reason == ReplanReason::HeightCorrection || blocked_exit {
                            if let Some(nav) = self.navigator.as_mut() {
                                if observed[2].abs_diff(waypoint[2]) > 48
                                    && nav.actors_clear(observed, waypoint)
                                {
                                    if let Some(landing) =
                                        nav.failed_transition(observed, waypoint)?
                                    {
                                        failed_landing = Some(waypoint);
                                        record(&format!("event=route_transition_failed position={observed:?} waypoint={waypoint:?} landing={landing:?} reason={}", reason.label()))?;
                                    }
                                }
                            }
                        }
                        if matches!(
                            reason,
                            ReplanReason::TurnClearance
                                | ReplanReason::HeightCorrection
                                | ReplanReason::NoProgress
                        ) && distance_squared(observed, waypoint) <= 16 * 16
                        {
                            failed_pivot = Some((observed, waypoint));
                        }
                        if (blocked_exit || reason == ReplanReason::HeightCorrection)
                            && self
                                .navigator
                                .as_mut()
                                .map(|nav| nav.record_stall(observed))
                                .transpose()?
                                .unwrap_or(false)
                        {
                            record(&format!(
                                "event=route_area_penalty position={observed:?} reason={}",
                                reason.label()
                            ))?;
                        }
                        if blocked_exit {
                            if let Some(nav) = &mut self.navigator {
                                if self.city.is_some() && nav.actors_clear(observed, waypoint) {
                                    nav.penalize_approach(observed, waypoint)?;
                                    record(&format!("event=route_failed_direction origin={observed:?} destination={waypoint:?}"))?;
                                }
                                nav.observe_corridor(waypoint, observed, false, record)?;
                                if observed == leg.origin && observed[2].abs_diff(waypoint[2]) <= 48
                                {
                                    nav.observe_blockage(observed, waypoint)?;
                                }
                            }
                            record(&format!(
                                "event=route_stalled target_id={} attempt={attempt} position={observed:?} reason={}",
                                target.id, reason.label()
                            ))?;
                        }
                        // К препятствию могли подойти издалека, когда диалог был ещё недоступен.
                        if blocked_exit
                            && !contact_attempted
                            && self.city.is_some()
                            && updated.kind == 2
                            && !updated.attackable
                            && !self.dialog_only()
                            && distance_squared(origin, updated.position) > 150 * 150
                            && distance_squared(observed, updated.position) <= 150 * 150
                        {
                            let world = self.snapshot(stream, &mut Evidence::Idle)?;
                            if self.route_position != Some(observed) {
                                return Err(city::TARGET_LOST.into());
                            }
                            self.update_actors(&world, updated.id);
                            let mut contact = Candidate {
                                actor: updated,
                                preview: None,
                            };
                            contact_attempted = true;
                            let deadline = self.deadline;
                            let result = self.probe_before_walk(
                                stream,
                                observed,
                                &mut contact,
                                world.target_id,
                                record,
                            );
                            self.deadline = deadline;
                            if result? {
                                self.interaction_target = Some(updated.id);
                                return Ok(updated.id);
                            }
                        }
                        // Край модели может лежать за радиусом 30. В пункте 7
                        // только ответ NPC позволяет закончить такой шаг без обхода.
                        if reason == ReplanReason::ApproachSide
                            && source == WalkMode::Route
                            && self.city.is_none()
                            && !self.dialog_only()
                            && !contact_attempted
                            && updated.kind == 2
                            && !updated.attackable
                            && distance_squared(observed, updated.position) <= 80 * 80
                            && self.clear_to_target(observed, updated.position)?
                        {
                            contact_attempted = true;
                            self.route_position = Some(observed);
                            if self.try_dialog(
                                stream,
                                updated.id,
                                80,
                                Some(updated.position),
                                record,
                            )? {
                                self.interaction_target = Some(updated.id);
                                record(&format!(
                                    "event=route_contact_dialog target_id={}",
                                    updated.id
                                ))?;
                                return Ok(updated.id);
                            }
                        }
                        if ((blocked_exit && observed == leg.origin)
                            || (reason == ReplanReason::HeightCorrection
                                && observed[2].abs_diff(waypoint[2]) > 48))
                            && !retreated
                            && target_budget
                                .as_ref()
                                .is_none_or(|timer| timer.expired(Instant::now()).is_none())
                        {
                            if let Some(actual) =
                                self.retreat(stream, observed, waypoint, record)?
                            {
                                record(
                                    &self
                                        .navigator
                                        .as_mut()
                                        .unwrap()
                                        .avoid_after_retreat(observed),
                                )?;
                                position = actual;
                                target = updated;
                                trail = vec![actual];
                                retreated = true;
                                continue 'plan;
                            }
                        }
                        if counters.is_precise()
                            && reason == ReplanReason::TurnClearance
                            && updated.position == target.position
                            && local_repairs < 2
                        {
                            if let Some(nav) = self.navigator.as_mut() {
                                if let Some(tail) = nav.realign(observed, &waypoints[index..])? {
                                    local_repairs += 1;
                                    self.steering.repairs += 1;
                                    record(&format!("event=route_local_repair position={observed:?} waypoint={waypoint:?} remaining={}",tail.len()))?;
                                    alternate = Some(tail);
                                    position = observed;
                                    target = updated;
                                    continue 'plan;
                                }
                            }
                        }
                        if self.city.is_some()
                            && local_repairs < 2
                            && updated.position == target.position
                            && matches!(
                                reason,
                                ReplanReason::TurnClearance
                                    | ReplanReason::ActorBlocking
                                    | ReplanReason::HeightCorrection
                            )
                        {
                            if let Some(nav) = self.navigator.as_mut() {
                                let repair_started = Instant::now();
                                let repaired = nav.repair_tail(observed, &waypoints[index..])?;
                                let elapsed = repair_started.elapsed();
                                if let Some(timer) = &mut target_budget {
                                    timer.account_search(elapsed);
                                }
                                if let Some(path) = repaired {
                                    local_repairs += 1;
                                    self.steering.repairs += 1;
                                    record(&format!("event=route_tail_repaired position={observed:?} remaining={} elapsed_us={}", path.len(), elapsed.as_micros()))?;
                                    alternate = Some(path);
                                    position = observed;
                                    target = updated;
                                    continue 'plan;
                                }
                            }
                        }
                        // На обходе неподвижная цель может временно оказаться дальше
                        // радиуса выбора. Повторно ограничиваем только погоню за целью.
                        if reason == ReplanReason::TargetMoved {
                            sides = ApproachSides::default();
                            if self.city.is_some()
                                && distance_squared(observed, updated.position)
                                    > MAPPED_DISTANCE.pow(2)
                            {
                                return Err(city::TARGET_LOST.into());
                            }
                            check_distance(
                                distance_squared(observed, updated.position),
                                self.distance_limit(),
                            )?;
                        } else if reason == ReplanReason::ApproachSide && !self.dialog_only() {
                            let side = sides.exclude(observed, updated.position);
                            let nav = self
                                .navigator
                                .as_mut()
                                .ok_or("ERR-IG-034: смена стороны требует геодаты")?;
                            let route =
                                nav.alternate_approach(observed, updated.position, radius, sides)?;
                            record(&format!(
                                "event=approach_side target_id={} excluded={side} origin={observed:?} result={route:?}",
                                target.id
                            ))?;
                            alternate = match route {
                                Route::Found(points) if !points.is_empty() => Some(points),
                                Route::UnknownArea => {
                                    return Err("ERR-IG-034: нет геодаты для смены стороны".into())
                                }
                                _ => {
                                    return Err(NavFailure::Unreachable(format!(
                                        "ERR-IG-035: нет другого подхода к цели {}",
                                        target.id
                                    )))
                                }
                            };
                        } else if let Some(navigator) = &mut self.navigator {
                            if blocked_exit && retreated {
                                let repeated_sector = target.id == 0
                                    && radius == crate::navigation::SECTOR_RADIUS
                                    && navigator.repeated_stall(observed, target.position);
                                record(&navigator.avoid_after_retreat(observed))?;
                                if repeated_sector {
                                    // Не тратим бюджет узкого прохода на необязательный район.
                                    // Отход возможен только по проверенному отрезку со свежей позиции.
                                    let back = self.retreat(stream, observed, waypoint, record)?;
                                    record(&format!(
                                        "event=city_sector_obstructed reason=local_loop position={observed:?} retreat={}",
                                        back.is_some()
                                    ))?;
                                    return Err(NavFailure::Unreachable("ERR-IG-035: повторная остановка в том же месте на пути к району".into()));
                                }
                                record(&format!(
                                    "event=route_avoid_after_retry position={observed:?}"
                                ))?;
                            }
                            if blocked_exit && !navigator.block_exit(observed, waypoint)? {
                                return Err(NavFailure::Exhausted(format!(
                                    "ERR-IG-036: нет нового направления обхода из точки {observed:?}"
                                )));
                            }
                        }
                        // Пересчёт сверх бюджета участка не журналируем: цикл
                        // завершится той же ошибкой ERR-IG-036 на следующей итерации.
                        if counters.exhausted(budget) {
                            break 'plan;
                        }
                        record(&format!(
                            "event=route_replan target_id={} attempt={attempt} position={observed:?} reason={}",
                            target.id, reason.label()
                        ))?;
                        position = observed;
                        target = updated;
                        continue 'plan;
                    }
                }
            }
        }
        let (used, limit) = counters.usage(budget);
        Err(NavFailure::Exhausted(format!(
            "ERR-IG-036: маршрут к цели {} не пройден, попыток {attempt}, пересчётов участка {used} из {limit}",
            target.id
        )))
    }

    fn say_in_general_chat(
        &mut self,
        stream: &mut (impl Read + Write),
        mut record: impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        self.deadline = Instant::now() + CHAT_TIMEOUT;
        // Проверяем, что после подхода персонаж всё ещё в той же сцене.
        self.with_override(stream, &mut record, |run, io, _| {
            run.snapshot(io, &mut Evidence::Idle)
        })?;
        let mut payload = 0i32.to_le_bytes().to_vec(); // Общий чат.
        put_string(&mut payload, CHAT_TEXT)?;
        put_string(&mut payload, "")?; // Адресат нужен только для шёпота.
        record(&format!(
            "event=chat_requested channel=general text={CHAT_TEXT:?}"
        ))?;
        let mut evidence = Evidence::Chat { confirmed: false };
        self.command(stream, 4, &payload, &mut evidence)?;
        record("event=chat_ack channel=general")?;
        while !matches!(evidence, Evidence::Chat { confirmed: true }) {
            if self.steering.manual.interrupted() {
                self.wait_for_player(stream, &mut record)?;
            }
            if Instant::now() >= self.deadline {
                return Err("ERR-IG-025: сервер не подтвердил сообщение в общем чате".into());
            }
            self.snapshot(stream, &mut evidence)?;
            if !matches!(evidence, Evidence::Chat { confirmed: true }) {
                thread::sleep(POLL_INTERVAL);
            }
        }
        record("event=chat_confirmed channel=general")
    }

    fn next_seq(&mut self) -> Result<u32, String> {
        self.check_teleport()?;
        let now = Instant::now();
        if let Some(city) = &self.city {
            if city.expired(now) {
                return Err("ERR-IG-025: истёк час обхода города, обход не завершён".into());
            }
            if city.follow_expired(now) {
                return Err(city::TARGET_TIMEOUT.into());
            }
        }
        if now >= self.deadline {
            return Err(TIMEOUT.into());
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        Ok(seq)
    }

    // Сначала дочитываем ответ с тем же seq. Иначе после переноса
    // старый ответ будет принят за ответ на следующий запрос.
    fn check_teleport(&self) -> Result<(), String> {
        if let Some(event) = &self.steering.teleport {
            // Ожидаем только после получения полного ответа. Вне навигации
            // (например, при отправке чата) команду повторять нельзя.
            thread::sleep(event.pause.saturating_sub(event.received.elapsed()));
            return Err(city::TELEPORTED.into());
        }
        if self.steering.manual.interrupted() {
            return Err(manual::PAUSED.into());
        }
        Ok(())
    }

    fn resume_transfer(
        &mut self,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Position, String> {
        let Transfer {
            revision,
            from,
            point,
            pause,
            ..
        } = self.steering.teleport.take().ok_or(city::TELEPORTED)?;
        record(&format!(
            "event=route_teleport from={from:?} position={point:?} revision={revision} wait_ms={}",
            pause.as_millis()
        ))?;
        if distance_squared(from, point) > 4096 * 4096
            || self
                .city
                .as_ref()
                .is_some_and(|survey| !survey.bounds().contains(point))
        {
            return Err("ERR-IG-022: дальний телепорт, движение остановлено".into());
        }
        self.oldest_revision = self.oldest_revision.max(revision);
        self.route_position = None;
        self.snapshot_position = point;
        self.steering.calibration = arrival::Calibration::default();
        self.client_tick = None;
        self.client_report_at = None;
        self.interaction_target = None;
        self.deadline = Instant::now() + ACTION_TIMEOUT;
        self.steering.trail.disconnect();
        self.steering.local_motion = Default::default();
        self.steering.recovery.reset();
        self.steering.travel = None;
        if let Some(survey) = &mut self.city {
            survey.reset_escape();
            survey.after_transfer();
        }
        if let Some(nav) = &mut self.navigator {
            nav.clear_observations();
            nav.reset_obstacles();
        }
        record(&format!("event=route_teleport_replan position={point:?}"))?;
        Ok(point)
    }

    fn snapshot(
        &mut self,
        stream: &mut (impl Read + Write),
        evidence: &mut Evidence,
    ) -> Result<WorldSnapshot, String> {
        let mut recovering = false;
        let mut snapshot = loop {
            recovering |= std::mem::take(&mut self.world_lost);
            let seq = self.next_seq()?;
            let reply = request_with_events(
                stream,
                0x0052,
                0x0053,
                seq,
                &self.session_id.to_le_bytes(),
                |kind, event| self.receive(kind, event, evidence),
            )?;
            let extended = self
                .door_api
                .as_ref()
                .is_some_and(|api| api.doors_revision.is_some());
            let format = super::live_state::WorldFormat {
                doors_revision: extended,
                summon_kind: self.steering.summon_kind,
                ..Default::default()
            };
            let snapshot = decode_world(&reply, self.session_id, format)?;
            if snapshot.own.id != self.own_id
                || !snapshot.own_name.eq_ignore_ascii_case(&self.own_name)
                || snapshot.generation != self.generation
                || snapshot.revision < self.oldest_revision
                || snapshot.own.dead
            {
                return Err("ERR-IG-022: персонаж больше не готов действовать в этом мире".into());
            }
            self.oldest_revision = snapshot.revision;
            if let Some(api) = &mut self.door_api {
                api.observe_world(snapshot.revision, snapshot.doors_revision);
            }
            self.check_teleport()?;
            if self.world_lost {
                if recovering {
                    return Err(
                        "ERR-IG-023: повторная потеря событий BUSY при восстановлении мира".into(),
                    );
                }
                continue;
            }
            break snapshot;
        };
        if recovering {
            // Во время пропуска могли смениться положение или этаж.
            self.steering.trail.disconnect();
            self.steering.local_motion = LocalMotion::default();
            self.steering.recovery.reset();
            if let Some(nav) = self.navigator.as_mut() {
                nav.clear_observations();
            }
            self.sync_doors(stream, evidence, &mut |_| Ok(()))?;
            self.steering.world_resyncs += 1;
            if let Some(city) = &mut self.city {
                city.reset_motion();
                city.restore_access(self.navigator.as_ref().unwrap(), &mut |_| Ok(()))?;
            }
            // Снимок не является подтверждением движения. Для следующего
            // отрезка нужен новый отчёт, связанный с исходной командой.
            if let Evidence::Movement(motion) = evidence {
                motion.before_command = snapshot.revision;
                motion.actual = None;
                motion.destination = None;
                if let Some(client) = &mut motion.client {
                    client.report = None;
                    client.progress_anchor = None;
                }
            } else if self.client_tick.is_some() {
                return Err("ERR-IG-025: после потери событий позиция клиента неизвестна".into());
            }
        }
        // Локальная проекция для выбора целей, проверки радиуса и покрытия города.
        // Снимок обновляет окружающий мир, координаты Pawn берём из него только на входе.
        self.steering.world_position = snapshot.own.position;
        snapshot.own.position = self.route_position.unwrap_or(self.snapshot_position);
        if let Some(city) = &mut self.city {
            city.observe_progress(&snapshot);
            if matches!(evidence, Evidence::Movement(obs) if obs.client.is_some_and(|client| client.report.is_some()))
                && !self.steering.returning
                && self.steering.recovery.trap_origin().is_none()
                && city.yield_sector(&snapshot)
            {
                return Err(city::NPC_FOUND.into());
            }
        }
        Ok(snapshot)
    }

    fn command(
        &mut self,
        stream: &mut (impl Read + Write),
        kind: u16,
        fields: &[u8],
        evidence: &mut Evidence,
    ) -> Result<(), String> {
        let seq = self.next_seq()?;
        let mut command = self.session_id.to_le_bytes().to_vec();
        command.extend(seq.to_le_bytes());
        command.extend(kind.to_le_bytes());
        command.extend(fields);
        let reply = request_with_events(stream, 0x0030, 0x0031, seq, &command, |kind, event| {
            self.receive(kind, event, evidence)
        })?;
        let mut reply = reply.as_slice();
        let session_id = u32::from_le_bytes(take(&mut reply)?);
        let command_id = u32::from_le_bytes(take(&mut reply)?);
        let status = u32::from_le_bytes(take(&mut reply)?);
        take_string(&mut reply)?; // Не пересылаем произвольный текст агента.
        if !reply.is_empty() || session_id != self.session_id || command_id != seq {
            return Err(INVALID_FRAME.into());
        }
        // Уже отправленное сообщение нельзя повторять после ручного движения.
        if kind != 4 || self.steering.teleport.is_some() {
            self.check_teleport()?;
        }
        if status != 0 {
            return Err(format!(
                "ERR-IG-022: сервис IG отклонил команду {kind}, status={status}"
            ));
        }
        Ok(())
    }

    fn observe(&mut self, mut payload: &[u8], evidence: &mut Evidence) -> Result<(), String> {
        if u32::from_le_bytes(take(&mut payload)?) != self.session_id {
            return Ok(());
        }
        let revision = u32::from_le_bytes(take(&mut payload)?);
        let event = u16::from_le_bytes(take(&mut payload)?);
        match event {
            3 => {
                let status = u32::from_le_bytes(take(&mut payload)?);
                return Err(format!(
                    "ERR-IG-023: ошибка сервиса IG во время сценария, status={status}"
                ));
            }
            1 if revision > self.oldest_revision && take::<1>(&mut payload)? != [3] => {
                return Err("ERR-IG-023: персонаж вышел из мира".into());
            }
            2 => {}
            8..=10 => {
                let command = if event == 8 {
                    Some(u32::from_le_bytes(take(&mut payload)?))
                } else {
                    None
                };
                let generation = u32::from_le_bytes(take(&mut payload)?);
                let object = u32::from_le_bytes(take(&mut payload)?);
                let tick = u64::from_le_bytes(take(&mut payload)?);
                if generation != self.generation || object != self.own_id {
                    return Ok(());
                }
                if event == 9 && payload.first() == Some(&0) {
                    take::<1>(&mut payload)?;
                    let destination = read_position(&mut payload)?;
                    let origin = read_position(&mut payload)?;
                    if !payload.is_empty() {
                        return Err(INVALID_FRAME.into());
                    }
                    self.steering
                        .manual
                        .observe(tick, origin, destination, Instant::now());
                    return Ok(());
                }
                if self.steering.manual.active() && matches!(evidence, Evidence::Movement(_)) {
                    *evidence = Evidence::Idle;
                }
                if event == 10 && self.client_tick.is_some_and(|last| tick < last) {
                    return Ok(());
                }

                let position = match evidence {
                    Evidence::Movement(observation) => {
                        observation.returning = self.steering.returning;
                        let Some(client) = &mut observation.client else {
                            return Ok(());
                        };
                        if command.is_some_and(|id| id != client.command_id) {
                            return Ok(());
                        }
                        let prior = client.report;
                        let first_send = event == 9 && client.observed_tick.is_none();
                        client.observe(event, tick, payload)?;
                        if first_send && client.observed_tick.is_some() {
                            observation.destination = None;
                            observation.actual = None;
                        }
                        if event != 10 {
                            return Ok(());
                        }
                        let Some((_, point)) = client.report.filter(|(time, _)| *time == tick)
                        else {
                            return Ok(());
                        };
                        if self.navigator.is_some() {
                            self.steering.trail.enqueue(*client, prior);
                        }
                        point
                    }
                    // Между командами, например при выборе NPC, клиент может уточнить позицию.
                    // Этот отчёт обновляет начало пути, но не подтверждает будущий отрезок.
                    _ if event == 10 => {
                        let point = read_position(&mut payload)?;
                        take::<4>(&mut payload)?;
                        if !payload.is_empty() {
                            return Err(INVALID_FRAME.into());
                        }
                        point
                    }
                    _ => return Ok(()),
                };
                self.steering.trail.sample(tick, position);
                if self.client_tick < Some(tick) {
                    self.client_report_at = Some(Instant::now());
                }
                self.client_tick = Some(tick);
                self.route_position = Some(position);
                return Ok(());
            }
            _ => return Ok(()),
        }
        let kind = u16::from_le_bytes(take(&mut payload)?);
        if self.steering.summon_kind && matches!(kind, 3 | 8) {
            let (id, value) = if kind == 3 {
                let (actor, _, value) = read_actor(&mut payload, true)?;
                (actor.id, Some(value))
            } else {
                (u32::from_le_bytes(take(&mut payload)?), None)
            };
            if !payload.is_empty() {
                return Err(INVALID_FRAME.into());
            }
            if let Some(city) = &mut self.city {
                city.observe_summon_event(id, value, revision);
            }
            return Ok(());
        }
        if kind == 32 && matches!(evidence, Evidence::Selection { approach: None, .. }) {
            return Ok(());
        }
        // Разрыв цепочки выбора делает неоднозначной даже страницу,
        // доставленную до следующего снимка.
        if matches!(kind, 14 | 15 | 28) {
            let own = kind == 28 || u32::from_le_bytes(take(&mut payload)?) == self.own_id;
            if own {
                let selected = if kind == 15 {
                    0
                } else {
                    u32::from_le_bytes(take(&mut payload)?)
                };
                // При смене NPC сервер может сначала снять прежнюю цель.
                // После первого ответа цепочка выбора снова должна быть непрерывной.
                if let Evidence::Dialog {
                    before,
                    release_previous,
                    approach,
                    opened,
                    linked,
                    ..
                } = evidence
                {
                    if revision > *before
                        && std::mem::take(release_previous)
                        && kind == 15
                        && approach.is_none()
                        && opened.is_none()
                        && linked.is_none()
                    {
                        *before = revision;
                        return Ok(());
                    }
                }
                if let Evidence::Selection { target, before, .. }
                | Evidence::Dialog { target, before, .. } = evidence
                {
                    if revision > *before && selected != *target {
                        *evidence = Evidence::Idle;
                    }
                }
            }
            return Ok(());
        }
        if kind == 7 {
            let actor = u32::from_le_bytes(take(&mut payload)?);
            let point = read_position(&mut payload)?;
            if !payload.is_empty() {
                return Err(INVALID_FRAME.into());
            }
            if actor == self.own_id
                && revision > self.oldest_revision
                && self
                    .steering
                    .teleport
                    .as_ref()
                    .is_none_or(|last| revision > last.revision)
            {
                let from = self.route_position.unwrap_or(self.snapshot_position);
                self.steering.teleport = Some(Transfer::new(revision, from, point));
                *evidence = Evidence::Idle;
            }
            return Ok(());
        }
        match (kind, &mut *evidence) {
            (
                26,
                Evidence::Selection {
                    target,
                    before,
                    approach,
                    dialog,
                    linked,
                }
                | Evidence::Dialog {
                    target,
                    before,
                    approach,
                    opened: dialog,
                    linked,
                    ..
                },
            ) if revision > *before => {
                let actor = u32::from_le_bytes(take(&mut payload)?);
                let id = u32::from_le_bytes(take(&mut payload)?);
                take::<4>(&mut payload)?;
                read_position(&mut payload)?;
                if !payload.is_empty() {
                    return Err(INVALID_FRAME.into());
                }
                if actor == self.own_id {
                    if id != *target {
                        *evidence = Evidence::Idle;
                    } else {
                        *approach = Some(revision);
                        *dialog = None;
                        *linked = None;
                    }
                }
            }
            (
                32,
                Evidence::Selection {
                    target,
                    before,
                    approach,
                    dialog,
                    linked,
                }
                | Evidence::Dialog {
                    target,
                    before,
                    approach,
                    opened: dialog,
                    linked,
                    ..
                },
            ) if revision > *before && approach.is_none_or(|start| revision > start) => {
                let id = u32::from_le_bytes(take(&mut payload)?);
                skip_dialog_text(&mut payload)?;
                let count = u16::from_le_bytes(take(&mut payload)?);
                for _ in 0..count {
                    skip_dialog_text(&mut payload)?;
                }
                if !payload.is_empty() {
                    return Err(INVALID_FRAME.into());
                }
                let direct = id == *target;
                let paired = approach.is_some();
                *linked = (!direct && paired).then_some((revision, id));
                *dialog = direct.then_some(revision);
            }
            (1 | 2, Evidence::Movement(observation)) => {
                let (actor, _, _) = read_actor(&mut payload, self.steering.summon_kind)?;
                if !payload.is_empty() {
                    return Err(INVALID_FRAME.into());
                }
                if actor.id == self.own_id && !actor.dead && observation.accept(revision) {
                    let source = if kind == 1 {
                        "CharacterInfo"
                    } else {
                        "UserInfo"
                    };
                    observation.actual = Some((source, actor.position));
                }
            }
            (5, Evidence::Movement(observation))
                if u32::from_le_bytes(take(&mut payload)?) == self.own_id =>
            {
                let destination = read_position(&mut payload)?;
                if observation.accept(revision) {
                    observation.destination = Some(destination);
                    observation.actual = None;
                }
            }
            (6 | 25, Evidence::Movement(observation)) => {
                let actor = u32::from_le_bytes(take(&mut payload)?);
                let position = read_position(&mut payload)?;
                take::<4>(&mut payload)?; // heading.
                if !payload.is_empty() {
                    return Err(INVALID_FRAME.into());
                }
                if actor == self.own_id && observation.accept(revision) {
                    let source = if kind == 6 {
                        "Stopped"
                    } else {
                        "PositionValidated"
                    };
                    observation.actual = Some((source, position));
                }
            }

            (18, Evidence::Chat { confirmed }) if revision > self.oldest_revision => {
                let actor = u32::from_le_bytes(take(&mut payload)?);
                let channel = i32::from_le_bytes(take(&mut payload)?);
                take_string(&mut payload)?; // Имя отправителя не нужно для сопоставления.
                let text = take_string(&mut payload)?;
                if !payload.is_empty() {
                    return Err(INVALID_FRAME.into());
                }
                if actor == self.own_id && channel == 0 && text == CHAT_TEXT {
                    *confirmed = true;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
