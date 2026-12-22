//! Направленные наблюдения по карте. SQLite используется только между прогонами.
use super::{Node, Passage, Position};
use rusqlite::{params, Connection};
use std::collections::HashMap;
use std::time::{Duration, Instant};

type Edge = (Position, i32, i32);

fn edge(node: Node, direction: (i32, i32)) -> Edge {
    ([node.geo_x, node.geo_y, node.z], direction.0, direction.1)
}

#[derive(Default)]
pub(super) struct Memory {
    active: HashMap<Edge, (i32, Instant)>,
    saved: HashMap<Edge, i32>,
    pending: HashMap<Edge, i32>,
    store: Option<(Connection, String)>,
}

impl Memory {
    pub(super) fn open(&mut self, map: &Connection, db: Connection) -> rusqlite::Result<usize> {
        let version: i64 = map.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        let mut hash = crc32fast::Hasher::new();
        let mut stmt = map.prepare("SELECT id,size,crc FROM regions ORDER BY id")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            for i in 0..3 {
                hash.update(&row.get::<_, i64>(i)?.to_le_bytes());
            }
        }
        let profile = format!("interlude-{version}-{:08x}", hash.finalize());
        db.busy_timeout(Duration::from_millis(50))?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS edges(
            profile TEXT NOT NULL, x INTEGER, y INTEGER, z INTEGER, dx INTEGER, dy INTEGER,
            score INTEGER NOT NULL, updated INTEGER NOT NULL,
            PRIMARY KEY(profile,x,y,z,dx,dy)) WITHOUT ROWID;
            CREATE TABLE IF NOT EXISTS passage_timeouts(
            profile TEXT NOT NULL, server INTEGER, actor INTEGER, target INTEGER,
            x INTEGER, y INTEGER, z INTEGER, ex INTEGER, ey INTEGER, ez INTEGER, updated INTEGER NOT NULL,
            PRIMARY KEY(profile,server,actor)) WITHOUT ROWID;
            CREATE TABLE IF NOT EXISTS recent_positions(
            profile TEXT NOT NULL, server INTEGER, actor INTEGER, seq INTEGER,
            x INTEGER, y INTEGER, z INTEGER, updated INTEGER NOT NULL,
            PRIMARY KEY(profile,server,actor,seq)) WITHOUT ROWID;",
        )?;
        let mut saved = HashMap::new();
        {
            let mut query = db.prepare(
                "SELECT x,y,z,dx,dy,score FROM edges
                WHERE profile=?1 AND updated >= unixepoch()-2592000
                ORDER BY updated DESC LIMIT 4096",
            )?;
            let mut rows = query.query([&profile])?;
            while let Some(row) = rows.next()? {
                let key = (
                    [row.get(0)?, row.get(1)?, row.get(2)?],
                    row.get(3)?,
                    row.get(4)?,
                );
                saved.insert(key, row.get::<_, i32>(5)?.clamp(-1, 3));
            }
        }
        self.saved = saved;
        self.store = Some((db, profile));
        Ok(self.saved.len())
    }

    pub(super) fn flush(&mut self) -> rusqlite::Result<usize> {
        let Some((db, profile)) = &mut self.store else {
            return Ok(0);
        };
        if self.pending.is_empty() {
            return Ok(0);
        }
        let tx = db.transaction()?;
        {
            let mut upsert = tx.prepare_cached(
                "INSERT INTO edges VALUES(?1,?2,?3,?4,?5,?6,?7,unixepoch())
                ON CONFLICT(profile,x,y,z,dx,dy) DO UPDATE SET
                score=CASE WHEN excluded.score<0 THEN -1 ELSE min(3,max(0,edges.score)+1) END,
                updated=unixepoch()",
            )?;
            for (([x, y, z], dx, dy), score) in &self.pending {
                upsert.execute(params![profile.as_str(), x, y, z, dx, dy, score])?;
            }
        }
        tx.execute("DELETE FROM edges WHERE updated < unixepoch()-2592000", [])?;
        tx.execute(
            "DELETE FROM edges WHERE (profile,x,y,z,dx,dy) IN
            (SELECT profile,x,y,z,dx,dy FROM edges ORDER BY updated DESC LIMIT -1 OFFSET 8192)",
            [],
        )?;
        tx.commit()?;
        let count = self.pending.len();
        self.pending.clear();
        Ok(count)
    }

    pub(super) fn expire(&mut self) {
        let now = Instant::now();
        self.active.retain(|_, (_, until)| *until > now);
    }

    pub(super) fn observe(
        &mut self,
        node: Node,
        direction: (i32, i32),
        success: bool,
        persistent: bool,
    ) {
        let key = edge(node, direction);
        let now = Instant::now();
        let old = self
            .active
            .get(&key)
            .filter(|(_, until)| *until > now)
            .map_or(0, |&(n, _)| n);
        let score = if success { -1 } else { (old.max(0) + 1).min(3) };
        let ttl = match score {
            -1 => 1800,
            1 => 30,
            _ => 600,
        };
        if self.active.len() >= 4096 && !self.active.contains_key(&key) {
            if let Some(&key) = self.active.keys().next() {
                self.active.remove(&key);
            }
        }
        self.active
            .insert(key, (score, now + Duration::from_secs(ttl)));
        if self.store.is_some()
            && (self.pending.len() < 4096 || self.pending.contains_key(&key))
            && ((success && (persistent || old > 0 || self.saved.contains_key(&key)))
                || (persistent && score >= 2))
        {
            self.pending.insert(key, score.signum());
        }
    }

    pub(super) fn adjust(&self, from: Node, to: Node, cost: u32) -> u32 {
        if self.active.is_empty() && self.saved.is_empty() {
            return cost;
        }
        let key = edge(from, (to.geo_x - from.geo_x, to.geo_y - from.geo_y));
        match self
            .active
            .get(&key)
            .filter(|(_, until)| *until > Instant::now())
            .map(|p| &p.0)
            .or_else(|| self.saved.get(&key))
        {
            Some(-1) => cost.saturating_sub(2),
            Some(1) => cost + 40,
            Some(2..=3) => cost + 160,
            _ => cost,
        }
    }
}

