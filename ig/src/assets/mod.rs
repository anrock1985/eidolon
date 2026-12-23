//! Параллельное чтение пакетов, одна транзакция на снимок папки игры.
#[cfg(test)]
mod tests;
mod texture;

use crate::geodata::package::Package;
use image::RgbaImage;
use rusqlite::{params, Connection, OpenFlags, TransactionBehavior};
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Instant, UNIX_EPOCH};
use texture::Texture;

type Result<T> = std::result::Result<T, String>;
const DB: &str = "interlude-assets.sqlite3";
const VERSION: i64 = 2;
const MAX_BYTES: usize = 512 * 512 * 4;
const CANCEL: &str = "Импорт отменён. Изменения не сохранены.";

fn error(e: impl std::fmt::Display) -> String {
    e.to_string()
}

#[derive(PartialEq, Eq)]
struct Source {
    path: PathBuf,
    stamp: String,
    size: u64,
}

// В SysTextures также лежат модели и окружение. Не открываем их даже для
// построения индекса. Расширяем список только после проверки нового пакета.
fn gui_package(file: &str) -> bool {
    matches!(
        file,
        "icon.utx"
            | "ct1icon.utx"
            | "icon_e.utx"
            | "iconz.utx"
            | "l2_skilltime.utx"
            | "l2ui.utx"
            | "l2ui_ch2.utx"
            | "l2ui_ch3.utx"
            | "interfacetextures.utx"
            | "in.utx"
            | "sek.utx"
            | "symbol.utx"
            | "default.utx"
            | "pledge.utx"
            | "crest.utx"
    )
}

fn gui_image(file: &str, name: &str, width: u32, height: u32) -> bool {
    if width.max(height) > 512 {
        return false;
    }
    let name = name.to_ascii_lowercase();
    if name.contains("minimap")
        || name.contains("worldmap")
        || name.contains("townmap")
        || name.contains("mapworld")
        || name.contains("loginbg")
        || name.contains("_effect_")
    {
        return false;
    }
    match file {
        "symbol.utx" | "default.utx" => name.starts_with("icon."),
        "in.utx" => width.max(height) <= 128,
        _ => true,
    }
}

fn scan(root: &Path) -> Result<BTreeMap<String, Source>> {
    let mut files = BTreeMap::new();
    for dir in fs::read_dir(root).map_err(error)? {
        let dir = dir.map_err(error)?;
        let folder = dir.file_name().to_string_lossy().to_ascii_lowercase();
        if folder != "systextures" || !dir.file_type().map_err(error)?.is_dir() {
            continue;
        }
        for entry in fs::read_dir(dir.path()).map_err(error)? {
            let entry = entry.map_err(error)?;
            let path = entry.path();
            if !path
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("utx"))
                || !entry.file_type().map_err(error)?.is_file()
            {
                continue;
            }
            let file = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if !gui_package(&file) {
                continue;
            }
            let key = format!("{folder}/{file}");
            let meta = entry.metadata().map_err(error)?;
            let size = meta.len();
            let time = meta
                .modified()
                .map_err(error)?
                .duration_since(UNIX_EPOCH)
                .map_err(error)?
                .as_nanos();
            let stamp = format!("v{VERSION}:{size}:{time}");
            if files.insert(key, Source { path, stamp, size }).is_some() {
                return Err("Дублирующиеся имена пакетов".into());
            }
        }
    }
    if files.is_empty() {
        return Err("В SysTextures нет известных пакетов интерфейса.".into());
    }
    Ok(files)
}

enum Event<'a> {
    Item(&'a str, Texture, usize),
    Done(&'a str, usize, Option<String>),
}

fn parse<'a>(
    key: &'a str,
    source: &Source,
    stop: &AtomicBool,
    send: &mpsc::SyncSender<Event<'a>>,
) -> Result<()> {
    let mut skipped = 0;
    let mut example = None;
    let p = Package::load(&source.path)?;
    let mut compressor = zstd::bulk::Compressor::new(1).map_err(error)?;
    let file = key.rsplit('/').next().unwrap_or(key);
    for e in &p.exports {
        if stop.load(Ordering::Acquire) {
            return Err(CANCEL.into());
        }
        if p.object(e.class) != "Texture" {
            continue;
        }
        match Texture::parse(&p, e, file) {
            Ok(None) => continue,
            Ok(Some(mut texture)) => {
                let raw = texture.bytes.len();
                if raw >= 1024 {
                    let compressed = compressor.compress(&texture.bytes).map_err(error)?;
                    if compressed.len() < raw {
                        texture.bytes = compressed;
                    }
                }
                send.send(Event::Item(key, texture, raw)).map_err(error)?;
            }
            Err(reason) => {
                skipped += 1;
                example.get_or_insert(reason);
            }
        }
    }
    send.send(Event::Done(key, skipped, example)).map_err(error)
}

