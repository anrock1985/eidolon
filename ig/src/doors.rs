//! Геометрия берётся из общей SQLite. Состояние ограничено одной сессией.
//! Основной источник — QueryDoors и DoorEvent. Только для прежнего API IG
//! читаем законченные строки DoorStatusUpdate из записи текущего запуска.
use crate::world::Position;
use rusqlite::{Connection, OpenFlags};
use std::cell::Cell;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const CLOSED_MEMORY: Duration = Duration::from_secs(30);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::navigation::{CityBounds, Navigator, Route};

    fn packet(id: u32, closed: bool) -> String {
        let hex = [1, u32::from(closed), 0, 0, id, 1, 1]
            .into_iter()
            .map(|v| format!("{:08x}", v.swap_bytes()))
            .collect::<String>();
        format!("t=1 IN stream=game flags=0x01 len=31 hex=1f004d{hex}\n")
    }

    fn fixture() -> (PathBuf, File, Doors) {
        let dir = crate::run_log::create_run_directory(&std::env::temp_dir(), "doors").unwrap();
        fs::create_dir(dir.join("decrypted")).unwrap();
        let mut file = File::create(dir.join("decrypted/session-1-2.log")).unwrap();
        writeln!(file, "# session=1 client_pid=2 first_adapter_tick=1").unwrap();
        let doors = Doors::load(&dir, &dir, 1, 2, &mut |_| Ok(())).unwrap();
        (dir, file, doors)
    }

    #[test]
    fn door_update_of_0_2_58_checks_the_remaining_segments() {
        let (dir, file, doors) = fixture();
        let mut nav = Navigator::new(&dir);
        nav.bind_doors(doors);
        let start = [-83880, 153656, -3168];
        let turn = [-83880, 153640, -3168];
        let end = [-83880, 153540, -3168];
        let id = 17220008;
        nav.apply_door_updates([(id, State::Closed)], &mut |_| Ok(()))
            .unwrap();
        assert_eq!(nav.blocking_door(start, &[turn]), None);
        assert_eq!(nav.blocking_door(start, &[turn, end]), Some(id));
        nav.apply_door_updates([(id, State::Open)], &mut |_| Ok(()))
            .unwrap();
        assert_eq!(nav.blocking_door(start, &[turn, end]), None);
        drop((file, nav));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn disappearing_door_is_not_an_opening_of_0_2_58() {
        let (dir, file, mut doors) = fixture();
        let id = 17220008;
        let mut record = |_: &str| Ok(());
        doors.apply([(id, State::Closed)], &mut record).unwrap();
        doors.apply([(id, State::Unknown)], &mut record).unwrap();
        assert_eq!(doors.reopened, None);
        let a = [-83880, 153656, -3168];
        let b = [-83880, 153540, -3168];
        assert_eq!(doors.closed(a, b), Some(id));
        doors.held.insert(id, Instant::now() - CLOSED_MEMORY);
        assert!(doors.needs_confirmation());
        assert!(doors.apply([], &mut record).unwrap());
        assert_eq!(doors.closed(a, b), None);
        assert_eq!(doors.reopened, None);
        assert!(doors.should_recheck(id));
        assert!(!doors.should_recheck(id + 1));
        doors.apply([(id, State::Closed)], &mut record).unwrap();
        doors.apply([(id, State::Unknown)], &mut record).unwrap();
        doors.apply([(id, State::Open)], &mut record).unwrap();
        assert_eq!(doors.reopened, Some(id));
        assert!(doors.should_recheck(id + 1));
        assert_eq!(doors.closed(a, b), None);
        assert!(doors.held.is_empty());
        drop((file, doors));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn embedded_database_and_session_updates() {
        let (dir, mut file, mut doors) = fixture();
        assert_eq!(doors.objects.len(), 547);
        let a = [-83880, 153656, -3168];
        let b = [-83880, 153540, -3168];
        assert!(doors.clear(a, b));
        let line = packet(17220008, true);
        file.write_all(&line.as_bytes()[..40]).unwrap();
        assert!(!doors.poll(&mut |_| Ok(())).unwrap());
        file.write_all(&line.as_bytes()[40..]).unwrap();
        file.write_all(packet(17220007, true).as_bytes()).unwrap();
        assert!(doors.poll(&mut |_| Ok(())).unwrap());
        assert!(!doors.clear(a, b));
        assert!(doors.clear([a[0], a[1], 0], [b[0], b[1], 0]));
        assert!(!doors.poll(&mut |_| Ok(())).unwrap());
        for id in 17220007..=17220008 {
            file.write_all(packet(id, false).as_bytes()).unwrap();
        }
        assert!(doors.poll(&mut |_| Ok(())).unwrap());
        assert!(doors.clear(a, b));
        drop((file, doors));
        fs::write(dir.join(WORLD), b"invalid").unwrap();
        assert!(Doors::load(&dir, &dir, 1, 2, &mut |_| Ok(())).is_err());
        assert_eq!(fs::read(dir.join(WORLD)).unwrap(), b"invalid");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[ignore = "Нужна геодата Gludin"]
    fn closed_room_has_no_eligible_exit_until_reopened() {
        let (dir, mut file, doors) = fixture();
        let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        nav.bind_doors(doors);
        let start = [-84008, 152024, -3120];
        for closed in [true, false] {
            for id in 17220009..=17220010 {
                file.write_all(packet(id, closed).as_bytes()).unwrap();
            }
            assert!(nav.poll_doors(&mut |_| Ok(())).unwrap());
            nav.city_sectors(
                start,
                CityBounds {
                    center: [-82000, 151000],
                    radius: 4096,
                },
            )
            .unwrap();
            let (available, blocked) = nav.starting_room(start).unwrap();
            assert_eq!(available.is_empty(), closed);
            assert_eq!(blocked.is_empty(), !closed);
        }
        drop((file, nav));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[ignore = "Нужна геодата Gludin"]
    fn kalis_reopens() {
        let (dir, mut file, doors) = fixture();
        let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        nav.bind_doors(doors);
        let origin = [-83909, 153757, -3178];
        let goal = [-84276, 153321, -3161];
        for closed in [true, false] {
            for id in 17220005..=17220008 {
                file.write_all(packet(id, closed).as_bytes()).unwrap();
            }
            assert!(nav.poll_doors(&mut |_| Ok(())).unwrap());
            if closed {
                nav.city_sectors(
                    [-83448, 154568, -3168],
                    CityBounds {
                        center: [-82000, 151000],
                        radius: 4096,
                    },
                )
                .unwrap();
            } else {
                nav.invalidate_doors(origin).unwrap();
            }
            nav.update_actors(std::iter::once([-83943, 153704, -3178]));
            let route = nav
                .route_with_passages(origin, goal, 80, &mut |event| {
                    eprintln!("{event}");
                    Ok(())
                })
                .unwrap();
            assert_eq!(route == Route::Unreachable, closed, "{route:?}");
            if !closed {
                assert!(matches!(route, Route::Found(_)));
            }
        }
        drop((file, nav));
        fs::remove_dir_all(dir).unwrap();
    }
}

const WORLD: &str = "interlude.world.db";
const SEED: &[u8] = include_bytes!("../data/interlude.world.db");
const SIDE: i32 = 512;
type Result<T> = std::result::Result<T, String>;

pub(crate) fn install(folder: &Path) -> Result<PathBuf> {
    let target = folder.join(WORLD);
    if !target.try_exists().map_err(err)? {
        fs::create_dir_all(folder).map_err(err)?;
        let tmp = folder.join(format!(
            ".world-{}-{:?}.tmp",
            std::process::id(),
            std::thread::current().id()
        ));
        let mut file = File::create_new(&tmp).map_err(err)?;
        let saved = (|| {
            file.write_all(SEED)?;
            file.sync_all()?;
            drop(file);
            match fs::hard_link(&tmp, &target) {
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
                other => other,
            }
        })();
        let _ = fs::remove_file(tmp);
        saved.map_err(err)?;
    }
    Ok(target)
}
fn err(e: impl std::fmt::Display) -> String {
    format!("ERR-IG-034: {WORLD}: {e}")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    Unknown,
    Open,
    Closed,
}
struct Door {
    points: [Position; 4],
    low: Position,
    high: Position,
    state: State,
    was_closed: bool,
}
impl Door {
    fn new(points: [Position; 4], height: i32) -> Result<Self> {
        let mut low = points[0];
        let mut high = low;
        for point in points {
            for i in 0..3 {
                if point[i].unsigned_abs() > 1_000_000 {
                    return Err(err("координата за пределами карты"));
                }
                low[i] = low[i].min(point[i]);
                high[i] = high[i].max(point[i]);
            }
        }
        if !(1..=32768).contains(&height) || (0..2).any(|axis| high[axis] - low[axis] > 8192) {
            return Err(err("недопустимые размеры двери"));
        }
        // Координата Pawn задаёт основание. Луч должен пересечь проём на высоте корпуса.
        low[2] -= 64;
        high[2] += height;
        Ok(Self {
            points,
            low,
            high,
            state: State::Unknown,
            was_closed: false,
        })
    }

    fn intersects(&self, a: Position, b: Position) -> bool {
        if (0..3).any(|i| a[i].max(b[i]) < self.low[i] || a[i].min(b[i]) > self.high[i]) {
            return false;
        }
        // Отсечение отрезка по разделяющим осям выпуклого контура и по высоте.
        let mut enter = 0.0f64;
        let mut leave = 1.0f64;
        let mut clip = |nx: f64, ny: f64, nz: f64, min: f64, max: f64| {
            let project =
                |p: Position| nx * f64::from(p[0]) + ny * f64::from(p[1]) + nz * f64::from(p[2]);
            let start = project(a);
            let d = project(b) - start;
            if d == 0.0 {
                return (min..=max).contains(&start);
            }
            let x = (min - start) / d;
            let y = (max - start) / d;
            enter = enter.max(x.min(y));
            leave = leave.min(x.max(y));
            enter <= leave
        };
        for axis in 0..3 {
            let mut n = [0.; 3];
            n[axis] = 1.;
            if !clip(
                n[0],
                n[1],
                n[2],
                self.low[axis].into(),
                self.high[axis].into(),
            ) {
                return false;
            }
        }
        for i in 0..4 {
            let p = self.points[i];
            let q = self.points[(i + 1) % 4];
            let nx = f64::from(p[1] - q[1]);
            let ny = f64::from(q[0] - p[0]);
            let values = self
                .points
                .map(|v| nx * f64::from(v[0]) + ny * f64::from(v[1]));
            if !clip(
                nx,
                ny,
                0.,
                values.into_iter().fold(f64::INFINITY, f64::min),
                values.into_iter().fold(f64::NEG_INFINITY, f64::max),
            ) {
                return false;
            }
        }
        true
    }
}

struct Feed {
    path: PathBuf,
    reader: Option<BufReader<File>>,
    pending: Vec<u8>,
    skipping: bool,
    header: String,
    ready: bool,
}
impl Feed {
    fn read(&mut self) -> Result<Vec<(u32, State)>> {
        if self.reader.is_none() {
            match File::open(&self.path) {
                Ok(file) => self.reader = Some(BufReader::new(file)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
                Err(e) => return Err(err(e)),
            }
        }
        let reader = self.reader.as_mut().unwrap();
        let mut updates = Vec::new();
        loop {
            let data = reader.fill_buf().map_err(err)?;
            if data.is_empty() {
                break;
            }
            let end = data.iter().position(|&b| b == b'\n');
            let n = end.map_or(data.len(), |i| i + 1);
            if self.pending.len() + n > 512 {
                self.skipping = true;
            }
            if !self.skipping {
                self.pending.extend_from_slice(&data[..n]);
            }
            reader.consume(n);
            if end.is_none() {
                continue;
            }
            if !self.ready {
                if !self.pending.starts_with(self.header.as_bytes()) {
                    return Err(err("чужая запись сессии"));
                }
                self.ready = true;
            } else if !self.skipping {
                if let Some(update) = status(&self.pending) {
                    updates.push(update);
                }
            }
            self.pending.clear();
            self.skipping = false;
        }
        Ok(updates)
    }
}

fn status(line: &[u8]) -> Option<(u32, State)> {
    let line = std::str::from_utf8(line).ok()?.trim_end();
    let (meta, hex) = line.split_once(" hex=")?;
    if !meta.contains(" IN stream=game ")
        || !meta.ends_with(" len=31")
        || hex.len() != 62
        || !hex.is_ascii()
        || !hex[..6].eq_ignore_ascii_case("1f004d")
    {
        return None;
    }
    let mut fields = [0u8; 28];
    for (i, b) in fields.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[6 + 2 * i..8 + 2 * i], 16).ok()?;
    }
    let word = |i: usize| u32::from_le_bytes(fields[i..i + 4].try_into().unwrap());
    let state = match word(4) {
        0 => State::Open,
        1 => State::Closed,
        _ => return None,
    };
    Some((word(16), state))
}

#[derive(Default)]
pub(crate) struct Doors {
    objects: HashMap<u32, Door>,
    buckets: HashMap<(i32, i32), Vec<u32>>,
    closed: usize,
    reopened: Option<u32>,
    held: HashMap<u32, Instant>,
    expired: Vec<u32>,
    feed: Option<Feed>,
    blocked: Cell<Option<u32>>,
}
impl Doors {
    pub(crate) fn begin_search(&self) {
        self.blocked.set(None);
    }

    pub(crate) fn record_blocker(&self, id: u32) {
        self.blocked.set(Some(id));
    }

    pub(crate) fn blocker(&self) -> Option<u32> {
        self.blocked.get()
    }

    // Ноль сохраняет обозначение истёкшего состояния в журнале обхода.
    pub(crate) fn access_recheck(&self) -> Option<u32> {
        self.reopened
            .or_else(|| (!self.expired.is_empty()).then_some(0))
    }

    pub(crate) fn should_recheck(&self, blocker: u32) -> bool {
        // Явное открытие допускает альтернативный вход. Потеря наблюдения
        // снимает только запрет, связанный с конкретной дверью.
        self.reopened.is_some() || self.expired.contains(&blocker)
    }

    #[cfg(any(windows, test))]
    pub(crate) fn expired_bounds(&self) -> Option<Vec<(Position, Position)>> {
        self.expired
            .iter()
            .map(|id| self.objects.get(id).map(|door| (door.low, door.high)))
            .collect()
    }

    pub(crate) fn center(&self, id: u32) -> Option<Position> {
        let door = self.objects.get(&id)?;
        Some(std::array::from_fn(|i| (door.low[i] + door.high[i]) / 2))
    }

    pub(crate) fn load(
        folder: &Path,
        run: &Path,
        session: u32,
        pid: u32,
        record: &mut impl FnMut(&str) -> Result<()>,
    ) -> Result<Self> {
        let path = install(folder)?;
        let db =
            Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(err)?;
        if db
            .query_row("PRAGMA quick_check", [], |row| row.get::<_, String>(0))
            .map_err(err)?
            != "ok"
        {
            return Err(err("нарушена целостность SQLite"));
        }
        let ok:bool=db.query_row("SELECT (SELECT application_id FROM pragma_application_id)=1162434386 AND (SELECT user_version FROM pragma_user_version)=1 AND chronicle='Interlude' FROM metadata",[],|r|r.get(0)).map_err(err)?;
        if !ok {
            return Err(err("несовместимая версия справочника"));
        }
        let mut query=db.prepare("SELECT id,height,x0,y0,z0,x1,y1,z1,x2,y2,z2,x3,y3,z3 FROM doors WHERE kind IN ('DOOR','WALL') LIMIT 10001").map_err(err)?;
        let mut rows = query.query([]).map_err(err)?;
        let mut index = Self::default();
        while let Some(row) = rows.next().map_err(err)? {
            let mut points = [[0; 3]; 4];
            for (i, v) in points.iter_mut().flatten().enumerate() {
                *v = row.get(i + 2).map_err(err)?;
            }
            let id = row.get(0).map_err(err)?;
            let door = Door::new(points, row.get(1).map_err(err)?)?;
            let range = |i: usize| door.low[i].div_euclid(SIDE)..=door.high[i].div_euclid(SIDE);
            for x in range(0) {
                for y in range(1) {
                    index.buckets.entry((x, y)).or_default().push(id);
                }
            }
            index.objects.insert(id, door);
        }
        if index.objects.is_empty() || index.objects.len() > 10000 {
            return Err(err("некорректное число объектов"));
        }
        record(&format!(
            "event=world_database_loaded path={path:?} doors={} state=unknown",
            index.objects.len()
        ))?;
        index.feed = Some(Feed {
            path: run
                .join("decrypted")
                .join(format!("session-{session}-{pid}.log")),
            reader: None,
            pending: Vec::new(),
            skipping: false,
            header: format!("# session={session} client_pid={pid} "),
            ready: false,
        });
        Ok(index)
    }
    pub(crate) fn poll(&mut self, record: &mut impl FnMut(&str) -> Result<()>) -> Result<bool> {
        let Some(feed) = &mut self.feed else {
            return Ok(false);
        };
        let ready = feed.ready;
        let updates = feed.read()?;
        if !ready && feed.ready {
            record("event=door_source_ready source=session_log")?;
        }
        self.apply(updates, record)
    }

    pub(crate) fn needs_confirmation(&self) -> bool {
        self.held.values().any(|at| at.elapsed() >= CLOSED_MEMORY)
    }

    pub(crate) fn apply(
        &mut self,
        updates: impl IntoIterator<Item = (u32, State)>,
        record: &mut impl FnMut(&str) -> Result<()>,
    ) -> Result<bool> {
        let mut changed = false;
        self.reopened = None;
        self.expired.clear();
        for (id, state) in updates {
            let Some(door) = self.objects.get_mut(&id) else {
                record(&format!("event=door_geometry_missing door_id={id}"))?;
                continue;
            };
            let old = door.state;
            if old == state {
                continue;
            }
            let event = if old == State::Unknown {
                "door_state_received"
            } else {
                "door_state_changed"
            };
            record(&format!(
                "event={event} door_id={id} previous={old:?} state={state:?}"
            ))?;
            if old == State::Closed && state == State::Unknown {
                self.held.insert(id, Instant::now());
                record(&format!(
                    "event=door_closure_retained door_id={id} ttl_s={}",
                    CLOSED_MEMORY.as_secs()
                ))?;
            } else {
                let blocked = old == State::Closed || self.held.remove(&id).is_some();
                self.closed -= usize::from(blocked);
                self.closed += usize::from(state == State::Closed);
                changed |= blocked != (state == State::Closed);
            }
            // Даже по истечении памяти об исчезнувшей двери открытие требует явного события.
            if state == State::Closed {
                door.was_closed = true;
            } else if state == State::Open && door.was_closed {
                door.was_closed = false;
                self.reopened = Some(id);
                changed = true;
            }
            door.state = state;
        }
        // Сначала применяем свежий снимок. Повторное закрытие не даёт окна
        // проходимости между истечением памяти и обновлением состояния.
        let now = Instant::now();
        for (&id, &at) in &self.held {
            if now.duration_since(at) >= CLOSED_MEMORY {
                record(&format!("event=door_closure_expired door_id={id}"))?;
                self.expired.push(id);
                self.closed -= 1;
                changed = true;
            }
        }
        self.held
            .retain(|_, at| now.duration_since(*at) < CLOSED_MEMORY);
        Ok(changed)
    }
    pub(crate) fn closed(&self, a: Position, b: Position) -> Option<u32> {
        if self.closed == 0 {
            return None;
        }
        self.crossing(a, b, true)
    }
    pub(crate) fn crossing(&self, a: Position, b: Position, closed_only: bool) -> Option<u32> {
        let test = |id: &u32| {
            let d = &self.objects[id];
            (!closed_only || d.state == State::Closed || self.held.contains_key(id))
                && d.intersects(a, b)
        };
        let range = |i: usize| a[i].min(b[i]).div_euclid(SIDE)..=a[i].max(b[i]).div_euclid(SIDE);
        if range(0).count() > 32 || range(1).count() > 32 {
            return self.objects.keys().find(|id| test(id)).copied();
        }
        for x in range(0) {
            for y in range(1) {
                if let Some(ids) = self.buckets.get(&(x, y)) {
                    if let Some(id) = ids.iter().find(|id| test(id)) {
                        return Some(*id);
                    }
                }
            }
        }
        None
    }
    pub(crate) fn clear(&self, a: Position, b: Position) -> bool {
        if let Some(id) = self.closed(a, b) {
            self.record_blocker(id);
            false
        } else {
            true
        }
    }
}
