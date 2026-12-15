#[cfg(test)]
use super::live_state::world_snapshot;
use super::live_state::{
    decode_world, read_actor, request_with_events, ActorSummary, WorldSnapshot,
};
use super::protocol::{put_string, take, take_string, Session, INVALID_FRAME};
use crate::navigation::{ApproachSides, Navigator, Passage, Route, LEG_TIMEOUT_PREFIX};
use crate::world::{distance_squared, Position};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

#[path = "traffic.rs"]
mod traffic;

#[path = "door_sync.rs"]
mod door_sync;

#[path = "city.rs"]
pub(super) mod city;
#[path = "recovery.rs"]
mod recovery;
#[path = "trail.rs"]
mod trail;
use recovery::NavFailure;
#[cfg(test)]
#[path = "navigation_replay.rs"]
mod navigation_replay;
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
const MAX_TURN_DISTANCE: u32 = 224;
const LEG_TOLERANCE_SQUARED: u128 = (LEG_TOLERANCE as u128) * (LEG_TOLERANCE as u128);
/// Застревание подтверждают только новые наблюдения без приближения к точке.
const LEG_STALL: Duration = Duration::from_millis(1500);
const MAX_REPORT_PAUSE: Duration = Duration::from_secs(5);
const NPC_NEIGHBORHOOD: u128 = 256 * 256;
const LEG_START_TIMEOUT: Duration = Duration::from_secs(5);
// В 0.2.45 после подтверждённой отправки первый отчёт пришёл через 32 секунды.
const FIRST_REPORT_TIMEOUT: Duration = Duration::from_secs(45);
/// Сколько раз маршрут пересчитывается от фактической точки остановки.
const MAX_REPLANS: u32 = 3;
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
    run.approach(stream, radius, None, record).map(|_| ())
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
    let id = run.approach(stream, radius, None, &mut record)?;
    let opened = run.interaction_target == Some(id)
        || run.try_dialog(stream, id, radius, None, &mut record)?;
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
        let target = run.approach(stream, radius, Some(&visited), &mut record)?;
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
        let mut navigator = Navigator::new(&path);
        navigator.database = Some(db);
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

fn obstacles(world: &WorldSnapshot, target_id: u32) -> impl Iterator<Item = Position> + '_ {
    world
        .actors
        .iter()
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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ReplanReason {
    SectorEdge,
    TargetMoved,
    ActorBlocking,
    TurnClearance,
    ApproachSide,
    LegTimeout,
    HeightCorrection,

    BlockedArea(Position),
    NoProgress,
    PassageRejected,
}

const PRECISE_REPLANS: u32 = 64;

#[derive(Default)]
struct ReplanBudget {
    ordinary: u32,
    precise: u32,
    in_passage: bool,
}

impl ReplanBudget {
    fn enter_leg(&mut self, precise: bool) {
        if !precise {
            self.precise = 0;
        }
        self.in_passage = precise;
    }

    fn usage(&self, ordinary_limit: u32) -> (u32, u32) {
        if self.in_passage {
            (self.precise, PRECISE_REPLANS)
        } else {
            (self.ordinary, ordinary_limit)
        }
    }

    fn exhausted(&self, ordinary_limit: u32) -> bool {
        let (used, limit) = self.usage(ordinary_limit);
        used >= limit
    }

    fn charge(&mut self, ordinary_limit: u32) -> bool {
        if self.exhausted(ordinary_limit) {
            return false;
        }
        if self.in_passage {
            self.precise += 1;
        } else {
            self.ordinary += 1;
        }
        true
    }
}