impl super::Navigator {
    pub(crate) fn save_passage_timeout(
        &mut self,
        server: u8,
        actor: u32,
        target: u32,
        link: Passage,
    ) -> rusqlite::Result<bool> {
        let Some((db, profile)) = &mut self.memory.store else {
            return Ok(false);
        };
        let [x, y, z] = link.start;
        let [ex, ey, ez] = link.end;
        let tx = db.transaction()?;
        tx.execute(
            "DELETE FROM passage_timeouts WHERE updated < unixepoch()-900",
            [],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO passage_timeouts VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,unixepoch())",
            params![profile.as_str(), server, actor, target, x, y, z, ex, ey, ez],
        )?;
        tx.commit()?;
        Ok(true)
    }

    pub(crate) fn take_passage_timeout(
        &mut self,
        server: u8,
        actor: u32,
    ) -> rusqlite::Result<Option<(u32, Passage)>> {
        use rusqlite::OptionalExtension;
        let Some((db, profile)) = &mut self.memory.store else {
            return Ok(None);
        };
        db.query_row(
            "DELETE FROM passage_timeouts
             WHERE profile=?1 AND server=?2 AND actor=?3 AND updated BETWEEN unixepoch()-900 AND unixepoch()
             RETURNING target,x,y,z,ex,ey,ez",
            params![profile.as_str(), server, actor],
            |row| {
                let link = Passage {
                    start: [row.get(1)?, row.get(2)?, row.get(3)?],
                    end: [row.get(4)?, row.get(5)?, row.get(6)?],
                };
                Ok((row.get(0)?, link))
            },
        )
        .optional()
    }

    // Исторический отказ можно снять, если другого пути нет.
    pub(crate) fn defer_timed_out_passage(&mut self, link: Passage) {
        self.record_passage(link, false);
        self.passages.attempted.remove(&link);
    }

    pub(crate) fn load_positions(
        &self,
        server: u8,
        actor: u32,
        here: Position,
    ) -> rusqlite::Result<Vec<Position>> {
        let Some((db, profile)) = &self.memory.store else {
            return Ok(Vec::new());
        };
        let mut query=db.prepare("SELECT x,y,z FROM recent_positions
            WHERE profile=?1 AND server=?2 AND actor=?3 AND updated BETWEEN unixepoch()-900 AND unixepoch()
            ORDER BY seq DESC LIMIT 30")?;
        let mut rows = query.query(params![profile, server, actor])?;
        let mut points = Vec::new();
        let mut previous = here;
        while let Some(row) = rows.next()? {
            let point: Position = [row.get(0)?, row.get(1)?, row.get(2)?];
            let limit = if points.is_empty() { 64u128 } else { 256 };
            if previous[2].abs_diff(point[2]) > 24
                || super::distance_squared([previous[0], previous[1], point[2]], point)
                    > limit.pow(2)
            {
                break;
            }
            points.push(point);
            previous = point;
        }
        Ok(points)
    }

    pub(crate) fn save_positions(
        &mut self,
        server: u8,
        actor: u32,
        positions: impl Iterator<Item = Position>,
    ) -> rusqlite::Result<usize> {
        let Some((db, profile)) = &mut self.memory.store else {
            return Ok(0);
        };
        let tx = db.transaction()?;
        tx.execute(
            "DELETE FROM recent_positions WHERE updated < unixepoch()-900
                OR (profile=?1 AND server=?2 AND actor=?3)",
            params![profile.as_str(), server, actor],
        )?;
        let mut count = 0;
        for (seq, [x, y, z]) in positions.take(30).enumerate() {
            tx.execute(
                "INSERT INTO recent_positions VALUES(?1,?2,?3,?4,?5,?6,?7,unixepoch())",
                params![profile.as_str(), server, actor, seq, x, y, z],
            )?;
            count += 1;
        }
        tx.commit()?;
        Ok(count)
    }

    pub(crate) fn open_memory(
        &mut self,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        let Some(map) = &self.database else {
            return Ok(());
        };
        let path = self.directory.with_file_name("interlude.navigation.db");
        match Connection::open(path).and_then(|db| self.memory.open(map, db)) {
            Ok(count) => record(&format!("event=navigation_memory_loaded count={count}")),
            Err(error) => record(&format!("event=navigation_memory_disabled error={error:?}")),
        }
    }

    pub(crate) fn save_memory(
        &mut self,
        record: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(), String> {
        if self.memory.store.is_none() {
            return Ok(());
        }
        match self.memory.flush() {
            Ok(count) => record(&format!("event=navigation_memory_saved count={count}")),
            Err(error) => record(&format!("event=navigation_memory_failed error={error:?}")),
        }
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "Нужна локальная геодата Gludin"]
    fn gludin_092_prefers_another_entry_after_position_timeout() {
        use super::super::{CityBounds, Navigator, Route};
        let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        let origin = [-84676, 150834, -3129];
        let goal = [-84661, 149989, -3127];
        let link = Passage {
            start: [-84328, 150088, -3112],
            end: [-84536, 150088, -3112],
        };
        nav.city_sectors(
            origin,
            CityBounds {
                center: [-82000, 151000],
                radius: 4096,
            },
        )
        .unwrap();
        for deferred in [false, true] {
            nav.reset_obstacles();
            if deferred {
                nav.defer_timed_out_passage(link);
            }
            let route = nav
                .route_with_passages(origin, goal, 80, &mut |_| Ok(()))
                .unwrap();
            assert!(matches!(route, Route::Found(_)));
            assert_eq!(
                nav.passages.planned.contains(&link),
                !deferred,
                "{:?}",
                nav.passages.planned
            );
        }
    }

    #[test]
    fn passage_timeout_is_directional_short_lived_and_consumed_once() {
        let mut nav = super::super::Navigator::new(String::new());
        let map = Connection::open_in_memory().unwrap();
        map.execute_batch("CREATE TABLE regions(id,size,crc)")
            .unwrap();
        nav.memory
            .open(&map, Connection::open_in_memory().unwrap())
            .unwrap();
        let link = Passage {
            start: [1, 2, 3],
            end: [4, 5, 6],
        };
        assert!(nav.save_passage_timeout(1, 2, 3, link).unwrap());
        assert_eq!(nav.take_passage_timeout(2, 2).unwrap(), None);
        assert_eq!(nav.take_passage_timeout(1, 3).unwrap(), None);
        assert_eq!(nav.take_passage_timeout(1, 2).unwrap(), Some((3, link)));
        assert_eq!(nav.take_passage_timeout(1, 2).unwrap(), None);
        nav.defer_timed_out_passage(link);
        assert!(!nav.rejected_in_attempt(link));
        nav.save_passage_timeout(1, 2, 3, link).unwrap();
        let (db, _) = nav.memory.store.as_ref().unwrap();
        db.execute("UPDATE passage_timeouts SET updated=unixepoch()-901", [])
            .unwrap();
        assert_eq!(nav.take_passage_timeout(1, 2).unwrap(), None);
    }

    #[test]
    fn restart_hints_require_same_world_actor_map_time_and_position() {
        let mut nav = super::super::Navigator::new(String::new());
        let map = Connection::open_in_memory().unwrap();
        map.execute_batch("CREATE TABLE regions(id,size,crc)")
            .unwrap();
        nav.memory
            .open(&map, Connection::open_in_memory().unwrap())
            .unwrap();
        let here = [-84808, 151953, -3129];
        let back = [-84833, 151958, -3129];
        nav.save_positions(1, 2, [back, here].into_iter()).unwrap();
        assert_eq!(nav.load_positions(1, 2, here).unwrap(), [here, back]);
        for (server, actor, pos) in [
            (2, 2, here),
            (1, 3, here),
            (1, 2, [0; 3]),
            (1, 2, [-84808, 151953, -3184]),
        ] {
            assert!(nav.load_positions(server, actor, pos).unwrap().is_empty());
        }
        let (db, _) = nav.memory.store.as_ref().unwrap();
        db.execute("UPDATE recent_positions SET updated=0", [])
            .unwrap();
        assert!(nav.load_positions(1, 2, here).unwrap().is_empty());
        db.execute(
            "UPDATE recent_positions SET updated=unixepoch(),profile='other'",
            [],
        )
        .unwrap();
        assert!(nav.load_positions(1, 2, here).unwrap().is_empty());
    }
    #[test]
    fn memory_keeps_only_repeated_failures_and_forgets_them_after_success() {
        let map = Connection::open_in_memory().unwrap();
        map.execute_batch("CREATE TABLE regions(id,size,crc); INSERT INTO regions VALUES(1,2,3)")
            .unwrap();
        let mut m = Memory::default();
        m.open(&map, Connection::open_in_memory().unwrap()).unwrap();
        let a = Node {
            geo_x: 1,
            geo_y: 1,
            z: 0,
            nswe: 15,
        };
        let b = Node { geo_x: 2, ..a };
        m.observe(a, (1, 0), false, true);
        assert_eq!(m.flush().unwrap(), 0);
        m.observe(a, (1, 0), false, true);
        assert_eq!(m.flush().unwrap(), 1);
        let mut next = Memory::default();
        next.open(&map, m.store.take().unwrap().0).unwrap();
        assert!(next.adjust(a, b, 0) > 0);
        assert_eq!(next.adjust(b, a, 0), 0);
        next.observe(a, (1, 0), true, false);
        next.flush().unwrap();
        let mut last = Memory::default();
        last.open(&map, next.store.take().unwrap().0).unwrap();
        assert_eq!(last.adjust(a, b, 5), 3);
        map.execute("UPDATE regions SET crc=4", []).unwrap();
        let mut changed = Memory::default();
        assert_eq!(changed.open(&map, last.store.take().unwrap().0).unwrap(), 0);
    }
}