pub(crate) fn import(
    root: &Path,
    app: &Path,
    rebuild: bool,
    stop: &AtomicBool,
    mut report: impl FnMut(&str) -> Result<()>,
) -> Result<()> {
    let begin = Instant::now();
    let target = app.join(DB);
    let mut replace = rebuild;
    if target.try_exists().map_err(error)? {
        let db = Connection::open_with_flags(&target, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(error)?;
        match version(&db)? {
            VERSION => {}
            0 if db.table_exists(None, "packages").map_err(error)?
                && db.table_exists(None, "textures").map_err(error)? =>
            {
                replace = true
            }
            _ => return Err("Неизвестный формат базы текстур. Файл сохранён.".into()),
        }
    } else {
        replace = true;
    }
    let summary = if replace {
        // Удаление строк оставило бы свободные страницы большой базы на диске.
        let temp = target.with_extension(format!("{}.tmp", std::process::id()));
        fs::File::create_new(&temp).map_err(error)?;
        let result = update(root, &temp, stop, &mut report).and_then(|summary| {
            if stop.load(Ordering::Acquire) {
                return Err(CANCEL.into());
            }
            fs::rename(&temp, &target).map_err(error)?;
            Ok(summary)
        });
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result?
    } else {
        update(root, &target, stop, &mut report)?
    };
    let bytes = fs::metadata(target).map_err(error)?.len();
    report(&format!(
        "{summary}, база {:.2} МиБ, время {:.2} с.",
        bytes as f64 / 1048576.0,
        begin.elapsed().as_secs_f64()
    ))
}

fn version(db: &Connection) -> Result<i64> {
    db.query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(error)
}

fn update(
    root: &Path,
    target: &Path,
    stop: &AtomicBool,
    report: &mut impl FnMut(&str) -> Result<()>,
) -> Result<String> {
    let files = scan(root)?;
    let identity = root
        .canonicalize()
        .map_err(error)?
        .to_str()
        .ok_or("Путь к игре недоступен")?
        .to_owned();
    let mut db = Connection::open(target).map_err(error)?;
    db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA auto_vacuum=FULL;")
        .map_err(error)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(error)?;
    tx.pragma_update(None, "user_version", VERSION)
        .map_err(error)?;
    tx.execute_batch("CREATE TABLE IF NOT EXISTS packages(file TEXT PRIMARY KEY,root TEXT NOT NULL,stamp TEXT NOT NULL,skipped INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS textures(file TEXT NOT NULL REFERENCES packages(file) ON DELETE CASCADE,
        name TEXT NOT NULL,width INTEGER NOT NULL,height INTEGER NOT NULL,format INTEGER NOT NULL,pixels BLOB NOT NULL,raw_size INTEGER NOT NULL,
        PRIMARY KEY(file,name));
        CREATE INDEX IF NOT EXISTS gallery ON textures(file,name,width,height);").map_err(error)?;
    let old = tx
        .prepare("SELECT file,root,stamp FROM packages")
        .map_err(error)?
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                (r.get::<_, String>(1)?, r.get::<_, String>(2)?),
            ))
        })
        .map_err(error)?
        .collect::<rusqlite::Result<BTreeMap<_, _>>>()
        .map_err(error)?;
    let mut jobs = Vec::new();
    let mut unsupported = 0;
    for key in old.keys().filter(|k| !files.contains_key(*k)) {
        tx.execute("DELETE FROM packages WHERE file=?1", [key])
            .map_err(error)?;
    }
    for (key, file) in &files {
        if old
            .get(key)
            .is_some_and(|(path, stamp)| path == &identity && stamp == &file.stamp)
        {
            continue;
        }
        let mut signature = [0u8; 4];
        fs::File::open(&file.path)
            .and_then(|mut f| f.read_exact(&mut signature))
            .map_err(|e| format!("{key}: {e}"))?;
        if signature == [0xff, 0xed, 0xfa, 0xce] {
            unsupported += 1;
            tx.execute("DELETE FROM packages WHERE file=?1", [key])
                .map_err(error)?;
            report(&format!("{key} · неподдерживаемый контейнер FF ED FA CE"))?;
            continue;
        }
        tx.execute(
            "INSERT OR REPLACE INTO packages VALUES(?1,?2,?3,0)",
            params![key, identity, file.stamp],
        )
        .map_err(error)?;
        jobs.push((key.as_str(), file));
    }
    jobs.sort_by_key(|(_, file)| std::cmp::Reverse(file.size));
    let largest = jobs.first().map_or(0, |(_, file)| file.size);
    let limit = (512 * 1024 * 1024 / (largest.saturating_add(32 * 1024 * 1024))).max(1) as usize;
    let workers = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .saturating_sub(1)
        .clamp(1, 6)
        .min(limit)
        .min(jobs.len());
    report(&format!(
        "Пакетов GUI {}, без изменений {}, потоков {workers}",
        files.len(),
        files.len() - jobs.len() - unsupported
    ))?;
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| -> Result<()> {
        let (sender, receiver) = mpsc::sync_channel(2);
        for _ in 0..workers {
            let send = sender.clone();
            let jobs = &jobs;
            let next = &next;
            std::thread::Builder::new()
                .spawn_scoped(scope, move || {
                    while !stop.load(Ordering::Acquire) {
                        let Some(&(key, file)) = jobs.get(next.fetch_add(1, Ordering::Relaxed))
                        else {
                            break;
                        };
                        if let Err(reason) = parse(key, file, stop, &send) {
                            let _ = send.send(Event::Done(key, 0, Some(reason)));
                            break;
                        }
                    }
                })
                .map_err(error)?;
        }
        drop(sender);
        let mut insert = tx
            .prepare("INSERT INTO textures VALUES(?1,?2,?3,?4,?5,?6,?7)")
            .map_err(error)?;
        let mut done = 0usize;
        for event in receiver {
            if stop.load(Ordering::Acquire) {
                return Err(CANCEL.into());
            }
            match event {
                Event::Item(key, t, raw) => {
                    insert
                        .execute(params![
                            key, t.name, t.width, t.height, t.format, t.bytes, raw
                        ])
                        .map_err(error)?;
                }
                Event::Done(key, 0, Some(reason)) => return Err(format!("{key}: {reason}")),
                Event::Done(key, skipped, example) => {
                    done += 1;
                    if let Some(reason) = example {
                        tx.execute(
                            "UPDATE packages SET skipped=?1 WHERE file=?2",
                            params![skipped, key],
                        )
                        .map_err(error)?;
                        report(&format!("{key} · пропущено {skipped} · {reason}"))?;
                    }
                    if done.is_multiple_of(16) || done == jobs.len() {
                        report(&format!("Обработано {done}/{}", jobs.len()))?;
                    }
                }
            }
        }
        if done != jobs.len() {
            return Err(CANCEL.into());
        }
        Ok(())
    })?;
    let (total, skipped): (usize, usize) = tx
        .query_row(
            "SELECT (SELECT count(*) FROM textures),coalesce(sum(skipped),0) FROM packages",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(error)?;
    if total == 0 {
        return Err("Не найдено поддерживаемых текстур. Прежняя база сохранена.".into());
    }
    if files != scan(root)? {
        return Err("Файлы игры изменились. Повторите импорт.".into());
    }
    if stop.load(Ordering::Acquire) {
        return Err(CANCEL.into());
    }
    tx.commit().map_err(error)?;
    Ok(format!(
        "Текстур {total}, пропущено текстур {skipped}, неподдерживаемых пакетов {unsupported}"
    ))
}

