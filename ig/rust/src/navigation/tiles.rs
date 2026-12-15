//! Индексируем только востребованные квадраты 256×256 ячеек.
//! У каждого навигатора свой LRU. Общий индекс не удерживает вытесненные данные.
use super::{Block, Cursor, Region, REGION_CELLS, TILE_X_MIN, TILE_Y_MIN};
use rusqlite::{Connection, OptionalExtension};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Instant;

const MAX_BYTES: usize = 64 * 1024 * 1024;
type Shared = HashMap<(String, i64, u32), Weak<Region>>;
static SHARED: OnceLock<Mutex<Shared>> = OnceLock::new();

struct Entry {
    region: Arc<Region>,
    used: u64,
    bytes: usize,
}

#[derive(Default)]
pub(super) struct Cache {
    regions: HashMap<(i32, i32), Option<u32>>,
    entries: HashMap<i64, Entry>,
    edge: Option<(i32, i32, i32, i32)>,
    clock: u64,
    misses: u64,
    bytes: usize,
    evictions: u64,
    prefetch: u64,
    decode_us: u128,
}

fn error(e: impl std::fmt::Display) -> String {
    format!("ERR-IG-034: фрагмент геодаты: {e}")
}

impl Cache {
    pub(super) fn stats(&self) -> String {
        format!(
            "tiles={} bytes={} accesses={} misses={} evictions={} prefetch={} decode_us={}",
            self.entries.len(),
            self.bytes,
            self.clock,
            self.misses,
            self.evictions,
            self.prefetch,
            self.decode_us
        )
    }

    pub(super) fn has_region(&mut self, db: &Connection, x: i32, y: i32) -> Result<bool, String> {
        if !(0..256).contains(&x) || !(0..256).contains(&y) {
            return Ok(false);
        }
        if let std::collections::hash_map::Entry::Vacant(slot) = self.regions.entry((x, y)) {
            let crc = db
                .query_row(
                    "SELECT crc FROM regions WHERE id=?1",
                    [x * 256 + y],
                    |row| row.get(0),
                )
                .optional()
                .map_err(error)?;
            slot.insert(crc);
        }
        Ok(self.regions[&(x, y)].is_some())
    }

    pub(super) fn get(
        &mut self,
        db: &Connection,
        x: i32,
        y: i32,
    ) -> Result<Option<&Region>, String> {
        if x / REGION_CELLS + TILE_X_MIN >= 256 || y / REGION_CELLS + TILE_Y_MIN >= 256 {
            return Ok(None);
        }
        let id = tile_id(x, y);
        self.clock += 1;
        if let Some(entry) = self.entries.get_mut(&id) {
            entry.used = self.clock;
        } else if !self.load(db, x, y, id)? {
            return Ok(None);
        }
        let edge = |v: i32| match v % 256 {
            0..=1 => -256,
            254..=255 => 256,
            _ => 0,
        };
        let (dx, dy) = (edge(x), edge(y));
        if dx != 0 || dy != 0 {
            let key = (x / 256, y / 256, dx, dy);
            if self.edge != Some(key) {
                self.edge = Some(key);
                for (nx, ny) in [(x + dx, y), (x, y + dy)] {
                    if nx < 0 || ny < 0 {
                        continue;
                    }
                    let next = tile_id(nx, ny);
                    // Ошибку соседнего квадрата возвращаем только при реальном обращении.
                    if !self.entries.contains_key(&next)
                        && self.load(db, nx, ny, next).unwrap_or(false)
                    {
                        self.prefetch += 1;
                    }
                }
            }
        }
        Ok(Some(&self.entries[&id].region))
    }

    fn load(&mut self, db: &Connection, x: i32, y: i32, id: i64) -> Result<bool, String> {
        let rx = x / REGION_CELLS + TILE_X_MIN;
        let ry = y / REGION_CELLS + TILE_Y_MIN;
        if !self.has_region(db, rx, ry)? {
            return Ok(false);
        }
        self.misses += 1;
        let key = (
            db.path().unwrap_or_default().to_owned(),
            id,
            self.regions[&(rx, ry)].unwrap(),
        );
        let pool = SHARED.get_or_init(Default::default);
        let shared = pool
            .lock()
            .map_err(error)?
            .get(&key)
            .and_then(Weak::upgrade);
        let region = if let Some(tile) = shared {
            tile
        } else {
            let start = Instant::now();
            let bytes = crate::geodata::read_tile(db, id).map_err(error)?.concat();
            let mut cursor = Cursor {
                bytes: &bytes,
                offset: 0,
            };
            let mut blocks = Vec::with_capacity(1024);
            for _ in 0..1024 {
                blocks.push(cursor.block("SQLite")?);
            }
            if cursor.offset != bytes.len() {
                return Err(error("лишние данные"));
            }
            let tile = Arc::new(Region { bytes, blocks });
            self.decode_us += start.elapsed().as_micros();
            let mut index = pool.lock().map_err(error)?;
            if index.len() >= 1024 {
                index.retain(|_, v| v.strong_count() > 0);
            }
            index.insert(key, Arc::downgrade(&tile));
            tile
        };
        let bytes = region.bytes.capacity()
            + region.blocks.capacity() * std::mem::size_of::<Block>()
            + region
                .blocks
                .iter()
                .filter(|b| matches!(b, Block::Layered(_)))
                .count()
                * 256;
        while self.bytes + bytes > MAX_BYTES {
            let Some((&old, _)) = self.entries.iter().min_by_key(|(_, e)| e.used) else {
                return Err(error("превышен размер кэша"));
            };
            self.bytes -= self.entries.remove(&old).unwrap().bytes;
            self.evictions += 1;
        }
        self.bytes += bytes;
        self.entries.insert(
            id,
            Entry {
                region,
                used: self.clock,
                bytes,
            },
        );
        Ok(true)
    }
}
fn tile_id(x: i32, y: i32) -> i64 {
    let rx = i64::from(x / REGION_CELLS + TILE_X_MIN);
    let ry = i64::from(y / REGION_CELLS + TILE_Y_MIN);
    (rx * 256 + ry) * 64 + i64::from(x % REGION_CELLS / 256 * 8 + y % REGION_CELLS / 256)
}