impl ReplanReason {
    fn budget(self) -> u32 {
        match self {
            Self::ActorBlocking => 5,
            Self::TurnClearance
            | Self::ApproachSide
            | Self::HeightCorrection
            | Self::BlockedArea(_)
            | Self::NoProgress => 6,
            Self::PassageRejected => 10,
            Self::TargetMoved | Self::LegTimeout | Self::SectorEdge => MAX_REPLANS,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::SectorEdge => "sector_edge",
            Self::TargetMoved => "target_moved",
            Self::ActorBlocking => "actor_blocking",
            Self::TurnClearance => "turn_clearance",
            Self::ApproachSide => "approach_side",
            Self::LegTimeout => "leg_timeout",
            Self::HeightCorrection => "height_correction",

            Self::BlockedArea(_) => "blocked_area",
            Self::NoProgress => "no_progress",
            Self::PassageRejected => "passage_rejected",
        }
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

    fn fresh_sample(&self, previous: Option<Self>) -> Option<(&'static str, Position)> {
        let (tick, position) = self.client?.report?;
        let last = previous.and_then(|old| old.client?.report);
        ClientMovement::is_new_report(last, tick, position).then_some((CLIENT_REPORT, position))
    }

    fn new(revision: u32) -> Self {
        Self {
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
            nav.doors = crate::doors::Doors::load(
                &crate::geodata::directory(&root)?,
                &run,
                session.id,
                session.pid,
                record,
            )?;
            if api {
                door_api = Some(door_sync::DoorSync::new(initial.doors_revision));
                record("event=door_source_ready source=ig_api")?;
            } else {
                record("event=door_api_unavailable fallback=session_log")?;
                nav.doors.poll(record)?;
            }
        }
        Ok(Self {
            steering: Steering::default(),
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
            nav.doors.poll(record)?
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

    fn distance_limit(&self) -> u128 {
        if self.navigator.is_some() {
            MAPPED_DISTANCE
        } else {
            DIRECT_DISTANCE
        }
    }

    fn nearest_reachable(
        &mut self,
        world: &WorldSnapshot,
        radius: u32,
        visited: Option<&[u32]>,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Option<Candidate>, String> {
        let origin = self.route_position.unwrap_or(world.own.position);
        let limit = self.distance_limit();
        let mut candidates = Vec::new();
        for &actor in &world.actors {
            if actor.id == world.own.id
                || actor.id == 0
                || actor.dead
                || !matches!(actor.kind, 1 | 2)
                || (self.navigator.is_some() && visited.is_none() && actor.kind != 2)
            {
                continue;
            }
            let squared = distance_squared(origin, actor.position);
            if visited.is_some_and(|ids| {
                ids.contains(&actor.id)
                    || squared <= u128::from(radius).pow(2)
                    || squared > limit.pow(2)
            }) {
                continue;
            }
            candidates.push((squared, actor));
        }
        let key = |(squared, actor): &(u128, ActorSummary)| (*squared, actor.id);
        if self.navigator.is_none() {
            return Ok(candidates
                .into_iter()
                .min_by_key(key)
                .map(|(_, actor)| Candidate {
                    actor,
                    preview: None,
                }));
        }

        candidates.sort_unstable_by_key(key);
        let mut isolated = Vec::new();
        for (squared, actor) in candidates {
            if squared > limit.pow(2) {
                if isolated.is_empty() {
                    check_distance(squared, limit)?;
                }
                break;
            }
            if Instant::now() >= self.deadline {
                return Err(TIMEOUT.into());
            }
            self.update_actors(world, actor.id);
            if let Some(points) = self.search_route(origin, actor, radius, 0, true, record)? {
                return Ok(Some(Candidate {
                    actor,
                    preview: Some(points),
                }));
            }
            isolated.push(actor);
            record(&format!(
                "event=target_skipped target_id={} distance_squared={squared} reason=unreachable",
                actor.id
            ))?;
        }
        let skipped = isolated.len();
        // Сначала исчерпываем обычные маршруты, включая более дальние цели.
        for actor in isolated {
            if Instant::now() >= self.deadline {
                return Err(TIMEOUT.into());
            }
            self.update_actors(world, actor.id);
            if let Some(points) = self.search_route(origin, actor, radius, 1, true, record)? {
                return Ok(Some(Candidate {
                    actor,
                    preview: Some(points),
                }));
            }
        }
        if skipped > 0 {
            return Err(format!(
                "ERR-IG-035: нет достижимой цели в пределах {limit} единиц, проверено целей: {skipped}"
            ));
        }
        Ok(None)
    }

    fn approach(
        &mut self,
        stream: &mut (impl Read + Write),
        radius: u32,
        visited: Option<&[u32]>,
        mut record: impl FnMut(&str) -> Result<(), String>,
    ) -> Result<u32, String> {
        loop {
            let result = self.approach_once(stream, radius, visited, &mut record);
            if !matches!(&result, Err(error) if error == city::TELEPORTED) {
                return result;
            }
            self.resume_transfer(&mut record)?;
        }
    }

    fn approach_once(
        &mut self,
        stream: &mut (impl Read + Write),
        radius: u32,
        visited: Option<&[u32]>,
        mut record: impl FnMut(&str) -> Result<(), String>,
    ) -> Result<u32, String> {
        self.deadline = Instant::now() + ACTION_TIMEOUT;

        self.interaction_target = None;
        let radius_squared = u128::from(radius).pow(2);
        if let Some(navigator) = self.navigator.as_mut() {
            navigator.reset_obstacles();
        }
        // Даём сцене короткое время на первичное появление объектов после InGame.
        thread::sleep(POLL_INTERVAL);
        let (world, mut candidate) = loop {
            let world = self.snapshot(stream, &mut Evidence::Idle)?;
            self.refresh_doors(
                stream,
                &mut Evidence::Idle,
                self.route_position.unwrap_or(world.own.position),
                &mut record,
            )?;
            if let Some(target) = self.nearest_reachable(&world, radius, visited, &mut record)? {
                break (world, target);
            }
            thread::sleep(POLL_INTERVAL);
        };
        let target = candidate.actor;
        let squared = distance_squared(
            self.route_position.unwrap_or(world.own.position),
            target.position,
        );
        record(&format!(
            "event=nearest_target own_id={} target_id={} distance_squared={squared} revision={}",
            world.own.id, target.id, world.revision
        ))?;
        check_distance(squared, self.distance_limit())?;
        let mut selection =
            if self.navigator.is_some() && target.kind == 2 && world.target_id != target.id {
                Evidence::Selection {
                    target: target.id,
                    before: world.revision,
                    approach: None,
                    dialog: None,
                    linked: None,
                }
            } else {
                Evidence::Idle
            };
        let selection_started = Instant::now();
        if world.target_id != target.id {
            self.command(stream, 6, &target.id.to_le_bytes(), &mut selection)?;
        }
        let selected = loop {
            let snapshot = self.snapshot(stream, &mut selection)?;
            if self.refresh_doors(
                stream,
                &mut selection,
                self.route_position.unwrap_or(snapshot.own.position),
                &mut record,
            )? {
                candidate.check_preview_doors(
                    self.navigator.as_ref(),
                    self.route_position.unwrap_or(snapshot.own.position),
                );
            }
            if let Some((revision, correlation)) = selection.confirmed_dialog(&snapshot) {
                if !target.attackable {
                    candidate.confirm(&world, &snapshot)?;
                    if candidate.actor.kind != 2 || candidate.actor.attackable {
                        return Err("ERR-IG-022: изменился тип цели диалога".into());
                    }
                    self.interaction_target = Some(target.id);
                    self.steering
                        .dialogs
                        .push(selection_started.elapsed().as_micros() as u64);
                    record(&format!(
                        "event=npc_interaction_confirmed id={} revision={revision} correlation={correlation}",
                        target.id
                    ))?;

                    return Ok(target.id);
                }
            }
            if snapshot.target_id == target.id {
                candidate.confirm(&world, &snapshot)?;
                record(&format!("event=target_confirmed id={}", target.id))?;
                break snapshot;
            }
            let current = current_target(&snapshot, target.id)?;
            // Рядом с NPC запрос выбора может не дать ни выделения, ни диалога.
            // Такой снимок допускает только проверку близости, без новой команды.
            if self.navigator.is_some()
                && visited.is_none()
                && snapshot.target_id == 0
                && current.kind == 2
                && selection_started.elapsed() >= DIALOG_WAIT
                && distance_squared(snapshot.own.position, current.position) <= radius_squared
                && self.clear_to_target(snapshot.own.position, current.position)?
            {
                candidate.confirm(&world, &snapshot)?;
                break snapshot;
            }
            thread::sleep(POLL_INTERVAL);
        };
        let target = candidate.actor;
        let origin = self.route_position.unwrap_or(selected.own.position);
        let source = if visited.is_some() {
            WalkMode::Route
        } else {
            WalkMode::Single
        };
        if candidate.preview.is_none() {
            self.update_actors(&selected, target.id);
        }
        if self.probe_before_walk(
            stream,
            origin,
            &mut candidate,
            selected.target_id,
            &mut record,
        )? {
            self.interaction_target = Some(target.id);
            return Ok(target.id);
        }
        if self.dialog_only() {
            if target.kind != 2 || target.attackable || selected.target_id != target.id {
                return Err("ERR-IG-022: не подтверждён выбор мирного NPC".into());
            }
            if candidate
                .preview
                .as_ref()
                .is_none_or(|path| !path.is_empty())
            {
                self.navigate(stream, origin, candidate, radius, source, &mut record)?;
            }
            if !self.counter_dialog(stream, target.id, radius, source, &mut record)? {
                return Err("ERR-IG-035: NPC за препятствием не подтвердил диалог".into());
            }
            self.interaction_target = Some(target.id);
            return Ok(target.id);
        }
        let destination = target.position;
        let squared = distance_squared(origin, destination);
        if squared <= radius_squared && self.clear_to_target(origin, destination)? {
            if visited.is_some() {
                return Err("ERR-IG-022: цель оказалась в радиусе до команды движения".into());
            }
            record(&format!(
                "event=approach_confirmed target_id={} distance_squared={squared} radius={radius} moved=false",
                target.id
            ))?;
            return Ok(target.id);
        }
        check_distance(squared, self.distance_limit())?;

        self.navigate(stream, origin, candidate, radius, source, &mut record)
            .map_err(String::from)
    }

    fn dialog_only(&self) -> bool {
        self.navigator
            .as_ref()
            .is_some_and(|nav| nav.dialog_goal.is_some())
    }

    fn counter_dialog(
        &mut self,
        stream: &mut (impl Read + Write),
        id: u32,
        radius: u32,
        source: WalkMode,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<bool, NavFailure> {
        if self.try_dialog(stream, id, radius, None, record)? {
            return Ok(true);
        }
        self.deadline = Instant::now() + ACTION_TIMEOUT;
        let world = self.snapshot(stream, &mut Evidence::Idle)?;
        let Ok(actor) = current_target(&world, id) else {
            return Ok(false);
        };
        let from = self.route_position.unwrap_or(world.own.position);
        self.update_actors(&world, id);
        self.refresh_doors(stream, &mut Evidence::Idle, from, record)?;
        let nav = self.navigator.as_mut().unwrap();
        if actor.kind != 2
            || actor.attackable
            || world.target_id != id
            || !nav.can_request_dialog(from, actor.position)?
        {
            return Ok(false);
        }
        let Route::Found(points) = nav.dialog_approach(from, actor.position, true)? else {
            return Ok(false);
        };
        record(&format!(
            "event=npc_dialog_retry target_id={id} origin={from:?} stand={:?}",
            points.last().unwrap_or(&from)
        ))?;
        let candidate = Candidate {
            actor,
            preview: Some(points),
        };
        self.navigate(stream, from, candidate, radius, source, record)?;
        self.try_dialog(stream, id, radius, None, record)
            .map_err(Into::into)
    }

    fn try_dialog(
        &mut self,
        stream: &mut (impl Read + Write),
        id: u32,
        radius: u32,
        contact_target: Option<Position>,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<bool, String> {
        // В 0.2.73 ответ на один Action приходил с задержкой до 8,75 с.
        // Увеличиваем только предел финального ожидания, без повторного Action.
        let dialog_wait = if self.city.is_some() && contact_target.is_none() {
            Duration::from_millis(9500)
        } else {
            DIALOG_WAIT
        };
        let mut delayed = false;
        if contact_target.is_none() {
            self.deadline = Instant::now() + dialog_wait + POLL_INTERVAL * 2;
        }
        let mut position = self.route_position.unwrap_or(self.snapshot_position);
        let mut previous = self.snapshot_position;
        let mut world = self.snapshot(stream, &mut Evidence::Idle)?;
        let prior_selection = world.target_id;
        let mut evidence = Evidence::Idle;
        let mut requested = false;
        let mut started = Instant::now();
        loop {
            let npc = match current_target(&world, id) {
                Err(_) if self.city.is_some() => return Err(city::TARGET_LOST.into()),
                result => result?,
            };
            if self
                .city
                .as_ref()
                .is_some_and(|city| !city.bounds.contains(npc.position) || npc.kind != 2)
            {
                return Err(city::TARGET_LOST.into());
            }
            let previous_target = self.city.is_some() && world.target_id == prior_selection;
            if npc.kind != 2 || (world.target_id != 0 && world.target_id != id && !previous_target)
            {
                return Err("ERR-IG-022: цель изменилась во время взаимодействия".into());
            }
            if let Some((revision, correlation)) = evidence
                .confirmed_dialog(&world)
                .filter(|_| !npc.attackable)
            {
                self.steering
                    .dialogs
                    .push(started.elapsed().as_micros() as u64);
                record(&format!("event=npc_dialog_confirmed target_id={id} revision={revision} correlation={correlation} elapsed_us={}",started.elapsed().as_micros()))?;

                return Ok(true);
            }
            // Повтор старого снимка не заменяет свежий отчёт клиента.
            if world.own.position != previous {
                position = world.own.position;
                previous = position;
            }
            if let Some(expected) = contact_target {
                if npc.position != expected
                    || Some(position) != self.route_position
                    || world.target_id != id
                {
                    if self.city.is_some() {
                        return Err(city::TARGET_LOST.into());
                    }
                    return Err("ERR-IG-022: изменились условия подхода к NPC".into());
                }
            }
            if !requested {
                self.check_crossing(position, npc.position);
            }
            self.refresh_doors(stream, &mut evidence, position, record)?;
            if self
                .navigator
                .as_ref()
                .is_some_and(|nav| !nav.doors.clear(position, npc.position))
            {
                // Для обычного подхода Ok(false) разрешает зачёт по близости.
                // После закрытия двери такой зачёт невозможен.
                return Err(DOOR_BLOCKED.into());
            }
            let dialog_only = self.dialog_only();
            let allowed = if dialog_only {
                self.update_actors(&world, id);
                world.target_id == id
                    && !npc.attackable
                    && self
                        .navigator
                        .as_mut()
                        .unwrap()
                        .can_request_dialog(position, npc.position)?
            } else {
                distance_squared(position, npc.position) <= u128::from(radius).pow(2)
                    && self.clear_to_target(position, npc.position)?
            };
            if !allowed {
                if self.city.is_some() {
                    return Err(city::TARGET_LOST.into());
                }
                return Err("ERR-IG-022: NPC вышел из зоны подхода или проход закрыт".into());
            }
            if requested
                && !delayed
                && started.elapsed() >= DIALOG_WAIT
                && dialog_wait > DIALOG_WAIT
            {
                record(&format!(
                    "event=npc_dialog_pending target_id={id} selected={} limit_ms={}",
                    world.target_id,
                    dialog_wait.as_millis()
                ))?;
                delayed = true;
            }
            if npc.attackable
                || requested && started.elapsed() >= dialog_wait
                || world.target_id == 0 && !requested && self.city.is_none()
            {
                if contact_target.is_some() {
                    self.update_actors(&world, id);
                    record(&format!("event=route_contact_unconfirmed target_id={id}"))?;
                    return Ok(false);
                }
                if dialog_only {
                    record(&format!(
                        "event=npc_dialog_unconfirmed target_id={id} position={position:?}"
                    ))?;
                    return Ok(false);
                }
                let reason = if npc.attackable {
                    "attackable"
                } else if !requested {
                    "no_selection"
                } else {
                    "no_dialog"
                };
                record(&format!(
                    "event=npc_proximity_confirmed target_id={id} reason={reason} distance_squared={} radius={radius}",
                    distance_squared(position, npc.position)
                ))?;
                return Ok(false);
            }
            if !requested {
                let mut fields = id.to_le_bytes().to_vec();
                fields.extend(0u32.to_le_bytes());
                record(&format!(
                    "event=npc_dialog_requested target_id={id} selected={} limit_ms={}",
                    world.target_id,
                    dialog_wait.as_millis()
                ))?;
                evidence = Evidence::Dialog {
                    target: id,
                    before: world.revision,
                    approach: None,
                    linked: None,
                    opened: None,
                };
                started = Instant::now();
                self.command(stream, 3, &fields, &mut evidence)?;
                requested = true;
            } else {
                // Частые проверки нужны только в начале ожидания ответа NPC.
                thread::sleep(if started.elapsed() < Duration::from_millis(500) {
                    Duration::from_millis(25)
                } else {
                    POLL_INTERVAL
                });
            }
            world = self.snapshot(stream, &mut evidence)?;
        }
    }

    fn update_actors(&mut self, snapshot: &WorldSnapshot, target_id: u32) {
        if let Some(navigator) = &mut self.navigator {
            navigator.update_actors(obstacles(snapshot, target_id));
        }
    }

    fn clear_to_target(&mut self, from: Position, to: Position) -> Result<bool, String> {
        match self.navigator.as_mut() {
            Some(navigator) => navigator.clear_to_target(from, to),
            None => Ok(true),
        }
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
        let initial_exit = self.city.as_ref().and_then(|survey| survey.initial_exit);
        if selecting {
            navigator.dialog_goal = None;
            navigator.doors.blocked.set(None);
        }
        let mut route = if let Some((npc, stand)) = navigator.dialog_goal {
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
            && navigator.doors.blocked.get().is_none()
            && (attempt > 0 || !navigator.has_start_layer(target.position)?)
        {
            route = navigator.dialog_approach(position, target.position, false)?;
            if let Some((_, stand)) = navigator.dialog_goal {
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
        let mut target_budget =
            (self.city.is_some() && (candidate.actor.id != 0 || sector)).then(|| {
                let mut timer = city::TargetBudget::new(origin, candidate.actor.position, started);
                timer.sector = sector;
                timer
            });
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
            .is_some_and(|city| city.initial_exit.is_some())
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
                    if precise != counters.in_passage {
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
                let outcome =
                    self.walk_leg(stream, &leg, target, radius, Some(&mut corrections), record)?;
                if let Some(timer) = &mut target_budget {
                    match &outcome {
                        LegOutcome::Turn(turn) => {
                            let crossed = self
                                .navigator
                                .as_ref()
                                .is_some_and(|nav| nav.passage_to(waypoint).is_some());
                            timer.observe(*turn, crossed, Instant::now());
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
                            if nav.passage_to(waypoint).is_none() && nav.dialog_goal.is_none() {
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
                        if !counters.in_passage {
                            budget = budget.max(reason.budget());
                        }
                        trail = vec![observed];
                        if self.city.is_some()
                            && !self.navigator.as_mut().unwrap().has_start_layer(observed)?
                        {
                            if self.city.as_ref().unwrap().trace_return.is_none() {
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
                        if counters.in_passage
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

    fn leave_trap(
        &mut self,
        stream: &mut (impl Read + Write),
        origin: Position,
        axis: usize,
        target: ActorSummary,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Position, String> {
        let attempts = self.steering.local_motion.tried.len();
        record(&format!(
            "event=route_trap_detected origin={origin:?} axis={axis} attempts={attempts}"
        ))?;
        if attempts >= 2 || self.steering.recovery.repeating(origin) {
            record("event=route_escape_failed reason=limit")?;
            return self.return_or_step(stream, origin, record);
        }
        self.refresh_doors(stream, &mut Evidence::Idle, origin, record)?;
        let nav = self.navigator.as_mut().unwrap();
        // На время отхода даже выбранная цель остаётся физическим препятствием.
        let occupied = (target.id != 0).then_some(target.position);
        let motion = &self.steering.local_motion;
        let mut candidate = nav.lateral_exit(origin, axis, &motion.tried, occupied)?;
        // Если Pawn совсем не сдвинулся, направление неудачной команды
        // не определяет ось прохода. Проверяем вторую ось до отправки команды.
        if candidate.is_none() && motion.span == [0, 0] {
            candidate = nav.lateral_exit(origin, 1 - axis, &motion.tried, occupied)?;
        }
        if let Some(point) = candidate {
            self.steering.local_motion.tried.push(point);
        }
        record(&format!(
            "event=route_escape_attempt origin={origin:?} exit={candidate:?} target_id={}",
            target.id
        ))?;
        let actual = match self.recover(stream, origin, candidate, None, record) {
            Ok(actual) => actual,
            Err(error) if error == TRAPPED => return Err(error),
            Err(error) => {
                record("event=route_escape_failed reason=unconfirmed")?;
                return Err(error);
            }
        };
        let nav = self.navigator.as_mut().unwrap();
        if actual[..2] == origin[..2]
            || actual[2].abs_diff(origin[2]) > 32
            || nav.trail_floor(actual)?.is_none()
        {
            record("event=route_escape_failed reason=wrong_floor")?;
            return Err(TRAPPED.into());
        }
        record(&nav.avoid_after_retreat(origin))?;
        self.route_position = Some(actual);

        self.steering.recoveries += 1;
        record(&format!(
            "event=route_escape_confirmed origin={origin:?} position={actual:?}"
        ))?;
        Ok(actual)
    }

    fn recover_threshold(
        &mut self,
        stream: &mut (impl Read + Write),
        position: Position,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Position, String> {
        record(&format!("event=city_origin_lost position={position:?}"))?;
        self.steering
            .recovery
            .begin(position, "floor_lost", record)?;
        let episode = self.steering.recovery.id();
        let survey = self.city.as_mut().unwrap();
        let nav = self.navigator.as_mut().unwrap();
        let floor = nav.nearest_height(position)?;
        record(&format!(
            "event=city_floor_check position={position:?} floor={floor:?} episode={episode} tick={:?} trace={:?}", self.client_tick,
            survey.trace_return
        ))?;
        if let Some(back) = survey.threshold_return(position, nav)? {
            if nav.passage_to(back).is_none() {
                survey.last_recovery = Some(position);
                record(&format!(
                    "event=city_threshold_return origin={position:?} back={back:?} episode={episode}"
                ))?;
                match self.probe_floor(stream, position, back, record) {
                    Ok(actual) => {
                        self.navigator
                            .as_mut()
                            .unwrap()
                            .penalize_approach(actual, position)?;
                        record(&format!(
                            "event=city_origin_restored position={actual:?} episode={episode}"
                        ))?;
                        return Ok(actual);
                    }
                    Err(error) if error == TRAPPED => {
                        record(&format!("event=route_anchor_rejected episode={episode} reason=threshold_blocked"))?;
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        let here = self.route_position.unwrap_or(position);
        match self.return_or_step(stream, here, record) {
            Ok(actual) => {
                record(&format!(
                    "event=city_origin_restored position={actual:?} episode={episode}"
                ))?;
                Ok(actual)
            }
            Err(error) if error == TRAPPED => {
                // Последний снимок мог прийти уже после остановки Pawn.
                let world = self.snapshot(stream, &mut Evidence::Idle)?;
                self.update_actors(&world, 0);
                let current = self.route_position.unwrap_or(here);
                self.refresh_doors(stream, &mut Evidence::Idle, current, record)?;
                let nav = self.navigator.as_mut().unwrap();
                if nav.has_start_layer(current)? {
                    return Ok(current);
                }
                let survey = self.city.as_ref().unwrap();
                if let Some(exit) = nav.threshold_start(current, survey.bounds)? {
                    if survey.last_recovery != Some(current) || current != position {
                        return self.probe_floor(stream, current, exit, record);
                    }
                }
                record(&format!("event=recovery_exhausted episode={episode} position={current:?} reason=no_supported_exit"))?;
                Err(format!(
                    "ERR-IG-036: в {current:?} нет опоры и проверенного пути назад, слой {floor:?}"
                ))
            }
            Err(error) => Err(error),
        }
    }

    fn probe_floor(
        &mut self,
        stream: &mut (impl Read + Write),
        origin: Position,
        back: Position,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Position, String> {
        record(&format!(
            "event=geo_recovery_attempt origin={origin:?} destination={back:?}"
        ))?;
        let nav = self.navigator.as_mut().unwrap();
        nav.record_probe(origin, back, false);
        let actual = self.walk_back(stream, origin, back, 16, record)?;
        let nav = self.navigator.as_mut().unwrap();
        if !nav.has_start_layer(actual)? || actual[2].abs_diff(origin[2]) > 48 {
            record(&format!("event=geo_recovery_partial position={actual:?}"))?;
            return Err(TRAPPED.into());
        }
        nav.record_probe(origin, back, true);
        self.steering.recoveries += 1;
        record(&format!("event=geo_recovery_confirmed position={actual:?}"))?;
        Ok(actual)
    }

    fn retreat(
        &mut self,
        stream: &mut (impl Read + Write),
        origin: Position,
        failed: Position,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Option<Position>, String> {
        let (Some(city), Some(nav)) = (&self.city, &mut self.navigator) else {
            return Ok(None);
        };
        let back = city.retreat_point(origin, nav)?;
        nav.block_exit(origin, failed)?;
        record(&format!(
            "event=city_retreat origin={origin:?} back={back:?}"
        ))?;
        let actual = match self.recover(stream, origin, back, Some(failed), record) {
            Err(error)
                if error == TRAPPED
                    && self.route_position == Some(origin)
                    && self
                        .navigator
                        .as_mut()
                        .unwrap()
                        .trail_floor(origin)?
                        .is_some() =>
            {
                record("event=recovery_deferred reason=no_safe_step")?;
                return Ok(None);
            }
            result => result?,
        };
        record(&format!(
            "event=city_retreat_confirmed position={actual:?} avoided={origin:?}"
        ))?;
        Ok(Some(actual))
    }

    fn maneuver(
        &mut self,
        stream: &mut (impl Read + Write),
        origin: Position,
        back: Position,
        radius: u32,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<LegOutcome, String> {
        // Отступление выполняется вне цикла проверки плановых отрезков.
        self.check_crossing(origin, back);
        self.refresh_doors(stream, &mut Evidence::Idle, origin, record)?;
        if self.steering.trail.returning {
            let nav = self.navigator.as_mut().unwrap();
            if !nav.can_walk(origin, back)? && !nav.traced_step(origin, back)? {
                return Err(TRAPPED.into());
            }
        }
        let retreat = RouteLeg {
            origin,
            waypoint: back,
            next: None,
            source: WalkMode::Route,
        };
        let anchor = ActorSummary {
            id: 0,
            kind: 0,
            position: back,
            attackable: false,
            dead: false,
        };
        self.walk_leg(stream, &retreat, anchor, radius, None, record)
    }

    fn start_leg(
        &mut self,
        stream: &mut (impl Read + Write),
        leg: &RouteLeg,
        target_id: u32,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Evidence, String> {
        if let Some(id) = self
            .navigator
            .as_ref()
            .and_then(|nav| nav.blocking_door(leg.origin, &[leg.waypoint]))
        {
            record(&format!("event=door_crossing_blocked door_id={id}"))?;
            return Err(LEG_BLOCKED.into());
        }
        let mut observation =
            MovementObservation::for_leg(self.oldest_revision, self.next_seq, leg);
        if let Some(client) = observation.client.as_mut() {
            client.return_corridor = self
                .navigator
                .as_ref()
                .and_then(|nav| nav.passage_to(leg.waypoint));
        }
        let mut movement = Vec::with_capacity(24);
        // Даже первый отрезок начинается в точке, использованной планировщиком.
        for coordinate in leg.origin {
            movement.extend(coordinate.to_le_bytes());
        }
        let ack = match leg.source {
            WalkMode::Single => {
                record(&format!(
                    "event=move_requested target_id={target_id} origin={:?} destination={:?} explicit_origin=true",
                    leg.origin, leg.waypoint
                ))?;
                "move_ack"
            }
            WalkMode::Route => {
                record(&format!(
                    "event=route_leg_requested target_id={target_id} origin={:?} waypoint={:?} final={}",
                    leg.origin, leg.waypoint, leg.next.is_none()
                ))?;
                "route_leg_ack"
            }
        };
        for coordinate in leg.waypoint {
            movement.extend(coordinate.to_le_bytes());
        }
        let mut evidence = Evidence::Movement(observation);
        self.command(stream, 24, &movement, &mut evidence)?;
        record(&format!("event={ack} target_id={target_id} status=0"))?;
        Ok(evidence)
    }

    fn walk_leg(
        &mut self,
        stream: &mut (impl Read + Write),
        leg: &RouteLeg,
        target: ActorSummary,
        radius: u32,
        mut corrections: Option<&mut CorrectionHistory>,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<LegOutcome, String> {
        let crossing = self
            .navigator
            .as_ref()
            .and_then(|nav| nav.passage_to(leg.waypoint));
        if let Some(link) = crossing {
            let nav = self.navigator.as_mut().unwrap();
            if !Passage::near(leg.origin, link.start) || !nav.can_walk(leg.origin, link.start)? {
                return Ok(LegOutcome::Replan {
                    position: leg.origin,
                    target,
                    reason: ReplanReason::TurnClearance,
                });
            }
            if !nav.actors_clear(leg.origin, link.end) {
                record("event=passage_occupied")?;
                return Ok(LegOutcome::Replan {
                    position: leg.origin,
                    target,
                    reason: ReplanReason::ActorBlocking,
                });
            }
            record(&format!(
                "event=passage_requested target_id={} origin={:?} end={:?}",
                target.id, leg.origin, link.end
            ))?;
        }
        let planned = *leg;
        let mut movement = planned;
        let check_height = corrections
            .as_deref_mut()
            .is_some_and(|history| std::mem::take(&mut history.check_height));
        if check_height && crossing.is_none() {
            if let Some(nav) = self.navigator.as_mut() {
                if let Some(point) = nav.height_probe(leg.origin, leg.waypoint)? {
                    movement.waypoint = point;
                    movement.next = None;
                    record(&format!(
                        "event=route_height_probe origin={:?} point={point:?}",
                        leg.origin
                    ))?;
                }
            }
        }
        let reserve = if check_height {
            0
        } else {
            self.steering.reserve(&planned)
        };
        if let (Some(nav), Some(next)) = (&mut self.navigator, planned.next) {
            let actor = (target.id != 0).then_some(target.position);
            if let Some(end) =
                nav.turn_extension(planned.origin, planned.waypoint, next, actor, reserve)?
            {
                movement.waypoint = end;
                record(&format!("event=route_lookahead pivot={:?} destination={end:?} next={next:?} reserve={reserve}", planned.waypoint))?;
            } else {
                let reason = if nav.precise() || nav.corridor_point(planned.waypoint) {
                    "corridor"
                } else if crossing.is_some() || nav.passage_to(next).is_some() {
                    "passage"
                } else if reserve < 32 {
                    "short_or_reverse"
                } else {
                    "clearance"
                };
                record(&format!(
                    "event=route_lookahead_limited pivot={:?} reason={reason}",
                    planned.waypoint
                ))?;
            }
        }
        // Подтверждение отправки, коррекция и тайм-аут относятся к реальному
        // назначению команды. Начало окна поворота остаётся привязано к плану.
        let leg = &movement;
        let probing = check_height && planned.waypoint != leg.waypoint;
        let extension = if probing {
            0
        } else {
            (distance_squared(planned.waypoint, leg.waypoint) as f64).sqrt() as u32
        };
        let command = self.next_seq;
        let issued = Instant::now();
        let mut evidence = self.start_leg(stream, leg, target.id, record)?;
        let ack_ms = issued.elapsed().as_millis();
        let mut sent = false;
        let mut destination_seen = false;
        let previous_leg = corrections.as_deref().and_then(|history| history.previous);
        let mut correction_seen = false;
        let mut report_seen = false;
        let mut reset_speed = false;
        let mut last_poll = None;
        let started = Instant::now();
        let mut progress = Progress::new(leg, started);
        let mut previous: Option<(Position, MovementObservation)> = None;

        let mut delay_logged = false;
        let mut tracking_logged = false;
        let mut progress_logged = false;
        let mut resync = None;
        let timeout = leg_timeout(leg.origin, leg.waypoint);
        loop {
            let poll = Instant::now();
            let snapshot = self.snapshot(stream, &mut evidence)?;
            let query_ms = poll.elapsed().as_millis();
            if let Some(nav) = self.navigator.as_mut() {
                if self.steering.trail.flush(nav, crossing.is_some(), record)? {
                    self.steering.local_motion = LocalMotion::default();
                    self.steering.recovery.reset();
                    reset_speed = true;
                    if let Some(city) = &mut self.city {
                        city.reset_motion();
                    }
                }
            }
            let Evidence::Movement(observation) = evidence else {
                return Err(INVALID_FRAME.into());
            };
            let elapsed_ms = issued.elapsed().as_millis();
            if let Some(client) = observation.client {
                if let Some(tick) = client.observed_tick.filter(|_| !sent) {
                    let send_ms = client
                        .requested_tick
                        .and_then(|start| tick.checked_sub(start));
                    record(&format!("event=route_dispatch command={command} ack_ms={ack_ms} sent_tick={tick} send_ms={send_ms:?} since_command_ms={elapsed_ms}"))?;
                    sent = true;
                }
                if let Some((tick, _)) = client.report.filter(|_| !report_seen) {
                    let report_ms = client
                        .observed_tick
                        .and_then(|start| tick.checked_sub(start));
                    if let Some(ms) = report_ms {
                        self.steering.client_reports.push(ms.saturating_mul(1000));
                    }
                    record(&format!("event=route_first_position command={command} report_ms={report_ms:?} since_command_ms={elapsed_ms}"))?;
                    self.steering
                        .first_positions
                        .push(issued.elapsed().as_micros() as u64);
                    report_seen = true;
                }
            }
            if !destination_seen
                && (observation.destination.is_some() || observation.actual.is_some())
            {
                self.steering
                    .server_observations
                    .push(issued.elapsed().as_micros() as u64);
                record(&format!("event=route_server_observed command={command} since_command_ms={elapsed_ms} query_ms={query_ms} destination={:?}", observation.destination))?;
                destination_seen = true;
            }

            if query_ms >= 250 {
                record(&format!(
                    "event=route_slow_snapshot command={command} query_ms={query_ms}"
                ))?;
            }
            if let Some(traffic) = self.traffic.as_mut() {
                if last_poll.is_none_or(|last: Instant| last.elapsed() >= POLL_INTERVAL) {
                    traffic.poll(record)?;
                    last_poll = Some(Instant::now());
                }
            }
            // Опорная точка сектора или отхода не является объектом мира. Нулевой ID
            // не передаётся в игровых командах выбора и взаимодействия.
            let mut lost = false;
            let actor = if target.id == 0 {
                target
            } else if let Some(city) = &self.city {
                match current_target(&snapshot, target.id) {
                    Ok(actor)
                        if actor.kind == target.kind && city.bounds.contains(actor.position) =>
                    {
                        actor
                    }
                    _ => {
                        lost = true;
                        target
                    }
                }
            } else {
                let actor = current_target(&snapshot, target.id)?;
                if snapshot.target_id != target.id {
                    return Err("ERR-IG-022: цель сменилась во время подхода".into());
                }
                actor
            };
            let state = (snapshot.own.position, observation);
            let old = previous.map(|(_, old)| old);
            if let Some(("PositionValidated", server)) = observation.actual {
                if old.and_then(|prior| prior.actual) != observation.actual {
                    if let Some(previous_position) = progress.last_report {
                        if distance_squared(previous_position, server) > 96 * 96 {
                            reset_speed = true;
                            record(&format!(
                                "event=route_position_gap command={command} client={previous_position:?} server={server:?}"
                            ))?;
                        }
                    }
                }
            }
            let sample = observation.fresh_sample(old);
            if previous != Some(state) {
                record(&format!(
                    "event=movement_observation navigation_position={:?} destination={:?} actual={:?} stale={} revision={} client={:?}",
                    snapshot.own.position, observation.destination, observation.actual,
                    observation.stale, snapshot.revision, observation.client
                ))?;
                previous = Some(state);
            }
            let now = Instant::now();

            let pending_pause = if self.navigator.is_some()
                && progress
                    .last_report
                    .is_some_and(|point| point != leg.origin)
            {
                progress.account_for_gap(now, sample.is_some(), target.id, record)?
            } else {
                Duration::ZERO
            };
            if let Some((source, position)) = sample {
                self.steering.fresh_samples += 1;
                if corrections.is_some() {
                    self.steering
                        .recovery
                        .advance(position, planned.waypoint, record)?;
                }
                if delay_logged && progress.resume_after_delay(now) {
                    record(&format!(
                        "event=route_observation_resumed target_id={} wait_ms={} position={position:?}",
                        target.id, now.duration_since(started).as_millis()
                    ))?;
                }
                self.steering.local_motion.observe(position);
                self.route_position = Some(position);
                if let Some(city) = &mut self.city {
                    if !city.bounds.contains(position) {
                        return Err("ERR-IG-034: персонаж покинул границы города".into());
                    }

                    city.track_motion(position, actor, leg.waypoint, record)?;
                    city.trace_return =
                        if crossing.is_none() && corrections.is_some() && !reset_speed {
                            self.steering
                                .trail
                                .recent_pair
                                .filter(|(point, _)| *point == position)
                        } else {
                            None
                        };
                    if let Some(nav) = self.navigator.as_mut().filter(|_| corrections.is_some()) {
                        if nav.has_start_layer(position)? {
                            city.cover_nearby(position, nav, record)?;
                        }
                    }
                    // Сначала нужно выйти из разрыва на известный участок пола.
                    if lost && crossing.is_none() {
                        return Err(city::TARGET_LOST.into());
                    }
                }
                let interval = now.duration_since(progress.last_report_at);
                progress.observe(position, leg.waypoint, now);
                if reset_speed {
                    progress.reset_speed(now);
                    self.steering.travel = None;
                    reset_speed = false;
                }
                self.steering.observe(progress.speed(), interval, ack_ms);
                let turn_limit = progress.observed_turn_distance(&planned, interval, ack_ms);
                let remaining = (distance_squared(position, planned.waypoint) as f64).sqrt();
                self.update_actors(&snapshot, target.id);
                if self.steering.trail.returning
                    && position != leg.origin
                    && distance_squared(position, leg.waypoint) <= u128::from(radius).pow(2)
                {
                    return Ok(LegOutcome::Arrived(position, source, actor.position));
                }
                if self.city.is_some()
                    && crossing.is_none()
                    && corrections.is_some()
                    && !self.navigator.as_mut().unwrap().has_start_layer(position)?
                {
                    self.update_actors(&snapshot, 0);
                    record(&format!(
                        "event=route_floor_lost command={command} position={position:?}"
                    ))?;
                    return Ok(LegOutcome::Replan {
                        position,
                        target: actor,
                        reason: ReplanReason::HeightCorrection,
                    });
                }
                if probing
                    && position != leg.origin
                    && distance_squared(position, leg.waypoint) <= 16 * 16
                {
                    return Ok(LegOutcome::Replan {
                        position,
                        target: actor,
                        reason: ReplanReason::TurnClearance,
                    });
                }
                // Пауза опроса сама по себе не подтверждает остановку.
                let clipped = if self.city.is_some()
                    && corrections.is_some()
                    && !lost
                    && actor.position == target.position
                {
                    observation.clipped_endpoint(planned.waypoint, position)
                } else {
                    None
                };
                if let Some(end) = clipped {
                    record(&format!(
                        "event=route_clip_confirmed command={command} position={position:?} end={end:?} waypoint={:?} passage={}",
                        planned.waypoint, crossing.is_some()
                    ))?;
                }
                let stationary = observation
                    .client
                    .is_some_and(|client| client.passage_stalled(LEG_STALL));
                if stationary && crossing.is_some() {
                    record(&format!(
                        "event=passage_stalled position={position:?} anchor={:?}",
                        observation.client.and_then(|client| client.progress_anchor)
                    ))?;
                }
                let report = LegSample {
                    position,
                    source,

                    stalled: clipped.is_some()
                        || stationary
                        || now.duration_since(progress.last_progress) >= LEG_STALL,
                    turn_distance: if remaining <= f64::from(turn_limit) {
                        turn_limit + extension
                    } else {
                        turn_limit
                    },
                };
                let outcome = if let Some(link) = crossing {
                    let mut result =
                        self.cross_passage(leg, link, actor, radius, report, record)?;
                    if let Some(LegOutcome::ReturnFromPassage { target: goal, .. }) = &mut result {
                        if lost {
                            *goal = None;
                        }
                        self.update_actors(&snapshot, 0);
                        let corridor = observation.client.and_then(|client| client.return_corridor);
                        let nav = self.navigator.as_ref().unwrap();
                        if corridor != Some(link) || !nav.actors_clear(position, leg.origin) {
                            record("event=passage_return_blocked")?;
                            return Err(
                                "ERR-IG-025: обратный путь по проходу не подтверждён".into()
                            );
                        }
                    } else if lost && result.is_some() {
                        return Err(city::TARGET_LOST.into());
                    }
                    result
                } else {
                    let stationary = self.city.is_some()
                        && source == CLIENT_REPORT
                        && actor.position == target.position;
                    if let Some(history) = corrections.as_deref_mut().filter(|_| stationary) {
                        if !correction_seen {
                            history.observe(leg.waypoint, Some(position));
                            correction_seen = true;
                        } else {
                            history.refine(leg.waypoint, Some(position));
                        }
                        let obstacle = observation.client.and_then(|client| {
                            // Оба отчёта могут прийти в одном опросе. Опора сбрасывается
                            // при продвижении и при потере непрерывности наблюдения.
                            history.obstacle(client, client.progress_anchor, Some(position))
                        });
                        // При четвёртом отказе сначала пробуем поперечный выход из ловушки.
                        if let Some(center) = obstacle.filter(|_| {
                            self.steering.local_motion.failures < 3
                                && self
                                    .navigator
                                    .as_ref()
                                    .is_some_and(|nav| nav.actors_clear(position, leg.waypoint))
                        }) {
                            record(&format!(
                                "event=route_stationary command={command} position={position:?} destination={center:?} repeated={}",
                                history.repeated
                            ))?;
                            return Ok(LegOutcome::Replan {
                                position,
                                target: actor,
                                reason: ReplanReason::BlockedArea(center),
                            });
                        }
                    }
                    let result = self.evaluate_position(leg, target, actor, radius, report)?;
                    let slope_mismatch = radius == crate::navigation::SECTOR_RADIUS
                        && target.id == 0
                        && corrections.is_some()
                        && observation
                            .client
                            .is_some_and(|client| client.slope_mismatch());
                    if result.is_none()
                        && stationary
                        && !lost
                        && (slope_mismatch
                            || observation.client.is_some_and(|client| {
                                client.ended_at_previous_waypoint(previous_leg)
                            }))
                        && self
                            .navigator
                            .as_ref()
                            .is_some_and(|nav| !nav.precise() && !nav.corridor_point(leg.waypoint))
                    {
                        let event = if slope_mismatch {
                            "route_slope_mismatch"
                        } else {
                            "route_short_stop"
                        };
                        record(&format!(
                            "event={event} command={command} position={position:?} waypoint={:?}",
                            leg.waypoint
                        ))?;
                        return Ok(LegOutcome::Replan {
                            position,
                            target: actor,
                            reason: ReplanReason::NoProgress,
                        });
                    }
                    if result.is_none() && leg.next.is_some() && position != leg.origin {
                        if let Some(nav) = self.navigator.as_mut() {
                            if !nav.within_corridor(leg.origin, leg.waypoint, position)?
                                && !nav.can_walk(position, leg.waypoint)?
                            {
                                record(&format!("event=route_corridor_deviation command={command} position={position:?} waypoint={:?}", leg.waypoint))?;
                                return Ok(LegOutcome::Replan {
                                    position,
                                    target: actor,
                                    reason: ReplanReason::TurnClearance,
                                });
                            }
                            if !progress_logged
                                && progress.best_distance
                                    < distance_squared(leg.origin, leg.waypoint)
                            {
                                progress_logged = true;
                                record(&format!("event=route_progress command={command} position={position:?} remaining={remaining:.1}"))?;
                            }
                        }
                    }
                    result
                };
                if outcome.is_none() && planned.next.is_some() && position != leg.origin {
                    let reason = if remaining > f64::from(turn_limit) {
                        "before_window"
                    } else if crossing.is_some() {
                        "passage"
                    } else {
                        "clearance"
                    };
                    record(&format!("event=route_turn_wait command={command} reason={reason} remaining={remaining:.1} limit={turn_limit} interval_ms={}", interval.as_millis()))?;
                }
                if !tracking_logged
                    && actor.kind == 2
                    && actor.position != target.position
                    && matches!(outcome, None | Some(LegOutcome::Turn(_)))
                {
                    record(&format!(
                        "event=npc_route_kept target_id={} anchor={:?} current={:?} position={position:?}",
                        target.id, target.position, actor.position
                    ))?;
                    tracking_logged = true;
                }
                if let Some(outcome) = outcome {
                    if matches!(outcome, LegOutcome::Turn(_) | LegOutcome::Arrived(..)) {
                        if matches!(outcome, LegOutcome::Turn(_)) {
                            let command_remaining =
                                (distance_squared(position, leg.waypoint) as f64).sqrt();
                            let stats = &mut self.steering;
                            stats.turns += 1;
                            if observation
                                .destination
                                .is_some_and(|point| point != leg.waypoint)
                            {
                                stats.corrections_kept += 1;
                                record(&format!("event=route_correction_ignored command={command} position={position:?} destination={:?}", observation.destination))?;
                            }
                            if remaining > f64::from(LEG_TOLERANCE) {
                                record(&format!("event=route_waypoint_skipped command={command} position={position:?} pivot={:?}", planned.waypoint))?;
                            }
                            stats.extended += u32::from(extension > 0);
                            stats.early += u32::from(command_remaining > f64::from(LEG_TOLERANCE));
                            record(&format!(
                                "event=route_turn remaining={remaining:.1} limit={turn_limit} speed={:.1} command_remaining={command_remaining:.1} extension={extension} turns={} extended={} early={} mean_report_ms={}",
                                progress.speed(), stats.turns, stats.extended, stats.early,
                                stats.interval_ms / u64::from(stats.reports.max(1)),
                            ))?;
                        }
                        record(&format!("event=route_leg_confirmed target_id={} position={position:?} source={source}", target.id))?;
                    }
                    return Ok(outcome);
                }
            }
            let waiting_for_start = progress.last_report.is_none();
            let elapsed = progress.started.elapsed().saturating_sub(pending_pause);
            let limit = observation.position_timeout(waiting_for_start, timeout);
            if self.navigator.is_some() && elapsed >= limit {
                if sample.is_none() && !waiting_for_start && sent && self.city.is_some() {
                    let first_wait = resync.is_none();
                    let until = *resync
                        .get_or_insert(now + MAX_REPORT_PAUSE.saturating_sub(progress.pause_used));
                    if now < until {
                        if first_wait {
                            record(&format!(
                                "event=route_wait_position command={command} last={:?}",
                                progress.last_report
                            ))?;
                            self.refresh_doors(
                                stream,
                                &mut evidence,
                                self.route_position.unwrap_or(leg.origin),
                                record,
                            )?;
                        }
                        thread::sleep(POLL_INTERVAL);
                        continue;
                    }
                    record(&format!("event=route_observation_lost command={command}"))?;
                }
                if crossing.is_some() {
                    record("event=passage_unconfirmed")?;
                    return self.expired_leg(leg, actor, None, progress.last_report);
                }
                return self.expired_leg(leg, actor, sample, progress.last_report);
            }
            if self.navigator.is_some()
                && waiting_for_start
                && elapsed >= LEG_START_TIMEOUT
                && !delay_logged
            {
                record(&format!(
                    "event=route_observation_delayed target_id={} timeout_ms={}",
                    target.id,
                    limit.as_millis()
                ))?;
                delay_logged = true;
            }
            let interval = if self.navigator.is_some() && (leg.next.is_some() || target.id != 0) {
                progress.poll_interval(&planned, now)
            } else {
                POLL_INTERVAL
            };
            thread::sleep(interval);
        }
    }

    fn expired_leg(
        &self,
        leg: &RouteLeg,
        actor: ActorSummary,
        sample: Option<(&'static str, Position)>,
        last_report: Option<Position>,
    ) -> Result<LegOutcome, String> {
        // Для обхода можно восстановить путь только по новому отчёту этого опроса.
        // Последняя известная позиция после потери связи годится лишь для журнала.
        if self.city.is_some() {
            if let Some((_, position)) = sample.filter(|(_, point)| *point != leg.origin) {
                return Ok(LegOutcome::Replan {
                    position,
                    target: actor,
                    reason: ReplanReason::LegTimeout,
                });
            }
        }
        Err(format!(
            "{LEG_TIMEOUT_PREFIX} {:?} не подтверждён, последняя позиция клиента {last_report:?}",
            leg.waypoint
        ))
    }

    // Только свежий отчёт о положении связывает два участка пола.
    // Пока Pawn внутри разрыва, обычный поворот по геодате невозможен.
    fn cross_passage(
        &mut self,
        leg: &RouteLeg,
        link: Passage,
        actor: ActorSummary,
        radius: u32,
        sample: LegSample,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<Option<LegOutcome>, String> {
        let nav = self.navigator.as_mut().unwrap();
        let position = sample.position;
        let replan = |reason| {
            Some(LegOutcome::Replan {
                position,
                target: actor,
                reason,
            })
        };
        let initial_exit = self.city.as_ref().and_then(|survey| survey.initial_exit) == Some(link);
        if Passage::near(position, link.end)
            && nav.passage_landing(position, link.end, initial_exit)?
        {
            if initial_exit && distance_squared(position, link.end) > u128::from(radius).pow(2) {
                return Ok(None);
            }
            nav.record_passage(link, true);
            record(&format!(
                "event=passage_confirmed position={position:?} start={:?} end={:?} source={}",
                link.start, link.end, sample.source
            ))?;
            if initial_exit {
                return Ok(Some(LegOutcome::Arrived(position, sample.source, link.end)));
            }
            if let Some(next) = leg.next {
                return Ok(if nav.can_walk(position, next)? {
                    Some(LegOutcome::Turn(position))
                } else {
                    replan(ReplanReason::TurnClearance)
                });
            }
            return self.evaluate_position(leg, actor, actor, radius, sample);
        }
        if sample.stalled {
            let occupied = !nav.actors_clear(position, link.end);
            if occupied {
                record("event=passage_occupied")?;
            }
            let on_start = nav.clear_to_target(position, link.start)?;
            let on_end = nav.clear_to_target(position, link.end)?;
            if !on_start
                && !on_end
                && self.city.is_some()
                && link.contains(position)
                && position != leg.origin
            {
                return Ok(Some(LegOutcome::ReturnFromPassage {
                    position,
                    link,
                    target: Some(actor),
                    occupied,
                }));
            }
            if occupied && (on_start || on_end) {
                return Ok(replan(ReplanReason::ActorBlocking));
            }
            if on_start && !on_end {
                nav.reject_passage(link, position, true, record)?;
                record(&format!(
                    "event=passage_rejected position={position:?} start={:?} end={:?}",
                    link.start, link.end
                ))?;
                return Ok(replan(ReplanReason::PassageRejected));
            }
            if on_end {
                return Ok(replan(ReplanReason::TurnClearance));
            }
        }
        Ok(None)
    }

    fn evaluate_position(
        &mut self,
        leg: &RouteLeg,
        target: ActorSummary,
        actor: ActorSummary,
        radius: u32,
        sample: LegSample,
    ) -> Result<Option<LegOutcome>, String> {
        let LegSample {
            position,
            source,

            stalled,
            turn_distance,
        } = sample;
        let moved = actor.position != target.position;
        if moved && self.navigator.is_none() {
            return Err("ERR-IG-022: цель переместилась во время подхода".into());
        }
        let reached = if actor.id != 0 && self.dialog_only() {
            actor.kind == 2
                && !actor.attackable
                && leg.next.is_none()
                && distance_squared(position, leg.waypoint) <= LEG_TOLERANCE_SQUARED
                && self
                    .navigator
                    .as_mut()
                    .unwrap()
                    .can_request_dialog(position, actor.position)?
        } else {
            distance_squared(position, actor.position) <= u128::from(radius).pow(2)
                && self.clear_to_target(position, actor.position)?
        };
        if reached {
            if position != leg.origin || (moved && self.city.is_some()) {
                return Ok(Some(LegOutcome::Arrived(position, source, actor.position)));
            }
            if moved {
                return Err(
                    "ERR-IG-022: цель приблизилась без подтверждения движения персонажа".into(),
                );
            }
        }
        let remaining = distance_squared(position, leg.waypoint);
        let near_waypoint = remaining <= LEG_TOLERANCE_SQUARED;
        // Пока NPC далеко, сохраняем маршрут к исходной окрестности. Даже за
        // близкой стеной обход может быть длинным, поэтому проверяем прямую.
        let track_now = moved
            && (actor.kind != 2
                || (leg.next.is_none() && near_waypoint)
                || (distance_squared(position, target.position) <= NPC_NEIGHBORHOOD
                    && self.clear_to_target(position, target.position)?)
                || (distance_squared(position, actor.position) <= NPC_NEIGHBORHOOD
                    && self.clear_to_target(position, actor.position)?));
        if track_now {
            return Ok(Some(LegOutcome::Replan {
                position,
                target: actor,
                reason: ReplanReason::TargetMoved,
            }));
        }

        let short_sector_retry = remaining > 16 * 16
            && remaining <= LEG_TOLERANCE_SQUARED
            && position == leg.origin
            && source == CLIENT_REPORT
            && target.id == 0
            && radius == crate::navigation::SECTOR_RADIUS
            && self
                .navigator
                .as_ref()
                .is_some_and(|nav| nav.repeated_stall(position, target.position));
        let short_turn = self.city.is_some()
            && leg.next.is_some()
            && position == leg.origin
            && remaining <= 48 * 48
            && (remaining > LEG_TOLERANCE_SQUARED || short_sector_retry);
        let stopped = stalled || short_turn;
        let near_turn = position != leg.origin && near_waypoint;

        if let Some(navigator) = self.navigator.as_mut() {
            // На коротком повороте клиент иногда сообщает только исходную точку.
            if position == leg.origin
                && (remaining <= 16 * 16 || (target.id != 0 && near_waypoint))
                && source == CLIENT_REPORT
                && leg.next.is_some()
                && self.city.is_some()
            {
                return Ok(Some(LegOutcome::Replan {
                    position,
                    target: actor,
                    reason: ReplanReason::TurnClearance,
                }));
            }
            if let Some(link) = leg.next.and_then(|next| navigator.passage_to(next)) {
                if leg.waypoint == link.start
                    && Passage::near(position, link.start)
                    && navigator.can_walk(position, link.start)?
                {
                    return Ok(Some(LegOutcome::Turn(position)));
                }
            }
            // Сервер может оставить Pawn у края конечной клетки за пределами
            // радиуса. Повтор команды к центру этой клетки не даёт нового отчёта.
            // У района финишный отчёт может быть за границей радиуса.
            // На уже достигнутой точке следующего отчёта может не быть.
            if target.id == 0
                && radius == crate::navigation::SECTOR_RADIUS
                && leg.next.is_none()
                && !reached
                && position != leg.origin
                && (near_waypoint || stopped)
            {
                return Ok(Some(LegOutcome::Replan {
                    position,
                    target: actor,
                    reason: ReplanReason::SectorEdge,
                }));
            }
            if leg.next.is_none()
                && target.id != 0
                && !reached
                && ((near_waypoint && navigator.same_cell(position, leg.waypoint)?)
                    || ((remaining <= 32 * 32 || stopped)
                        && position != leg.origin
                        && distance_squared(position, actor.position)
                            <= u128::from(radius + LEG_TOLERANCE).pow(2)))
            {
                return Ok(Some(LegOutcome::Replan {
                    position,
                    target: actor,
                    reason: ReplanReason::ApproachSide,
                }));
            }
            if let Some(next) = leg.next.filter(|_| position != leg.origin) {
                // При смещении по XY тоже проверяем этаж. После остановки
                // нового отчёта может не быть. Решаем по свежей позиции сейчас.
                if position[2].abs_diff(leg.waypoint[2]) > 48
                    && distance_squared([position[0], position[1], leg.waypoint[2]], leg.waypoint)
                        <= 48 * 48
                {
                    if position[2].abs_diff(next[2]) <= 48
                        && navigator.within_corridor(leg.origin, leg.waypoint, position)?
                        && if navigator.precise() {
                            navigator.can_enter_corridor(position, leg.waypoint, next)?
                        } else {
                            navigator.can_turn(position, leg.waypoint, next)?
                        }
                    {
                        return Ok(Some(LegOutcome::Turn(position)));
                    }
                    return Ok(Some(LegOutcome::Replan {
                        position,
                        target: actor,
                        reason: ReplanReason::HeightCorrection,
                    }));
                }
                if navigator.precise() || navigator.corridor_point(leg.waypoint) {
                    if near_turn && navigator.can_enter_corridor(position, leg.waypoint, next)? {
                        return Ok(Some(LegOutcome::Turn(position)));
                    }
                    if stopped || near_turn {
                        return Ok(Some(LegOutcome::Replan {
                            position,
                            target: actor,
                            reason: if !navigator.actors_clear(position, next) {
                                ReplanReason::ActorBlocking
                            } else if stopped && !near_turn {
                                ReplanReason::NoProgress
                            } else {
                                ReplanReason::TurnClearance
                            },
                        }));
                    }
                    if !navigator.actors_clear(position, leg.waypoint) {
                        return Ok(Some(LegOutcome::Replan {
                            position,
                            target: actor,
                            reason: ReplanReason::ActorBlocking,
                        }));
                    }
                    return Ok(None);
                }
                if near_turn && navigator.can_turn(position, leg.waypoint, next)? {
                    return Ok(Some(LegOutcome::Turn(position)));
                }
                let passed_turn = remaining <= u128::from(MAX_TURN_DISTANCE).pow(2)
                    && distance_squared(position, next) < distance_squared(leg.waypoint, next);
                // В 0.2.45 у соседней клетки до поворота оставалось 23 по XY,
                // но 29 по XYZ. Для такого среза сохраняем строгую проверку.
                let horizontal = [position[0], position[1], leg.waypoint[2]];
                let beside_turn = !near_turn
                    && position[2].abs_diff(leg.waypoint[2]) <= LEG_TOLERANCE
                    && distance_squared(horizontal, leg.waypoint) <= LEG_TOLERANCE_SQUARED;
                // У двери обе погрешности укладываются в допуск по отдельности.
                // Из фактической точки всё равно нужно проверить следующий ход.
                let at_turn_end = !near_turn && remaining <= 32 * 32;
                let can_skip = passed_turn
                    || beside_turn
                    || at_turn_end
                    || remaining <= u128::from(turn_distance).pow(2);
                if !near_turn
                    && (can_skip || (stopped && remaining <= 64 * 64))
                    && position[2].abs_diff(leg.waypoint[2]) <= 48
                    && navigator.within_corridor(leg.origin, leg.waypoint, position)?
                    && navigator.can_merge(position, next)?
                {
                    return Ok(Some(LegOutcome::Turn(position)));
                }
                // У края поворота следующий ход может быть перекрыт уже из соседней клетки.
                if at_turn_end
                    || (beside_turn && stopped)
                    || (!near_turn
                        && remaining <= 48 * 48
                        && !navigator.can_walk(position, next)?)
                {
                    return Ok(Some(LegOutcome::Replan {
                        position,
                        target: actor,
                        reason: ReplanReason::TurnClearance,
                    }));
                }
            }
            // У ворот клиент может закончить движение чуть раньше центра клетки.
            // Проверяем фактический выход, пока ещё есть свежая позиция.
            let blocked_after_turn = leg.next.is_some_and(|next| {
                if near_turn {
                    return !navigator.actors_clear(position, next)
                        || !navigator.actors_clear(leg.waypoint, next);
                }
                // Пока Pawn идёт к повороту, проверяем и следующий отрезок.
                // Занятый только ранний срез не отменяет обычный маршрут.
                position != leg.origin
                    && remaining <= u128::from(turn_distance.max(64)).pow(2)
                    && navigator.passage_to(next).is_none()
                    && !navigator.actors_clear(leg.waypoint, next)
                    && !navigator.actors_clear(position, next)
            });
            if blocked_after_turn || !navigator.actors_clear(position, leg.waypoint) {
                return Ok(Some(LegOutcome::Replan {
                    position,
                    target: actor,
                    reason: ReplanReason::ActorBlocking,
                }));
            }
            // У двери движение может закончиться в соседней клетке. Если выход
            // не прошёл проверку, следующего отчёта для поворота может уже не быть.
            if near_turn
                && leg.next.is_some()
                && (stopped
                    || remaining < 16 * 16
                    || navigator.same_cell(position, leg.waypoint)?)
            {
                return Ok(Some(LegOutcome::Replan {
                    position,
                    target: actor,
                    reason: ReplanReason::TurnClearance,
                }));
            }
        }
        if self.navigator.is_some() && stopped {
            let reason = ReplanReason::NoProgress;
            return Ok(Some(LegOutcome::Replan {
                position,
                target,
                reason,
            }));
        }
        Ok(None)
    }

    fn say_in_general_chat(
        &mut self,
        stream: &mut (impl Read + Write),
        mut record: impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        self.deadline = Instant::now() + CHAT_TIMEOUT;
        // Проверяем, что после подхода персонаж всё ещё в той же сцене.
        self.snapshot(stream, &mut Evidence::Idle)?;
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
        if self.city.as_ref().is_some_and(|city| now >= city.deadline) {
            return Err("ERR-IG-025: истёк час обхода города, обход не завершён".into());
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
                .is_some_and(|survey| !survey.bounds.contains(point))
        {
            return Err("ERR-IG-022: дальний телепорт, движение остановлено".into());
        }
        self.oldest_revision = self.oldest_revision.max(revision);
        self.route_position = None;
        self.snapshot_position = point;
        self.client_tick = None;
        self.interaction_target = None;
        self.deadline = Instant::now() + ACTION_TIMEOUT;
        self.steering.trail.disconnect();
        self.steering.local_motion = Default::default();
        self.steering.recovery.reset();
        self.steering.travel = None;
        if let Some(survey) = &mut self.city {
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
            let snapshot = decode_world(&reply, self.session_id, extended)?;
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
        snapshot.own.position = self.route_position.unwrap_or(self.snapshot_position);
        if let Some(city) = &mut self.city {
            city.observe(&snapshot);
            city.coverage.observe(&snapshot, snapshot.own.position);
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
        self.check_teleport()?;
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
                if event == 10 && self.client_tick.is_some_and(|last| tick < last) {
                    return Ok(());
                }

                let position = match evidence {
                    Evidence::Movement(observation) => {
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
                self.client_tick = Some(tick);
                self.route_position = Some(position);
                return Ok(());
            }
            _ => return Ok(()),
        }
        let kind = u16::from_le_bytes(take(&mut payload)?);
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
                let (actor, _) = read_actor(&mut payload)?;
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
mod tests {
    use super::*;
    #[test]
    fn deadlines_cover_reselection_and_all_route_stops() {
        assert_eq!(visit_timeout(), Duration::from_secs(155));
        assert_eq!(
            route_timeout(Duration::from_secs(1)),
            Duration::from_secs(468) + CHAT_TIMEOUT
        );
    }

    #[test]
    fn wall_of_0_2_62_replans_before_reports_stop() {
        let mut run = flat_navigation();
        let leg = RouteLeg {
            origin: [120, 152, 0],
            waypoint: [173, 125, 70],
            next: Some([189, 141, 62]),
            source: WalkMode::Route,
        };
        let actor = test_scene(leg.origin, &[[520, 152, 0]]).actors[0];
        let sample = LegSample {
            position: [151, 142, 3],
            source: CLIENT_REPORT,

            stalled: false,
            turn_distance: LEG_TOLERANCE,
        };
        assert!(matches!(
            run.evaluate_position(&leg, actor, actor, 80, sample)
                .unwrap(),
            Some(LegOutcome::Replan {
                reason: ReplanReason::HeightCorrection,
                ..
            })
        ));
    }

    #[test]
    fn npc_visit_distinguishes_dialog_proximity_and_unsafe_interaction() {
        use super::super::protocol::write_frame;
        use std::io::{self, Cursor};

        struct Exchange {
            replies: Cursor<Vec<u8>>,
            commands: Vec<Vec<u8>>,
        }

        impl Read for Exchange {
            fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
                self.replies.read(data)
            }
        }

        impl Write for Exchange {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                if data[4..6] == 0x30u16.to_le_bytes() {
                    self.commands.push(data[24..].to_vec());
                }
                Ok(data.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let root =
            crate::run_log::create_run_directory(&std::env::temp_dir(), "eidolon-dialog").unwrap();
        std::fs::create_dir(root.join("geodata")).unwrap();
        for (attackable, dialog_id, expected, counter) in [
            (false, 2u32, "dialog_opened", false),
            (false, 99, "close_enough", false),
            (true, 0, "close_enough", false),
            (false, 2, "dialog_opened", true),
            (false, 99, "dialog_required", true),
        ] {
            let mut terrain = vec![0; 256 * 256 * 3];
            if counter {
                // У NPC нет пола на высоте Pawn, но он отвечает с расстояния 128.
                let height = (2 * 256 + 1) * 3 + 1;
                terrain[height..height + 2].copy_from_slice(&256i16.to_le_bytes());
            }
            std::fs::write(root.join("geodata/20_18.l2j"), terrain).unwrap();
            let mut replies = Vec::new();
            let snapshot = |revision: u32, selected: u32| {
                let mut data = 1u32.to_le_bytes().to_vec();
                data.extend([0; 8]);
                data.push(3);
                data.extend(1u32.to_le_bytes());
                data.extend(revision.to_le_bytes());
                data.push(1);
                let npc_x = if counter { 280 } else { 212 };
                let player_x = if counter { 400 } else { 156 };
                for (id, kind, x) in [(1u32, 1, 152i32), (2, 2, npc_x), (3, 1, player_x)] {
                    data.extend(id.to_le_bytes());
                    data.push(kind);
                    data.extend([0; 6]);
                    data.extend(x.to_le_bytes());
                    data.extend(152i32.to_le_bytes());
                    data.extend([0; 31]);
                    data.push(u8::from(attackable && id == 2));
                    if id == 1 {
                        data.extend(selected.to_le_bytes());
                        data.extend(2u16.to_le_bytes());
                    }
                }
                data.extend([0; 2]);
                data
            };
            if !attackable && !counter {
                let selected = if dialog_id == 2 { 0 } else { 2 };
                let mut frames = Vec::new();
                write_frame(&mut frames, 0x53, 6, &snapshot(1, 0)).unwrap();
                let mut ack = 1u32.to_le_bytes().to_vec();
                ack.extend(7u32.to_le_bytes());
                ack.extend([0; 6]);
                write_frame(&mut frames, 0x31, 7, &ack).unwrap();
                for (revision, kind) in [(2u32, 26u16), (3, 32)] {
                    let mut event = 1u32.to_le_bytes().to_vec();
                    event.extend(revision.to_le_bytes());
                    event.extend(2u16.to_le_bytes());
                    event.extend(kind.to_le_bytes());
                    if kind == 26 {
                        event.extend(1u32.to_le_bytes());
                        event.extend(2u32.to_le_bytes());
                        event.extend([0; 16]);
                    } else {
                        event.extend(2u32.to_le_bytes());
                        event.extend([0; 6]);
                    }
                    write_frame(&mut frames, 0x40, 0, &event).unwrap();
                }
                write_frame(&mut frames, 0x53, 8, &snapshot(3, selected)).unwrap();
                let mut exchange = Exchange {
                    replies: Cursor::new(frames),
                    commands: Vec::new(),
                };
                let mut run = ActionRun::new(
                    &Session { id: 1, pid: 42 },
                    world_snapshot(&snapshot(1, 0), 1).unwrap(),
                    Some(root.clone()),
                    &mut |_| Ok(()),
                )
                .unwrap();
                assert_eq!(
                    run.approach(&mut exchange, 30, Some(&[]), |_| Ok(()))
                        .unwrap(),
                    2
                );
                assert_eq!(run.interaction_target, Some(2));
                assert_eq!(exchange.commands, [vec![6, 0, 2, 0, 0, 0]]);
                let mut frames = Vec::new();
                write_frame(&mut frames, 0x53, 9, &snapshot(4, 2)).unwrap();
                ack[4..8].copy_from_slice(&10u32.to_le_bytes());
                write_frame(&mut frames, 0x31, 10, &ack).unwrap();
                let mut dialog = 1u32.to_le_bytes().to_vec();
                dialog.extend(5u32.to_le_bytes());
                dialog.extend(2u16.to_le_bytes());
                dialog.extend(32u16.to_le_bytes());
                dialog.extend(2u32.to_le_bytes());
                dialog.extend([0; 6]);
                write_frame(&mut frames, 0x40, 0, &dialog).unwrap();
                write_frame(&mut frames, 0x53, 11, &snapshot(5, selected)).unwrap();
                exchange.replies = Cursor::new(frames);
                let mut candidate = Candidate {
                    actor: ActorSummary {
                        id: 2,
                        kind: 2,
                        attackable: false,
                        dead: false,
                        position: [212, 152, 0],
                    },
                    preview: Some(vec![[196, 152, 0]]),
                };
                assert!(run
                    .probe_before_walk(
                        &mut exchange,
                        [201, 152, 0],
                        &mut candidate,
                        2,
                        &mut |_| Ok(())
                    )
                    .unwrap());
                assert_eq!(exchange.commands[1], [3, 0, 2, 0, 0, 0, 0, 0, 0, 0]);
            }
            let snapshot = |revision| snapshot(revision, 2);
            for seq in 6..=8 {
                write_frame(&mut replies, 0x53, seq, &snapshot(seq)).unwrap();
            }
            if !attackable {
                let mut ack = 1u32.to_le_bytes().to_vec();
                ack.extend(9u32.to_le_bytes());
                ack.extend([0; 6]);
                write_frame(&mut replies, 0x31, 9, &ack).unwrap();
                let mut dialog = 1u32.to_le_bytes().to_vec();
                dialog.extend(9u32.to_le_bytes());
                dialog.extend(2u16.to_le_bytes());
                dialog.extend(32u16.to_le_bytes());
                dialog.extend(dialog_id.to_le_bytes());
                dialog.extend([0; 6]);
                write_frame(&mut replies, 0x40, 0, &dialog).unwrap();
                for seq in 10..=48 {
                    write_frame(&mut replies, 0x53, seq, &snapshot(seq)).unwrap();
                }
            }
            let mut exchange = Exchange {
                replies: Cursor::new(replies),
                commands: Vec::new(),
            };
            let mut events = Vec::new();
            if counter && dialog_id != 2 {
                let mut run = ActionRun::new(
                    &Session { id: 1, pid: 42 },
                    world_snapshot(&snapshot(1), 1).unwrap(),
                    Some(root.clone()),
                    &mut |_| Ok(()),
                )
                .unwrap();
                let mut record = |event: &str| {
                    events.push(event.to_owned());
                    Ok(())
                };
                let world = run.snapshot(&mut exchange, &mut Evidence::Idle).unwrap();
                let candidate = run
                    .nearest_reachable(&world, 30, Some(&[]), &mut record)
                    .unwrap()
                    .unwrap();
                assert_eq!(candidate.actor.id, 2);
                assert!(run.dialog_only());
                run.snapshot(&mut exchange, &mut Evidence::Idle).unwrap();
                assert!(!run
                    .try_dialog(&mut exchange, 2, 30, None, &mut record)
                    .unwrap());
                assert!(events
                    .iter()
                    .any(|e| e.starts_with("event=npc_dialog_unconfirmed ")));
                assert!(!events.iter().any(|e| e.contains("proximity_confirmed")));
                continue;
            }
            let result = visit_npc(
                &mut exchange,
                &Session { id: 1, pid: 42 },
                world_snapshot(&snapshot(1), 1).unwrap(),
                80,
                Some(root.clone()),
                |event| {
                    events.push(event.to_owned());
                    Ok(())
                },
            )
            .unwrap();
            assert!(result.ends_with(expected));
            assert_eq!(
                events
                    .iter()
                    .any(|e| e.starts_with("event=npc_dialog_approach ")),
                counter
            );
            if attackable {
                assert!(exchange.commands.is_empty());
            } else {
                assert_eq!(exchange.commands, [vec![3, 0, 2, 0, 0, 0, 0, 0, 0, 0]]);
            }
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    pub(super) fn flat_navigation() -> ActionRun {
        let root =
            crate::run_log::create_run_directory(&std::env::temp_dir(), "eidolon-actors").unwrap();
        std::fs::write(root.join("20_18.l2j"), vec![0; 256 * 256 * 3]).unwrap();
        let mut navigator = Navigator::new(&root);
        assert!(navigator.covers([152, 152, 0]).unwrap());
        std::fs::remove_dir_all(&root).unwrap();
        ActionRun {
            steering: Steering::default(),
            traffic: None,
            door_api: None,
            world_lost: false,
            session_id: 1,
            own_id: 1,
            own_name: String::new(),
            generation: 1,
            oldest_revision: 1,
            next_seq: 6,
            deadline: Instant::now() + ACTION_TIMEOUT,
            route_position: None,
            snapshot_position: [152, 152, 0],
            client_tick: None,
            interaction_target: None,
            city: None,
            navigator: Some(navigator),
        }
    }

    #[test]
    fn corridor_checks_side_clearance_and_live_position() {
        let mut run = flat_navigation();
        let nav = run.navigator.as_mut().unwrap();
        let start = [152, 152, 0];
        let end = [552, 152, 0];
        let shifted = [328, 200, 0];
        assert!(nav.within_corridor(start, end, shifted).unwrap());
        assert!(!nav.within_corridor(start, end, [328, 232, 0]).unwrap());
        assert!(!nav.within_corridor(start, end, [328, 152, 80]).unwrap());
        nav.update_actors(std::iter::once([328, 160, 0]));
        assert!(!nav.within_corridor(start, end, shifted).unwrap());
        nav.update_actors(std::iter::empty());
        nav.record_stall(start).unwrap();
        assert!(nav.begin_leg(start, end, None).unwrap());
        assert!(!nav.within_corridor(start, end, shifted).unwrap());
    }

    #[test]
    fn precise_mode_releases_the_next_clear_stretch() {
        let mut run = flat_navigation();
        let nav = run.navigator.as_mut().unwrap();
        let from = [152, 152, 0];
        let pivot = [360, 152, 0];
        let next = [560, 300, 0];
        nav.record_stall(from).unwrap();
        assert!(nav.begin_leg(from, pivot, Some(next)).unwrap());
        assert!(nav
            .turn_extension(from, pivot, next, None, 96)
            .unwrap()
            .is_none());
        assert!(!nav.begin_leg(pivot, next, None).unwrap());
    }

    #[test]
    fn precise_budget_is_local_and_includes_exactly_64_replans() {
        let mut counters = ReplanBudget::default();
        assert!(counters.charge(3));
        for used in 0..64 {
            counters.enter_leg(true);
            assert_eq!(counters.usage(3), (used, 64));
            assert!(counters.charge(3));
        }
        assert!(!counters.charge(3));
        counters.enter_leg(false);
        assert_eq!(counters.usage(3), (1, 3));
        assert!(counters.charge(3));
        assert!(counters.charge(3));
        assert!(!counters.charge(3));
        counters.enter_leg(true);
        assert_eq!(counters.usage(3), (0, 64));
    }

    #[test]
    fn lookahead_of_0_2_59_respects_actors_and_turn_geometry() {
        let mut run = flat_navigation();
        let origin = [152, 152, 0];
        let pivot = [360, 152, 0];
        let next = [560, 300, 0];
        let mut leg = RouteLeg {
            origin,
            waypoint: pivot,
            next: Some(next),
            source: WalkMode::Route,
        };
        let nav = run.navigator.as_mut().unwrap();
        let reserve = run.steering.reserve(&leg);
        assert!(reserve >= 64);
        let end = nav
            .turn_extension(origin, pivot, next, None, reserve)
            .unwrap()
            .unwrap();
        assert!(end[0] > pivot[0]);
        assert!(nav.can_walk(origin, end).unwrap());
        assert!(nav.can_merge(end, next).unwrap());
        let occupied = [400, 152, 0];
        assert!(nav
            .turn_extension(origin, pivot, next, Some(occupied), reserve)
            .unwrap()
            .is_none());
        nav.update_actors(std::iter::once(occupied));
        assert!(nav
            .turn_extension(origin, pivot, next, None, reserve)
            .unwrap()
            .is_none());
        leg.next = Some(origin);
        assert_eq!(run.steering.reserve(&leg), 0);
        leg.next = None;
        assert_eq!(run.steering.reserve(&leg), 0);
    }

    #[test]
    fn sector_edge_of_0_2_59_does_not_wait_for_another_report() {
        let mut run = flat_navigation();
        let leg = RouteLeg {
            origin: [152, 152, -17],
            waypoint: [295, 335, 0],
            next: None,
            source: WalkMode::Route,
        };
        let sector = ActorSummary {
            id: 0,
            kind: 0,
            position: [487, 335, 0],
            dead: false,
            attackable: false,
        };
        let report = LegSample {
            position: [292, 330, -17],
            source: CLIENT_REPORT,

            stalled: false,
            turn_distance: LEG_TOLERANCE,
        };
        assert!(matches!(
            run.evaluate_position(
                &leg,
                sector,
                sector,
                crate::navigation::SECTOR_RADIUS,
                report
            )
            .unwrap(),
            Some(LegOutcome::Replan { .. })
        ));
    }

    #[test]
    fn corrected_height_requires_a_safe_next_layer() {
        let mut run = flat_navigation();
        let mut leg = RouteLeg {
            origin: [120, 152, 0],
            waypoint: [152, 152, -56],
            next: Some([216, 152, -128]),
            source: WalkMode::Route,
        };
        let actor = test_scene(leg.origin, &[[520, 152, 0]]).actors[0];
        let report = || LegSample {
            position: [146, 153, -1],
            source: CLIENT_REPORT,

            stalled: false,
            turn_distance: LEG_TOLERANCE,
        };
        assert!(matches!(
            run.evaluate_position(&leg, actor, actor, 80, report())
                .unwrap(),
            Some(LegOutcome::Replan {
                reason: ReplanReason::HeightCorrection,
                ..
            })
        ));
        leg.next = Some([216, 152, 0]);
        assert!(matches!(
            run.evaluate_position(&leg, actor, actor, 80, report())
                .unwrap(),
            Some(LegOutcome::Turn(_))
        ));
    }

    #[test]
    fn adjusted_destination_does_not_cancel_progress_or_an_open_turn() {
        let mut run = flat_navigation();
        let leg = RouteLeg {
            origin: [152, 152, 0],
            waypoint: [552, 152, 0],
            next: Some([552, 552, 0]),
            source: WalkMode::Route,
        };
        let actor = test_scene(leg.origin, &[[552, 616, 0]]).actors[0];
        let report = |position, stalled| LegSample {
            position,
            source: CLIENT_REPORT,

            stalled,
            turn_distance: LEG_TOLERANCE,
        };
        let middle = [344, 152, 0];
        assert!(run
            .evaluate_position(&leg, actor, actor, 80, report(middle, false))
            .unwrap()
            .is_none());
        assert!(matches!(
            run.evaluate_position(&leg, actor, actor, 80, report(middle, true))
                .unwrap(),
            Some(LegOutcome::Replan {
                reason: ReplanReason::NoProgress,
                ..
            })
        ));
        let past = [552, 216, 0];
        assert!(matches!(
            run.evaluate_position(&leg, actor, actor, 80, report(past, false)).unwrap(),
            Some(LegOutcome::Turn(point)) if point == past
        ));
    }

    #[test]
    fn report_gaps_share_one_budget_without_replaying_the_last_position() {
        let leg = RouteLeg {
            origin: [0, 0, 0],
            waypoint: [600, 0, 0],
            next: None,
            source: WalkMode::Route,
        };
        let start = Instant::now();
        let mut progress = Progress::new(&leg, start);
        let mut events = Vec::new();
        let mut record = |event: &str| {
            events.push(event.to_owned());
            Ok(())
        };
        let position = [150, 0, 0];
        let first = start + Duration::from_secs(1);
        progress.observe(position, leg.waypoint, first);
        for seconds in [1, 2, 3] {
            let now = first + Duration::from_secs(seconds);
            let pending = progress
                .account_for_gap(now, false, 2, &mut record)
                .unwrap();
            assert_eq!(
                pending,
                if seconds == 1 {
                    Duration::ZERO
                } else {
                    now - first
                }
            );
            assert_eq!(progress.started, start);
            assert_eq!(progress.last_report_at, first);
        }
        let resumed = first + Duration::from_secs(3);
        progress
            .account_for_gap(resumed, true, 2, &mut record)
            .unwrap();
        progress.observe(position, leg.waypoint, resumed);
        assert_eq!(progress.last_progress, resumed);
        let later = resumed + Duration::from_secs(4);
        assert_eq!(
            progress
                .account_for_gap(later, false, 2, &mut record)
                .unwrap(),
            Duration::from_secs(2)
        );
        progress
            .account_for_gap(later, true, 2, &mut record)
            .unwrap();
        progress.observe(position, leg.waypoint, later);
        assert_eq!(progress.started, start + MAX_REPORT_PAUSE);
        assert!(later.duration_since(progress.last_progress) >= LEG_STALL);
        assert_eq!(
            progress
                .account_for_gap(later + MAX_REPORT_PAUSE, false, 2, &mut record)
                .unwrap(),
            Duration::ZERO
        );
        assert_eq!(events.len(), 4);
    }

    #[test]
    fn delayed_first_report_of_0_2_45_leaves_time_for_motion() {
        let leg = RouteLeg {
            origin: [-82099, 149635, -3129],
            waypoint: [-82312, 150184, -3112],
            next: None,
            source: WalkMode::Route,
        };
        let mut observation = MovementObservation::for_leg(831, 581, &leg);
        let limit = leg_timeout(leg.origin, leg.waypoint);
        assert_eq!(observation.position_timeout(true, limit), LEG_START_TIMEOUT);
        observation.client.as_mut().unwrap().observed_tick = Some(211870984);
        let delay = Duration::from_millis(31995);
        assert!(delay < observation.position_timeout(true, limit));
        assert!(delay > limit);
        let now = Instant::now();
        let mut progress = Progress::new(&leg, now);
        assert!(progress.resume_after_delay(now + delay));
        progress.observe([-82134, 149726, -3129], leg.waypoint, now + delay);
        assert_eq!(progress.started, now + delay);
        assert!(!progress.resume_after_delay(now + delay + POLL_INTERVAL));
        progress.observe(
            [-82309, 150177, -3129],
            leg.waypoint,
            now + Duration::from_millis(34202),
        );
        assert!(
            progress.last_progress.duration_since(progress.started)
                < observation.position_timeout(false, limit)
        );
        assert!(progress.best_distance <= LEG_TOLERANCE_SQUARED);
    }

    #[test]
    fn passage_progress_accumulates_forward_steps_and_ignores_sideways_drift() {
        let link = Passage {
            start: [-84008, 151784, -3112],
            end: [-84008, 152024, -3112],
        };
        let leg = RouteLeg {
            origin: link.start,
            waypoint: link.end,
            next: None,
            source: WalkMode::Route,
        };
        let mut observation = MovementObservation::for_leg(1, 1, &leg);
        let client = observation.client.as_mut().unwrap();
        client.return_corridor = Some(link);
        client.observed_tick = Some(1);
        for (tick, x, y, stalled) in [
            (100, -84009, 151869, false),
            (1600, -84008, 151869, true),
            (1700, -84008, 151871, true),
            (1800, -84008, 151873, false),
            (3300, -84007, 151873, true),
        ] {
            let position: Position = [x, y, -3129];
            let payload: Vec<_> = position
                .into_iter()
                .chain([0])
                .flat_map(i32::to_le_bytes)
                .collect();
            client.observe(10, tick, &payload).unwrap();
            assert_eq!(client.passage_stalled(LEG_STALL), stalled);
        }
    }

    #[test]
    fn validation_jump_of_0_2_73_does_not_accelerate_the_next_turn() {
        let leg = RouteLeg {
            origin: [-81720, 151630, -3129],
            waypoint: [-80920, 150664, -3032],
            next: Some([-80800, 150664, -3032]),
            source: WalkMode::Route,
        };
        let start = Instant::now();
        let mut progress = Progress::new(&leg, start);
        progress.observe(
            [-81670, 151570, -3129],
            leg.waypoint,
            start + Duration::from_millis(500),
        );
        let now = start + Duration::from_millis(1703);
        progress.observe([-81210, 151010, -3117], leg.waypoint, now);
        assert!(progress.speed() > 400.0);
        progress.reset_speed(now);
        assert_eq!(progress.speed(), 0.0);
        assert_eq!(progress.started, start);
        progress.observe(
            [-81066, 150839, -3044],
            leg.waypoint,
            now + Duration::from_millis(1200),
        );
        assert!((140.0..200.0).contains(&progress.speed()));
    }

    #[test]
    fn hybrid_of_0_2_73_separates_shortened_commands_from_intermediate_points() {
        for (origin, goal, end, position, expected) in [
            (
                [-81541, 153726, -3178],
                [-81544, 153464, -3160],
                [-81544, 153720, -3168],
                [-81541, 153726, -3178],
                true,
            ),
            (
                [-78218, 151949, -3010],
                [-78200, 151464, -2904],
                [-78200, 151560, -3000],
                [-78200, 151566, -3001],
                true,
            ),
            (
                [-83937, 152375, -3129],
                [-84344, 152376, -3112],
                [-84200, 152376, -3120],
                [-84193, 152375, -3129],
                true,
            ),
            (
                [-80780, 150772, -3035],
                [-80776, 150696, -3032],
                [-80776, 150776, -3032],
                [-80780, 150772, -3035],
                true,
            ),
            (
                [-79758, 153718, -3178],
                [-79752, 153560, -3144],
                [-79752, 153720, -3168],
                [-79758, 153718, -3178],
                true,
            ),
            (
                [-83827, 152869, -3178],
                [-83002, 153008, -3168],
                [-83272, 152904, -3168],
                [-83278, 152903, -3178],
                false,
            ),
            ([0, 0, 0], [300, 0, 0], [12, 0, 0], [10, 0, 0], false),
            ([0, 0, 0], [300, 0, 0], [288, 0, 0], [286, 0, 0], false),
            ([0, 0, 0], [300, 0, 0], [128, 0, 0], [99, 0, 0], false),
        ] {
            let leg = RouteLeg {
                origin,
                waypoint: goal,
                next: None,
                source: WalkMode::Route,
            };
            let mut sample = MovementObservation::for_leg(1, 2, &leg);
            sample.destination = Some(end);
            assert_eq!(sample.fresh_sample(None), None);
            assert_eq!(
                sample.clipped_endpoint(goal, position).is_some(),
                expected,
                "{origin:?}"
            );
        }
    }

    #[test]
    fn server_reports_never_replace_client_position() {
        let leg = RouteLeg {
            origin: [152, 152, 0],
            waypoint: [552, 152, 0],
            next: None,
            source: WalkMode::Route,
        };
        let mut sample = MovementObservation::for_leg(1, 2, &leg);
        sample.destination = Some([544, 152, 0]);
        sample.actual = Some(("Stopped", leg.origin));
        assert_eq!(sample.fresh_sample(None), None);
        sample.client.as_mut().unwrap().observed_tick = Some(100);
        let before = sample;
        sample.latest_revision += 1;
        sample.client.as_mut().unwrap().report = Some((101, [400, 152, 0]));
        sample.actual = Some(("PositionValidated", [240, 152, 0]));
        assert_eq!(
            sample.fresh_sample(Some(before)),
            Some((CLIENT_REPORT, [400, 152, 0]))
        );
        assert_eq!(sample.fresh_sample(Some(sample)), None);
        let validated = sample;
        sample.client.as_mut().unwrap().report = Some((102, [250, 152, 0]));
        assert_eq!(
            sample.fresh_sample(Some(validated)),
            Some((CLIENT_REPORT, [250, 152, 0]))
        );
    }

    #[test]
    fn reports_in_one_tick_keep_the_last_position_without_replaying_duplicates() {
        let leg = RouteLeg {
            origin: [-82996, 152995, -3178],
            waypoint: [-82968, 153928, -3168],
            next: Some([-81960, 153848, -3168]),
            source: WalkMode::Route,
        };
        let mut observation = MovementObservation::for_leg(497, 440, &leg);
        observation.client.as_mut().unwrap().observed_tick = Some(221801546);
        let before_reports = observation;
        let first: Position = [-82974, 153919, -3178];
        let last: Position = [-82972, 153922, -3178];
        for (tick, point, expected) in [
            (221801546, first, None),
            (221806859, first, Some(first)),
            (221806859, last, Some(last)),
            (221806859, last, None),
            (221806858, first, None),
            (221806860, last, Some(last)),
        ] {
            let previous = observation;
            let payload: Vec<_> = point
                .into_iter()
                .chain([0])
                .flat_map(i32::to_le_bytes)
                .collect();
            observation
                .client
                .as_mut()
                .unwrap()
                .observe(10, tick, &payload)
                .unwrap();
            assert_eq!(
                observation.fresh_sample(Some(previous)),
                expected.map(|p| (CLIENT_REPORT, p))
            );
            if expected == Some(last) && tick == 221806859 {
                // Если оба отчёта попали в один опрос, видна последняя позиция.
                assert_eq!(
                    observation.fresh_sample(Some(before_reports)),
                    Some((CLIENT_REPORT, last))
                );
            }
        }
        assert_eq!(observation.client.unwrap().report, Some((221806860, last)));
    }

    #[test]
    #[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
    fn guildsman_turn_replans_from_either_last_report_of_0_2_49() {
        let mut run = flat_navigation();
        let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        nav.city_sectors(
            [-82376, 151080, -3120],
            crate::navigation::CityBounds {
                center: [-82000, 151000],
                radius: 4096,
            },
        )
        .unwrap();
        let leg = RouteLeg {
            origin: [-82996, 152995, -3178],
            waypoint: [-82968, 153928, -3168],
            next: Some([-81960, 153848, -3168]),
            source: WalkMode::Route,
        };
        let actor = test_scene(leg.origin, &[[-81904, 153824, -3176]]).actors[0];
        run.navigator = Some(nav);
        for position in [[-82974, 153919, -3178], [-82972, 153922, -3178]] {
            let sample = LegSample {
                position,
                source: CLIENT_REPORT,

                stalled: false,
                turn_distance: 24,
            };
            let outcome = run
                .evaluate_position(&leg, actor, actor, 80, sample)
                .unwrap();
            assert!(matches!(
                outcome,
                Some(LegOutcome::Replan {
                    position: actual,
                    reason: ReplanReason::TurnClearance,
                    ..
                }) if actual == position
            ));
            let path = run
                .plan_route(position, actor, 80, 2, None, &mut |_| Ok(()))
                .unwrap();
            assert_eq!(path.len(), 1);
            assert!(run
                .navigator
                .as_mut()
                .unwrap()
                .can_walk(position, path[0])
                .unwrap());
            assert!(distance_squared(path[0], actor.position) <= 80 * 80);
        }
    }

    #[test]
    fn mapped_progress_replays_the_first_leg_of_0_2_38() {
        let leg = RouteLeg {
            origin: [-84984, 150760, -3104],
            waypoint: [-84984, 149736, -3104],
            next: None,
            source: WalkMode::Single,
        };
        let mut observation = MovementObservation::for_leg(113, 10, &leg);
        let limit = leg_timeout(leg.origin, leg.waypoint);
        assert_eq!(observation.position_timeout(true, limit), LEG_START_TIMEOUT);
        assert_eq!(observation.position_timeout(false, limit), limit);

        let client = observation.client.as_mut().unwrap();
        client.observe(8, 201544875, &[]).unwrap();
        let mut observed = vec![1];
        for coordinate in leg.waypoint.into_iter().chain(leg.origin) {
            observed.extend(coordinate.to_le_bytes());
        }
        client.observe(9, 201544890, &observed).unwrap();
        assert_eq!(
            observation.position_timeout(true, limit),
            FIRST_REPORT_TIMEOUT
        );
        assert_eq!(observation.fresh_sample(None), None);
        observation.destination = Some([-84984, 149736, -3120]);
        let started = Instant::now();
        let mut progress = Progress::new(&leg, started);
        for (tick, y, z) in [
            (201544890, 149736, -3104),
            (201545062, 150759, -3106),
            (201546265, 150561, -3117),
            (201547468, 150339, -3119),
            (201548671, 150115, -3120),
            (201549875, 149892, -3120),
        ] {
            let previous = observation;
            let position: Position = [-84984, y, z];
            let mut payload = Vec::new();
            for value in position.into_iter().chain([0]) {
                payload.extend(value.to_le_bytes());
            }
            observation
                .client
                .as_mut()
                .unwrap()
                .observe(10, tick, &payload)
                .unwrap();
            let sample = observation.fresh_sample(Some(previous));
            if tick == 201544890 {
                // Отчёт с отметкой самой отправки не доказывает продвижение.
                assert!(sample.is_none());
                continue;
            }
            assert_eq!(sample, Some((CLIENT_REPORT, position)));
            assert!(observation.fresh_sample(Some(observation)).is_none());
            progress.observe(
                position,
                leg.waypoint,
                started + Duration::from_millis(tick - 201544875),
            );
        }
        assert_eq!(progress.last_report, Some([-84984, 149892, -3120]));
        assert_eq!(progress.last_progress, started + LEG_START_TIMEOUT);
        assert!(leg_timeout(leg.origin, leg.waypoint) > LEG_START_TIMEOUT);
        let previous = observation;
        observation.actual = Some(("Stopped", leg.waypoint));
        assert_eq!(observation.fresh_sample(Some(previous)), None);
    }

    #[test]
    fn preview_survives_selection_only_when_route_inputs_match() {
        let mut run = flat_navigation();
        let before = test_scene([152, 152, 0], &[[552, 152, 0], [552, 552, 0]]);
        for change in 0..=3 {
            let mut candidate = run
                .nearest_reachable(&before, 80, None, &mut |_| Ok(()))
                .unwrap()
                .unwrap();
            let mut after = test_scene(before.own.position, &[[552, 152, 0], [552, 552, 0]]);
            after.target_id = candidate.actor.id;
            after.revision += 1;
            match change {
                1 => after.own.position[0] += 16,
                2 => after.actors[0].position[0] += 16,
                3 => after.actors[1].position = [352, 152, 0],
                _ => {}
            }
            candidate.confirm(&before, &after).unwrap();
            assert_eq!(candidate.preview.is_some(), change == 0);
            if change == 0 {
                let mut log = Vec::new();
                run.plan_route(
                    after.own.position,
                    candidate.actor,
                    80,
                    1,
                    candidate.preview,
                    &mut |line| {
                        log.push(line.to_owned());
                        Ok(())
                    },
                )
                .unwrap();
                assert!(log[0].starts_with("event=route_reused "));
                assert!(!log
                    .iter()
                    .any(|entry| entry.starts_with("event=route_search ")));
            }
        }
    }

    #[test]
    fn npc_interaction_requires_matching_events_in_order() {
        let mut run = flat_navigation();
        let mut selection = Evidence::Selection {
            target: 30,
            before: 72,
            approach: None,
            dialog: None,
            linked: None,
        };
        let event = move |revision: u32, kind: u16, object: u32, target: u32| {
            let mut payload = run.session_id.to_le_bytes().to_vec();
            payload.extend(revision.to_le_bytes());
            payload.extend(2u16.to_le_bytes());
            payload.extend(kind.to_le_bytes());
            if kind == 26 {
                payload.extend(object.to_le_bytes());
                payload.extend(target.to_le_bytes());
                payload.extend(3000i32.to_le_bytes());
                payload.extend([0; 12]);
            } else {
                payload.extend(target.to_le_bytes());
                payload.extend(0u32.to_le_bytes());
                payload.extend(1u16.to_le_bytes());
                payload.extend(0u32.to_le_bytes());
            }
            payload
        };
        for payload in [
            event(72, 26, run.own_id, 30),
            event(73, 32, 0, 30),
            event(74, 26, 99, 30),
            event(75, 32, 0, 30),
            event(76, 26, 99, 31),
            event(77, 32, 0, 30),
            event(86, 26, run.own_id, 30),
            event(86, 32, 0, 30),
            event(87, 32, 0, 31),
        ] {
            run.observe(&payload, &mut selection).unwrap();
            assert!(matches!(
                selection,
                Evidence::Selection { dialog: None, .. }
            ));
        }
        let mut world = test_scene([152, 152, 0], &[]);
        world.revision = 87;
        assert!(selection.confirmed_dialog(&world).is_none());
        world.target_id = 30;
        assert_eq!(
            selection.confirmed_dialog(&world),
            Some((87, "approach_and_selection"))
        );
        let mut action = Evidence::Dialog {
            target: 30,
            before: 172,
            approach: None,
            opened: None,
            linked: None,
        };
        run.observe(&event(173, 26, run.own_id, 30), &mut action)
            .unwrap();
        run.observe(&event(174, 32, 0, 5), &mut action).unwrap();
        assert!(action.confirmed_dialog(&world).is_none());
        world.revision = 174;
        assert_eq!(
            action.confirmed_dialog(&world),
            Some((174, "approach_and_selection"))
        );
        world.actors.push(ActorSummary { id: 5, ..world.own });
        assert!(action.confirmed_dialog(&world).is_none());
        world.actors.clear();
        run.observe(&event(175, 26, run.own_id, 31), &mut action)
            .unwrap();
        assert!(action.confirmed_dialog(&world).is_none());
        let mut dialog = event(88, 32, 0, 30);
        run.observe(&dialog, &mut selection).unwrap();
        assert!(matches!(
            selection,
            Evidence::Selection {
                dialog: Some(88),
                ..
            }
        ));
        dialog.pop();
        assert!(run.observe(&dialog, &mut selection).is_err());
    }

    #[test]
    #[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
    fn approach_keeps_a_margin_for_the_last_report_of_0_2_41() {
        let mut navigator = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        let target = [-84816, 151008, -3127];
        let start = [-84984, 150968, -3096];
        let Route::Found(points) = navigator.route(start, target, 80).unwrap() else {
            panic!("Не найден последний отрезок пути");
        };
        let end = *points.last().unwrap();
        let report = [end[0] + 4, end[1] - 6, end[2] - 17];
        assert!(distance_squared(report, target) <= 80 * 80, "{points:?}");
        assert!(navigator.can_walk(points[points.len() - 2], end).unwrap());
        assert!(navigator.clear_to_target(report, target).unwrap());
        let Route::Found(short) = navigator
            .route([-84792, 150936, -3120], target, 30)
            .unwrap()
        else {
            panic!("Не найден короткий подход к NPC");
        };
        let end = *short.last().unwrap();
        assert!(distance_squared(end, target) <= 20 * 20);
        assert!(distance_squared([end[0] + 4, end[1] - 6, end[2] - 17], target) <= 30 * 30);
    }

    #[test]
    fn approach_excludes_each_side_once_and_keeps_regular_routes_available() {
        let mut run = flat_navigation();
        let nav = run.navigator.as_mut().unwrap();
        let goal = [552, 552, 0];
        let origin = [440, 552, 0];
        let mut sides = ApproachSides::default();
        for (x, y, expected) in [
            (1, 0, "E"),
            (1, 1, "SE"),
            (0, 1, "S"),
            (-1, 1, "SW"),
            (-1, 0, "W"),
            (-1, -1, "NW"),
            (0, -1, "N"),
            (1, -1, "NE"),
        ] {
            assert_eq!(
                sides.exclude([552 + x * 64, 552 + y * 64, 0], goal),
                expected
            );
        }
        assert_eq!(
            nav.alternate_approach(origin, goal, 80, sides).unwrap(),
            Route::Unreachable
        );
        assert!(nav.actors_clear(origin, goal));
        assert!(matches!(
            nav.route(origin, goal, 80).unwrap(),
            Route::Found(_)
        ));
    }

    #[test]
    fn distant_npc_updates_keep_the_route_until_the_neighborhood() {
        let mut run = flat_navigation();
        let leg = RouteLeg {
            origin: [152, 152, 0],
            waypoint: [1080, 152, 0],
            next: None,
            source: WalkMode::Route,
        };
        let anchor = test_scene(leg.origin, &[[1144, 152, 0]]).actors[0];
        let report = |x| LegSample {
            position: [x, 152, 0],
            source: CLIENT_REPORT,

            stalled: false,
            turn_distance: LEG_TOLERANCE,
        };
        let mut npc = anchor;
        for step in 1..=40 {
            npc.position[1] += 4;
            assert!(run
                .evaluate_position(&leg, anchor, npc, 80, report(152 + 16 * step))
                .unwrap()
                .is_none());
        }
        assert!(matches!(
            run.evaluate_position(&leg, anchor, npc, 80, report(900)).unwrap(),
            Some(LegOutcome::Replan { target, reason: ReplanReason::TargetMoved, .. })
                if target.position == npc.position
        ));
        // Проход рядом с текущей целью засчитывается до достижения старой точки.
        npc.position = [522, 152, 0];
        assert!(matches!(
            run.evaluate_position(&leg, anchor, npc, 80, report(500)).unwrap(),
            Some(LegOutcome::Arrived(_, _, current)) if current == npc.position
        ));
        npc.position = [1144, 312, 0];
        run.navigator
            .as_mut()
            .unwrap()
            .update_actors([[640, 152, 0]].into_iter());
        assert!(matches!(
            run.evaluate_position(&leg, anchor, npc, 80, report(500))
                .unwrap(),
            Some(LegOutcome::Replan {
                reason: ReplanReason::ActorBlocking,
                ..
            })
        ));
    }

    #[test]
    #[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
    fn alternate_approach_replays_both_finishes_of_0_2_44() {
        let mut run = flat_navigation();
        run.navigator = Some(Navigator::new(
            std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap(),
        ));
        for (origin, waypoint, position, goal, neighbor) in [
            (
                [-83213, 150804, -3129],
                [-83192, 150840, -3112],
                [-83195, 150834, -3129],
                [-83123, 150868, -3120],
                [-83160, 150844, -3127],
            ),
            (
                [-84648, 150753, -3129],
                [-84648, 150760, -3112],
                [-84648, 150753, -3129],
                [-84624, 150832, -3129],
                [-84696, 150888, -3120],
            ),
        ] {
            let world = test_scene(origin, &[goal, neighbor]);
            let target = world.actors[0];
            run.update_actors(&world, target.id);
            let leg = RouteLeg {
                origin,
                waypoint,
                next: None,
                source: WalkMode::Route,
            };
            let report = LegSample {
                position,
                source: CLIENT_REPORT,

                stalled: false,
                turn_distance: LEG_TOLERANCE,
            };
            assert!(matches!(
                run.evaluate_position(&leg, target, target, 80, report)
                    .unwrap(),
                Some(LegOutcome::Replan {
                    reason: ReplanReason::ApproachSide,
                    ..
                })
            ));
            let nav = run.navigator.as_mut().unwrap();
            let mut sides = ApproachSides::default();
            let excluded = sides.exclude(position, goal);
            let Route::Found(path) = nav.alternate_approach(position, goal, 80, sides).unwrap()
            else {
                panic!("Не найден обход к {goal:?}");
            };
            let mut from = position;
            for point in path {
                assert!(nav.can_walk(from, point).unwrap());
                from = point;
            }
            assert_ne!(sides.exclude(from, goal), excluded);
            assert!(distance_squared(from, goal) <= 64 * 64);
            assert!(nav.clear_to_target(from, goal).unwrap());
            assert!(distance_squared([from[0] - 3, from[1] - 6, from[2] - 17], goal) <= 80 * 80);
        }
    }

    #[test]
    fn client_at_the_goal_finishes_a_single_approach() {
        let mut run = flat_navigation();
        let target = test_scene([152, 152, 0], &[[552, 152, 0]]).actors[0];
        let leg = RouteLeg {
            origin: [152, 152, 0],
            waypoint: [488, 152, 0],
            next: None,
            source: WalkMode::Single,
        };
        let report = |source| LegSample {
            position: leg.waypoint,
            source,

            stalled: true,
            turn_distance: LEG_TOLERANCE,
        };
        assert!(matches!(
            run.evaluate_position(&leg, target, target, 80, report(CLIENT_REPORT))
                .unwrap(),
            Some(LegOutcome::Arrived(_, CLIENT_REPORT, _))
        ));
    }

    #[test]
    fn counter_limits_do_not_grant_proximity_or_ignore_actors() {
        let mut run = flat_navigation();
        let nav = run.navigator.as_mut().unwrap();
        let goal = [302, 152, 0];
        let stand = [152, 152, 0];
        assert!(!nav.can_request_dialog(stand, goal).unwrap());
        assert_eq!(
            nav.dialog_approach(stand, goal, false).unwrap(),
            Route::Found(vec![])
        );
        assert!(nav.can_request_dialog(stand, goal).unwrap());
        assert!(!nav.can_request_dialog([151, 152, 0], goal).unwrap());
        assert!(!nav.can_request_dialog([200, 152, 41], goal).unwrap());
        assert!(!nav.can_request_dialog(stand, [300, 152, 0]).unwrap());
        nav.update_actors(std::iter::once(stand));
        assert!(!nav.can_request_dialog(stand, goal).unwrap());
        nav.reset_obstacles();
        nav.update_actors(std::iter::empty());
        assert!(!nav.can_request_dialog(stand, goal).unwrap());
    }

    #[test]
    fn selection_skips_unreachable_targets_before_sending_commands() {
        let mut run = flat_navigation();
        let mut world = test_scene(
            [152, 152, 0],
            &[[352, 152, 256], [152, 552, 0], [552, 152, 0]],
        );
        world.actors.reverse();
        let mut log = Vec::new();
        let chosen = run
            .nearest_reachable(&world, 80, None, &mut |event| {
                log.push(event.to_owned());
                Ok(())
            })
            .unwrap()
            .unwrap();
        assert_eq!(chosen.actor.id, 3);
        assert!(log
            .iter()
            .any(|entry| entry.starts_with("event=target_skipped target_id=2 ")));
        let next = run
            .nearest_reachable(&world, 30, Some(&[3]), &mut |_| Ok(()))
            .unwrap()
            .unwrap();
        assert_eq!(next.actor.id, 4);
        run.navigator = None;
        let direct = run
            .nearest_reachable(&world, 80, None, &mut |_| Ok(()))
            .unwrap()
            .unwrap();
        assert_eq!(direct.actor.id, 2);
    }

    fn test_scene(origin: Position, positions: &[Position]) -> WorldSnapshot {
        let own = ActorSummary {
            id: 1,
            kind: 1,
            position: origin,
            dead: false,
            attackable: false,
        };
        WorldSnapshot {
            run_dir: None,
            doors_revision: None,
            generation: 1,
            revision: 1,
            own,
            own_name: String::new(),
            target_id: 0,
            actors: positions
                .iter()
                .enumerate()
                .map(|(index, &position)| ActorSummary {
                    id: index as u32 + 2,
                    kind: 2,
                    position,
                    dead: false,
                    attackable: false,
                })
                .collect(),
        }
    }

    #[test]
    #[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
    fn pawn_turn_has_room_before_the_long_leg_of_0_2_39() {
        let mut navigator = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        let start = [-85016, 150760, -3104];
        let target = [-84816, 151008, -3127];
        let Route::Found(points) = navigator.route(start, target, 80).unwrap() else {
            panic!("Не найден обход стены");
        };
        let turn = points[1];
        let next = points[2];
        assert!(turn[1] <= 149320, "{points:?}");
        let old_position = [-84921, 149342, -3125];
        assert!(navigator.can_walk(old_position, next).unwrap());
        assert!(!navigator.can_turn(old_position, turn, next).unwrap());
        assert!(navigator
            .can_turn([-84921, 149326, -3125], turn, next)
            .unwrap());
        for offset in [-16, 16] {
            assert!(navigator
                .can_walk([turn[0], turn[1] + offset, turn[2]], next)
                .unwrap());
        }
        let mut previous = start;
        for point in points {
            assert!(navigator.can_walk(previous, point).unwrap());
            previous = point;
        }
        assert!(navigator.block_exit(old_position, next).unwrap());
        let Route::Found(detour) = navigator.route(old_position, target, 80).unwrap() else {
            panic!("Не найден выход от стены");
        };
        assert!(detour[0][1] <= 149320);
        assert!(navigator.can_walk(old_position, detour[0]).unwrap());
        assert!(!navigator.can_walk(old_position, next).unwrap());
    }

    #[test]
    #[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
    fn monument_and_door_recover_from_reports_of_0_2_46() {
        let mut run = flat_navigation();
        run.navigator = Some(Navigator::new(
            std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap(),
        ));
        let report = |position| LegSample {
            position,
            source: CLIENT_REPORT,

            stalled: false,
            turn_distance: LEG_TOLERANCE,
        };
        let monument = [-84816, 151008, -3127];
        for (origin, position) in [
            ([-84792, 150952, -3120], [-84795, 150986, -3129]),
            ([-84627, 150866, -3129], [-84794, 150987, -3129]),
        ] {
            let target = test_scene(origin, &[monument]).actors[0];
            let leg = RouteLeg {
                origin,
                waypoint: [-84808, 151000, -3112],
                next: None,
                source: WalkMode::Route,
            };
            let sample = report(position);
            assert!(matches!(
                run.evaluate_position(&leg, target, target, 30, sample)
                    .unwrap(),
                Some(LegOutcome::Replan {
                    reason: ReplanReason::ApproachSide,
                    ..
                })
            ));
            let nav = run.navigator.as_mut().unwrap();
            let mut sides = ApproachSides::default();
            sides.exclude(position, monument);
            let Route::Found(points) = nav
                .alternate_approach(position, monument, 30, sides)
                .unwrap()
            else {
                panic!("Нет обхода монумента");
            };
            assert!(!nav.actors_clear(position, monument));
            let mut previous = position;
            for point in points {
                assert!(nav.can_walk(previous, point).unwrap());
                previous = point;
            }
            assert!(distance_squared(previous, monument) <= 900);
            nav.reset_obstacles();
            assert!(nav.actors_clear(position, monument));
        }
        let nav = run.navigator.as_mut().unwrap();
        nav.update_actors([[-80430, 150694, -3040], [-80324, 150762, -3039]].into_iter());
        let position = [-80754, 150780, -3035];
        let target = test_scene(position, &[[-80555, 150387, -3040]]).actors[0];
        let next = [-80776, 150616, -3032];
        let leg = RouteLeg {
            origin: [-80737, 150794, -3033],
            waypoint: [-80776, 150760, -3024],
            next: Some(next),
            source: WalkMode::Route,
        };
        assert!(!nav.can_walk(position, next).unwrap());
        let sample = report(position);
        assert!(matches!(
            run.evaluate_position(&leg, target, target, 80, sample)
                .unwrap(),
            Some(LegOutcome::Replan {
                reason: ReplanReason::TurnClearance,
                ..
            })
        ));
        let nav = run.navigator.as_mut().unwrap();
        let Route::Found(points) = nav.route(position, target.position, 80).unwrap() else {
            panic!("Не найден путь через дверь");
        };
        assert!(nav.can_walk(position, points[0]).unwrap());
    }

    #[test]
    #[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
    fn guard_turn_replans_from_the_actual_position_of_0_2_40() {
        let mut run = flat_navigation();
        let mut navigator = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        navigator.update_actors([[-83520, 149262, -3120], [-83524, 149488, -3127]].into_iter());
        let position = [-83518, 149225, -3121];
        let target = test_scene(position, &[[-84816, 151008, -3127]]).actors[0];
        let next = [-83480, 149272, -3104];
        let leg = RouteLeg {
            origin: [-83902, 149320, -3124],
            waypoint: [-83512, 149224, -3104],
            next: Some(next),
            source: WalkMode::Single,
        };
        assert!(navigator.can_walk(leg.waypoint, next).unwrap());
        assert!(navigator.clear_to_target(position, next).unwrap());
        assert!(!navigator.actors_clear(position, next));
        let Route::Found(points) = navigator
            .route([-84984, 150968, -3096], target.position, 80)
            .unwrap()
        else {
            panic!("Не найден обход ворот");
        };
        assert!(navigator
            .can_merge([-84984, 150101, -3120], points[1])
            .unwrap());
        assert!(!navigator
            .can_merge([-84933, 149458, -3124], points[2])
            .unwrap());
        assert_ne!(points[3], leg.waypoint);
        assert!(navigator.can_merge(points[3], points[4]).unwrap());
        // Та же погрешность, что в отчёте клиента у стражника.
        let actual = [points[3][0] - 6, points[3][1] + 1, points[3][2] - 17];
        assert!(navigator.can_turn(actual, points[3], points[4]).unwrap());
        run.navigator = Some(navigator);
        let sample = LegSample {
            position,
            source: CLIENT_REPORT,

            stalled: false,
            turn_distance: LEG_TOLERANCE,
        };
        assert!(matches!(
            run.evaluate_position(&leg, target, target, 80, sample).unwrap(),
            Some(LegOutcome::Replan { position: observed, reason: ReplanReason::ActorBlocking, .. })
                if observed == position
        ));
        let detour = run
            .plan_route(position, target, 80, 2, None, &mut |_| Ok(()))
            .unwrap();
        assert_ne!(detour[0], leg.waypoint);
        assert!(run
            .navigator
            .as_mut()
            .unwrap()
            .can_walk(position, detour[0])
            .unwrap());
    }

    #[test]
    fn actor_on_next_leg_of_0_2_58_triggers_an_early_detour() {
        let mut run = flat_navigation();
        let leg = RouteLeg {
            origin: [152, 152, 0],
            waypoint: [312, 152, 0],
            next: Some([312, 408, 0]),
            source: WalkMode::Route,
        };
        let position = [256, 152, 0];
        let target = test_scene(position, &[[312, 504, 0]]).actors[0];
        run.navigator
            .as_mut()
            .unwrap()
            .update_actors(std::iter::once([312, 360, 0]));
        let report = LegSample {
            position,
            source: CLIENT_REPORT,

            stalled: false,
            turn_distance: 72,
        };
        assert!(matches!(
            run.evaluate_position(&leg, target, target, 80, report)
                .unwrap(),
            Some(LegOutcome::Replan {
                reason: ReplanReason::ActorBlocking,
                ..
            })
        ));
    }

    #[test]
    fn turn_of_0_2_58_uses_the_last_report_before_the_corner() {
        let leg = RouteLeg {
            origin: [-84775, 151681, -3129],
            waypoint: [-84792, 151496, -3112],
            next: Some([-84600, 151272, -3112]),
            source: WalkMode::Route,
        };
        let position = [-84782, 151606, -3129];
        let remaining = distance_squared(position, leg.waypoint);
        let start = Instant::now();
        let mut progress = Progress::new(&leg, start);
        let interval = Duration::from_millis(804);
        progress.observe(position, leg.waypoint, start + interval);
        let limit = progress.observed_turn_distance(&leg, interval, 14);
        assert!(u128::from(limit).pow(2) >= remaining);
        assert!(limit > leg.turn_distance(progress.speed()));
        assert_eq!(
            progress.observed_turn_distance(&leg, LEG_STALL, 14),
            leg.turn_distance(progress.speed())
        );
    }

    #[test]
    fn open_right_angle_of_0_2_71_uses_the_previous_report_window() {
        let leg = RouteLeg {
            origin: [232, 152, 0],
            waypoint: [552, 152, 0],
            next: Some([552, 552, 0]),
            source: WalkMode::Route,
        };
        let now = Instant::now();
        let mut progress = Progress::new(&leg, now);
        progress.observe([392, 152, 0], leg.waypoint, now + Duration::from_secs(1));
        let limit = progress.observed_turn_distance(&leg, Duration::from_millis(930), 10);
        assert!(limit >= 160, "окно поворота {limit} меньше оставшихся 160");
    }

    #[test]
    fn slope_of_0_2_72_requires_a_slow_step_against_the_grade() {
        let leg = RouteLeg {
            origin: [-78203, 151581, -2991],
            waypoint: [-78200, 151192, -2824],
            next: Some([-78072, 151112, -2704]),
            source: WalkMode::Route,
        };
        let mut client = MovementObservation::for_leg(1, 2755, &leg).client.unwrap();
        client.observed_tick = Some(100);
        let point = [-78201, 151566, -3000];
        client.report = Some((428, point));
        assert!(client.slope_mismatch());
        for report in [
            None,
            Some((100, point)),
            Some((2000, point)),
            Some((428, leg.origin)),
            Some((428, [-78201, 151566, -2982])),
            Some((428, [-78201, 151480, -3000])),
        ] {
            client.report = report;
            assert!(!client.slope_mismatch());
        }
        client.report = Some((428, point));
        client.destination[2] = leg.origin[2];
        assert!(!client.slope_mismatch());
    }

    #[test]
    fn short_stop_requires_two_distinct_reports_at_the_previous_endpoint() {
        let leg = RouteLeg {
            origin: [-85222, 153041, -3157],
            waypoint: [-84975, 153337, -3160],
            next: None,
            source: WalkMode::Route,
        };
        let previous = Some(([-85210, 153059, -3144], leg.origin));
        let point = [-85211, 153058, -3157];
        let mut client = MovementObservation::for_leg(1, 2995, &leg).client.unwrap();
        client.observed_tick = Some(100);
        client.progress_anchor = Some((256, point));
        client.report = Some((272, point));
        assert!(client.ended_at_previous_waypoint(previous));
        assert!(!client.ended_at_previous_waypoint(None));
        assert!(!client.ended_at_previous_waypoint(Some((leg.waypoint, leg.origin))));
        for report in [
            None,
            Some((256, point)),
            Some((272, leg.origin)),
            Some((401, point)),
        ] {
            client.report = report;
            assert!(!client.ended_at_previous_waypoint(previous));
        }
    }

    #[test]
    fn approaching_a_turn_accelerates_polling_only_temporarily() {
        let mut leg = RouteLeg {
            origin: [152, 152, 0],
            waypoint: [1176, 152, 0],
            next: Some([1800, 216, 0]),
            source: WalkMode::Single,
        };
        let start = Instant::now();
        let mut progress = Progress::new(&leg, start);
        assert_eq!(progress.poll_interval(&leg, start), POLL_INTERVAL);
        let now = start + Duration::from_secs(5);
        let position = [1019, 152, 0];
        progress.observe(position, leg.waypoint, now);
        let limit = leg.turn_distance(progress.speed());
        assert!(limit > 157);
        assert_eq!(leg.turn_distance(0.0), LEG_TOLERANCE);
        assert_eq!(leg.turn_distance(500.0), 224);
        assert_eq!(
            progress.poll_interval(&leg, now + POLL_INTERVAL),
            Duration::from_millis(20)
        );
        assert_eq!(progress.poll_interval(&leg, now + LEG_STALL), POLL_INTERVAL);

        let mut run = flat_navigation();
        let target = test_scene(position, &[[1900, 216, 0]]).actors[0];
        let report = || LegSample {
            position,
            source: CLIENT_REPORT,

            stalled: false,
            turn_distance: limit,
        };
        assert!(matches!(
            run.evaluate_position(&leg, target, target, 80, report())
                .unwrap(),
            Some(LegOutcome::Turn(_))
        ));
        // Занят только ранний срез. До самой точки ещё можно идти.
        run.navigator
            .as_mut()
            .unwrap()
            .update_actors([[1300, 210, 0]].into_iter());
        assert!(run
            .evaluate_position(&leg, target, target, 80, report())
            .unwrap()
            .is_none());
        leg.next = Some([1176, 952, 0]);
        assert!(leg.turn_distance(progress.speed()) < 157);
    }

    #[test]
    fn column_loop_survives_target_changes_until_real_progress() {
        let mut motion = LocalMotion::default();
        let a = [-84808, 151918, -3129];
        let b = [-84808, 151969, -3129];
        for position in [a, b, a] {
            assert_eq!(motion.failure(position, [-84792, 151928, -3208]), None);
        }
        assert_eq!(motion.failure(b, [-84808, 151896, -3184]), Some(1));
        motion.tried.push([-84856, 151969, -3129]);
        motion.observe(a);
        assert_eq!(motion.tried.len(), 1);
        motion.observe([-84952, 151969, -3129]);
        assert!(motion.tried.is_empty());
        assert!(motion.anchor.is_none());
    }

    #[test]
    fn sacks_after_partial_progress_use_two_fresh_reports() {
        let leg = RouteLeg {
            origin: [-84113, 154230, -3178],
            waypoint: [-84184, 154136, -3168],
            next: None,
            source: WalkMode::Route,
        };
        let end = Some([-84152, 154200, -3160]);
        let mut history = CorrectionHistory::default();
        history.observe([-84152, 154203, -3168], Some([-84120, 154232, -3176]));
        history.refine([-84152, 154203, -3168], end);
        history.observe(leg.waypoint, end);
        assert!(history.repeated);
        let mut client = MovementObservation::for_leg(1, 2116, &leg).client.unwrap();
        client.observed_tick = Some(295149953);
        let prior = Some((295150890, [-84151, 154219, -3178]));
        client.report = Some((295151468, [-84151, 154221, -3178]));
        assert_eq!(history.obstacle(client, prior, end), end);
        assert_eq!(history.obstacle(client, client.report, end), None);
        client.report = Some((295151468, [-84151, 154209, -3178]));
        assert_eq!(history.obstacle(client, prior, end), None);
    }

    #[test]
    fn repeated_correction_at_sacks_requires_fresh_stationary_reports() {
        let leg = RouteLeg {
            origin: [-84151, 154221, -3178],
            waypoint: [-84184, 154136, -3168],
            next: Some([-84200, 154136, -3168]),
            source: WalkMode::Route,
        };
        let end = Some([-84152, 154200, -3160]);
        let mut history = CorrectionHistory::default();
        let mut client = MovementObservation::for_leg(1, 3453, &leg).client.unwrap();
        client.observed_tick = Some(282000859);
        let prior = Some((282002218, leg.origin));
        client.report = Some((282002358, leg.origin));
        history.observe(leg.waypoint, end);
        assert_eq!(history.obstacle(client, prior, end), None);
        history.observe(leg.waypoint, end);
        assert!(!history.repeated);
        history.observe([-84216, 154088, -3168], end);
        history.observe(leg.waypoint, end);
        assert!(history.repeated);
        assert_eq!(history.obstacle(client, prior, end), end);
        client.report = Some((282002359, leg.origin));
        assert_eq!(history.obstacle(client, prior, end), end);
        assert_eq!(history.obstacle(client, None, end), None);
        assert_eq!(history.obstacle(client, client.report, end), None);
        assert_eq!(history.obstacle(client, prior, None), None);
        client.report = Some((282002359, [-84151, 154210, -3178]));
        assert_eq!(history.obstacle(client, prior, end), None);
    }

    #[test]
    fn temporary_obstacle_grows_and_allows_leaving_the_blocked_area() {
        let mut run = flat_navigation();
        let nav = run.navigator.as_mut().unwrap();
        let center = [152, 280, 0];
        let start = [232, 152, 0];
        let goal = [232, 440, 0];
        assert_eq!(nav.avoid_obstruction(center, false).0, 64);
        assert!(nav.can_walk(start, goal).unwrap());
        assert_eq!(nav.avoid_obstruction(center, true).0, 96);
        assert!(!nav.can_walk(start, goal).unwrap());
        assert!(nav.can_walk([152, 260, 0], [152, 152, 0]).unwrap());
        let Route::Found(path) = nav.route(start, goal, 30).unwrap() else {
            panic!()
        };
        assert!(path.len() > 1);
        nav.reset_obstacles();
        assert!(nav.can_walk(start, goal).unwrap());
    }

    #[test]
    fn retreat_avoids_the_stalled_area_until_the_next_target() {
        let mut run = flat_navigation();
        let nav = run.navigator.as_mut().unwrap();
        let origin = [152, 152, 0];
        let wall = [152, 280, 0];
        let goal = [152, 440, 0];
        nav.avoid_after_retreat(wall);
        nav.update_actors(std::iter::empty());
        assert!(!nav.can_walk(origin, [168, 280, 0]).unwrap());
        assert!(nav.can_walk(wall, origin).unwrap());
        let Route::Found(path) = nav.route(origin, goal, 30).unwrap() else {
            panic!()
        };
        let mut last = origin;
        for point in path {
            assert!(nav.can_walk(last, point).unwrap());
            last = point;
        }
        assert!(distance_squared(last, goal) <= 30 * 30);
        nav.reset_obstacles();
        assert!(nav.can_walk(origin, goal).unwrap());
    }

    #[test]
    fn narrow_turn_waits_for_the_planned_cell() {
        let mut run = flat_navigation();
        let navigator = run.navigator.as_mut().unwrap();
        let waypoint = [152, 152, 0];
        let next = [320, 152, 0];
        for y in [136, 152] {
            assert!(navigator.block_exit([152, y, 0], [152, y - 16, 0]).unwrap());
        }
        assert!(!navigator.can_turn([152, 136, 0], waypoint, next).unwrap());
        assert!(navigator.can_turn([152, 150, 0], waypoint, next).unwrap());
    }

    #[test]
    #[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
    fn passage_requires_actual_motion_and_distinguishes_an_occupied_door() {
        let mut run = flat_navigation();
        let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        let origin = [-81912, 150840, -3120];
        let actor = test_scene(origin, &[[-79559, 150661, -3043]]).actors[0];
        nav.city_sectors(
            origin,
            crate::navigation::CityBounds {
                center: [-82000, 151000],
                radius: 4096,
            },
        )
        .unwrap();
        let Route::Found(points) = nav
            .route_with_passages(origin, actor.position, 80, &mut |_| Ok(()))
            .unwrap()
        else {
            panic!()
        };
        let link = points
            .iter()
            .find_map(|&point| nav.passage_to(point))
            .unwrap();
        let leg = RouteLeg {
            origin: link.start,
            waypoint: link.end,
            next: Some([link.end[0] + 16, link.end[1], link.end[2]]),
            source: WalkMode::Route,
        };
        run.navigator = Some(nav);
        let sample = |position, stalled| LegSample {
            position,
            source: CLIENT_REPORT,

            stalled,
            turn_distance: 24,
        };
        let mut events = Vec::new();
        let mut log = |line: &str| {
            events.push(line.to_owned());
            Ok(())
        };
        assert!(run
            .cross_passage(&leg, link, actor, 80, sample(link.start, false), &mut log)
            .unwrap()
            .is_none());
        run.navigator
            .as_mut()
            .unwrap()
            .update_actors(std::iter::once(link.end));
        assert!(matches!(
            run.cross_passage(&leg, link, actor, 80, sample(link.start, true), &mut log)
                .unwrap(),
            Some(LegOutcome::Replan {
                reason: ReplanReason::ActorBlocking,
                ..
            })
        ));
        run.navigator
            .as_mut()
            .unwrap()
            .update_actors(std::iter::empty());
        assert!(matches!(
            run.cross_passage(&leg, link, actor, 80, sample(link.end, false), &mut log)
                .unwrap(),
            Some(LegOutcome::Turn(_))
        ));
        assert!(matches!(
            run.cross_passage(&leg, link, actor, 80, sample(link.start, true), &mut log)
                .unwrap(),
            Some(LegOutcome::Replan {
                reason: ReplanReason::PassageRejected,
                ..
            })
        ));
        assert_eq!(events.len(), 3);
        assert!(events[0].starts_with("event=passage_occupied"));
        assert!(events[1].starts_with("event=passage_confirmed"));
        assert!(events[2].starts_with("event=passage_rejected"));
    }

    #[test]
    #[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
    fn selection_replays_the_isolated_npcs_of_0_2_37() {
        let mut run = flat_navigation();
        run.navigator = Some(Navigator::new(
            std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap(),
        ));
        let world = test_scene(
            [-84904, 149912, -3120],
            &[
                [-84401, 149606, -3127],
                [-84642, 149630, -3127],
                [-84661, 149989, -3127],
                [-84400, 149872, -3129],
            ],
        );
        let mut skipped = Vec::new();
        let result = run.nearest_reachable(&world, 80, None, &mut |entry| {
            if entry.starts_with("event=target_skipped ") {
                skipped.push(entry.to_owned());
            }
            Ok(())
        });
        assert!(result.unwrap().is_some());
        assert!(run.navigator.as_ref().unwrap().has_passages());
        assert_eq!(skipped.len(), 4);
        assert!(skipped[0].contains("target_id=4 "));

        // Остальные NPC в пределах 1200 единиц и два соседних с поворотом.
        // ID тестовые. У Martin (шаблон 30731) проверяем именно координаты.
        let martin = [-84624, 150832, -3129];
        let mut scene = world;
        for position in [
            [-84816, 151056, -3127],
            [-84816, 151008, -3127],
            [-84664, 150904, -3120],
            [-83520, 149262, -3120],
            [-83524, 149488, -3127],
            martin,
        ] {
            scene.actors.push(ActorSummary {
                id: scene.actors.len() as u32 + 2,
                kind: 2,
                position,
                dead: false,
                attackable: false,
            });
        }
        for (radius, visited) in [(80, None), (30, Some(&[][..]))] {
            let target = run
                .nearest_reachable(&scene, radius, visited, &mut |_| Ok(()))
                .unwrap()
                .unwrap();
            assert_eq!(target.actor.position, martin);
            let mut start = scene.own.position;
            let path = run
                .plan_route(start, target.actor, radius, 1, target.preview, &mut |_| {
                    Ok(())
                })
                .unwrap();
            assert!(path.len() > 1);
            let navigator = run.navigator.as_mut().unwrap();
            assert!(!navigator.can_walk(start, martin).unwrap());
            for point in path {
                assert!(navigator.can_walk(start, point).unwrap());
                start = point;
            }
            assert!(distance_squared(start, martin) <= u128::from(radius).pow(2));
            assert!(navigator.clear_to_target(start, martin).unwrap());
        }
    }

    #[test]
    fn mapped_distance_limit_is_inclusive_and_only_applies_with_geodata() {
        let mut run = flat_navigation();
        let mut world = test_scene([152, 152, 0], &[[1352, 152, 0]]);
        assert!(run
            .nearest_reachable(&world, 80, None, &mut |_| Ok(()))
            .unwrap()
            .is_some());
        world.actors[0].position[0] += 1;
        assert!(
            matches!(run.nearest_reachable(&world, 80, None, &mut |_| Ok(())),
            Err(error) if error.starts_with("ERR-IG-025"))
        );
        run.navigator = None;
        assert!(check_distance(600 * 600, run.distance_limit()).is_ok());
        assert!(check_distance(601 * 601, run.distance_limit()).is_err());
    }

    #[test]
    fn actor_crossing_a_live_leg_forces_a_detour_only_while_present() {
        let mut run = flat_navigation();
        let origin = [152, 152, 0];
        let target = ActorSummary {
            id: 2,
            kind: 2,
            position: [552, 152, 0],
            dead: false,
            attackable: false,
        };
        let blocker = ActorSummary {
            id: 3,
            position: [360, 152, 0],
            ..target
        };
        let mut world = WorldSnapshot {
            run_dir: None,
            doors_revision: None,
            generation: 1,
            revision: 1,
            own: ActorSummary {
                id: 1,
                kind: 1,
                position: origin,
                ..target
            },
            own_name: String::new(),
            target_id: target.id,
            actors: vec![
                target,
                ActorSummary {
                    id: 1,
                    kind: 1,
                    ..blocker
                },
                ActorSummary {
                    id: 4,
                    dead: true,
                    ..blocker
                },
                ActorSummary {
                    id: 5,
                    kind: 3,
                    ..blocker
                },
                ActorSummary {
                    id: 6,
                    position: [360, 152, 128],
                    ..blocker
                },
            ],
        };
        run.update_actors(&world, target.id);
        let direct = run
            .plan_route(origin, target, 30, 1, None, &mut |_| Ok(()))
            .unwrap();
        assert_eq!(direct.len(), 1);
        let position = [200, 152, 0];
        for (kind, source) in [(1, WalkMode::Single), (2, WalkMode::Route)] {
            world.actors.push(ActorSummary { kind, ..blocker });
            run.update_actors(&world, target.id);
            let leg = RouteLeg {
                origin,
                waypoint: direct[0],
                next: None,
                source,
            };
            let sample = LegSample {
                position,
                source: if source == WalkMode::Single {
                    "PositionValidated"
                } else {
                    "ClientPositionReported"
                },

                stalled: false,
                turn_distance: LEG_TOLERANCE,
            };
            assert!(matches!(
                run.evaluate_position(&leg, target, target, 30, sample).unwrap(),
                Some(LegOutcome::Replan { reason: ReplanReason::ActorBlocking, position: observed, .. }) if observed == position
            ));
            let detour = run
                .plan_route(position, target, 30, 2, None, &mut |_| Ok(()))
                .unwrap();
            assert!(detour.len() > 1);
            let mut start = position;
            for end in detour {
                // Независимая проверка минимальной дистанции на всём отрезке.
                for step in 0..=1000 {
                    let distance: f64 = (0..2)
                        .map(|axis| {
                            let offset = f64::from(start[axis] - blocker.position[axis]);
                            let delta = f64::from(end[axis] - start[axis]);
                            (offset + delta * f64::from(step) / 1000.0).powi(2)
                        })
                        .sum();
                    assert!(distance >= 32.0 * 32.0 - 1e-8);
                }
                start = end;
            }
            assert!(distance_squared(start, target.position) <= 30 * 30);
            world.actors.pop();
            run.update_actors(&world, target.id);
            assert_eq!(
                run.plan_route(origin, target, 30, 3, None, &mut |_| Ok(()))
                    .unwrap(),
                direct
            );
        }
    }

    #[test]
    fn surrounded_character_does_not_get_a_path_through_actors() {
        let mut run = flat_navigation();
        let navigator = run.navigator.as_mut().unwrap();
        let start = [152, 152, 0];
        let goal = [552, 152, 0];
        let ring = [[192, 152, 0], [112, 152, 0], [152, 192, 0], [152, 112, 0]];
        navigator.update_actors(ring.into_iter());
        assert_eq!(
            navigator.route(start, goal, 80).unwrap(),
            Route::Unreachable
        );
        navigator.update_actors(ring.into_iter().skip(1));
        assert!(matches!(
            navigator.route(start, goal, 80).unwrap(),
            Route::Found(_)
        ));
    }

    #[test]
    fn actor_clearance_allows_escape_but_prevents_cutting_the_turn() {
        let mut run = flat_navigation();
        let navigator = run.navigator.as_mut().unwrap();
        let start = [152, 152, 0];
        let end = [312, 152, 0];
        navigator.update_actors([[232, 183, 0]].into_iter());
        assert!(!navigator.can_walk(start, end).unwrap());
        navigator.update_actors([[232, 184, 0]].into_iter());
        assert!(navigator.can_walk(start, end).unwrap());
        navigator.update_actors([[160, 152, 0]].into_iter());
        assert!(!navigator.can_walk(start, end).unwrap());
        assert!(navigator.can_walk(start, [88, 152, 0]).unwrap());
    }

    #[test]
    fn returns_to_the_same_point_do_not_reset_progress() {
        let leg = RouteLeg {
            origin: [0; 3],
            waypoint: [100, 0, 0],
            next: None,
            source: WalkMode::Route,
        };
        let start = Instant::now();
        let mut progress = Progress::new(&leg, start);
        progress.observe([20, 0, 0], leg.waypoint, start);
        let later = start + LEG_STALL;
        progress.observe([20, 0, 0], leg.waypoint, later);
        progress.observe(leg.origin, leg.waypoint, later);
        progress.observe([20, 0, 0], leg.waypoint, later);
        assert_eq!(progress.last_progress, start);
        progress.observe([50, 0, 0], leg.waypoint, later);
        assert_eq!(progress.last_progress, later);
    }

    #[test]
    fn early_turn_requires_clearance_from_the_reported_position() {
        let mut run = flat_navigation();
        let navigator = run.navigator.as_mut().unwrap();
        let position = [152, 152, 0];
        let next = [320, 152, 0];
        assert!(navigator.block_exit(position, next).unwrap());
        let actor = ActorSummary {
            id: 2,
            kind: 2,
            position: [400, 152, 0],
            dead: false,
            attackable: false,
        };
        let leg = RouteLeg {
            origin: [152, 64, 0],
            waypoint: [152, 168, 0],
            next: Some(next),
            source: WalkMode::Route,
        };
        let sample = |position| LegSample {
            position,
            source: "ClientPositionReported",

            stalled: false,
            turn_distance: LEG_TOLERANCE,
        };
        assert!(run
            .evaluate_position(&leg, actor, actor, 30, sample(position))
            .unwrap()
            .is_none());
        assert!(matches!(
            run.evaluate_position(&leg, actor, actor, 30, sample([152, 170, 0]))
                .unwrap(),
            Some(LegOutcome::Turn(_))
        ));
    }
}