pub(crate) struct Catalog(Connection);

pub(crate) struct Item {
    pub file: String,
    pub name: String,
    pub width: u32,
    pub height: u32,
}

impl Catalog {
    pub fn open(app: &Path, root: &Path) -> Result<Self> {
        let db = Connection::open_with_flags(app.join(DB), OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(error)?;
        if version(&db)? != VERSION {
            return Err("Требуется импорт библиотеки GUI.".into());
        }
        let identity: String = db
            .query_row("SELECT root FROM packages LIMIT 1", [], |row| row.get(0))
            .map_err(error)?;
        if Path::new(&identity) != root.canonicalize().map_err(error)? {
            return Err("Каталог другого клиента. Повторите импорт.".into());
        }
        Ok(Self(db))
    }

    pub fn search(&self, filter: &str, offset: usize) -> Result<Vec<Item>> {
        let mut stmt=self.0.prepare_cached("SELECT file,name,width,height FROM textures
            WHERE instr(lower(name),?1)>0 OR instr(file,?1)>0 ORDER BY file,name LIMIT 101 OFFSET ?2").map_err(error)?;
        let items = stmt
            .query_map(params![filter.trim().to_ascii_lowercase(), offset], |r| {
                Ok(Item {
                    file: r.get(0)?,
                    name: r.get(1)?,
                    width: r.get(2)?,
                    height: r.get(3)?,
                })
            })
            .map_err(error)?;
        items.collect::<rusqlite::Result<_>>().map_err(error)
    }

    pub fn image(&self, item: &Item) -> Result<RgbaImage> {
        let (format,mut bytes,raw):(u8,Vec<u8>,usize)=self.0.query_row(
            "SELECT format,pixels,raw_size FROM textures WHERE file=?1 AND name=?2 AND width=?3 AND height=?4
             AND raw_size BETWEEN 1 AND ?5 AND length(pixels) BETWEEN 1 AND raw_size",
            params![item.file,item.name,item.width,item.height,MAX_BYTES],
            |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))
        ).map_err(error)?;
        if bytes.len() < raw {
            let mut decoder = zstd::bulk::Decompressor::new().map_err(error)?;
            decoder
                .set_parameter(zstd::zstd_safe::DParameter::WindowLogMax(20))
                .map_err(error)?;
            bytes = decoder.decompress(&bytes, raw).map_err(error)?;
            if bytes.len() != raw {
                return Err("Повреждён блок текстуры.".into());
            }
        }
        Texture {
            name: item.name.clone(),
            format,
            bytes,
            width: item.width,
            height: item.height,
        }
        .decode()
    }
}

fn save(path: PathBuf, image: &RgbaImage) -> Result<PathBuf> {
    use std::io::Write;
    fs::create_dir_all(path.parent().ok_or("Нет папки")?).map_err(error)?;
    let mut file = fs::File::create_new(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let result = (|| {
        let mut writer = std::io::BufWriter::new(&mut file);
        image
            .write_to(&mut writer, image::ImageFormat::Png)
            .map_err(error)?;
        writer.flush().map_err(error)
    })();
    drop(file);
    if let Err(e) = result {
        let _ = fs::remove_file(&path);
        return Err(e);
    }
    Ok(path)
}

pub(crate) fn save_icon(dir: &Path, id: u32, image: &RgbaImage) -> Result<PathBuf> {
    if image.width() != image.height() || image.width() < 16 || !matches!(id,0..=57|88..=118) {
        return Err("Для профессии нужна квадратная текстура от 16 пикселей.".into());
    }
    if dir.join(format!("{id}.tga")).try_exists().map_err(error)? {
        return Err("Для профессии уже задан TGA. Существующий файл сохранён.".into());
    }
    let side = image.width().min(256);
    let tile = image::imageops::resize(image, side, side, image::imageops::FilterType::Triangle);
    save(dir.join(format!("{id}.png")), &tile)
}

pub(crate) fn export(dir: &Path, item: &Item, image: &RgbaImage) -> Result<PathBuf> {
    let name: String = item
        .name
        .chars()
        .filter(|v| v.is_ascii_alphanumeric() || matches!(v, '_' | '-' | '.'))
        .take(80)
        .collect();
    let stamp = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(error)?
        .as_nanos();
    save(dir.join(format!("texture-{name}-{stamp}.png")), image)
}
