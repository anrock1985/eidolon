//! Пункт 11. Рабочие потоки готовят регионы, одна транзакция публикует набор.
#[cfg(any(test, windows))]
mod cache;
mod client;
#[cfg(any(test, windows))]
pub(crate) use cache::prepare_client;
mod codec;
#[cfg(test)]
mod fixtures;
mod geometry;
pub(crate) mod package;
mod parallel;
#[cfg(test)]
mod tests;

#[cfg(not(windows))]
use crate::console::show;
use crate::run_log::RunLog;
use rusqlite::{params, Connection, OpenFlags};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Mutex};
use std::time::Instant;

type Result<T> = std::result::Result<T, String>;
type Region = (u8, u8);
const NAME: &str = "interlude.geodata.db";
const FORMAT: i64 = 2;
const APP: i64 = 0x45494744;
// Уровень 6 выбран по времени и размеру на корпусе L2J. Схема и декодер прежние.
const COMPRESSION_LEVEL: i32 = 6;
const MAX_REGION: usize = 64 * 1024 * 1024;
fn error(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn root(release: &Path) -> &Path {
    release.parent().unwrap_or(release)
}
pub(crate) fn directory(release: &Path) -> Result<PathBuf> {
    let config = root(release).join("eidolon-geodata.path");
    match fs::read_to_string(&config) {
        Ok(text) if Path::new(text.trim()).is_absolute() => Ok(PathBuf::from(text.trim())),
        Ok(_) => Err(format!("Проверьте абсолютный путь в {}", config.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(root(release).join("data")),
        Err(e) => Err(format!("{}: {e}", config.display())),
    }
}

#[cfg(not(windows))]
fn ask(log: &RunLog, prompt: &str) -> Result<String> {
    show(log, prompt)?;
    let mut value = String::new();
    if std::io::stdin().read_line(&mut value).map_err(error)? == 0 {
        return Err("Ввод закрыт".into());
    }
    Ok(value.trim().trim_matches('"').to_owned())
}
#[cfg(not(windows))]
pub(crate) fn menu(release: &Path, log: &RunLog) -> Result<()> {
    prepare(
        release,
        log,
        |question, prompt| {
            if matches!(question, Question::Publish) {
                ask(
                    log,
                    &format!("{prompt} Введите 1 для замены или Enter для сохранения черновика: "),
                )
            } else {
                ask(log, prompt)
            }
        },
        |line| show(log, line),
    )
}

pub(crate) enum Question {
    Destination,
    Rebuild,
    Source,
    Regions,
    Publish,
}

pub(crate) fn prepare(
    release: &Path,
    log: &RunLog,
    mut ask: impl FnMut(Question, &str) -> Result<String>,
    mut report: impl FnMut(&str) -> Result<()>,
) -> Result<()> {
    log.record("event=geodata_started")?;
    let default = directory(release).unwrap_or_else(|_| root(release).join("data"));
    let path = ask(
        Question::Destination,
        &format!("Общая папка базы [Enter — {}]: ", default.display()),
    )?;
    let folder = if path.is_empty() {
        default
    } else {
        PathBuf::from(path)
    };
    if !folder.is_absolute() {
        return Err("Укажите полный путь к папке".into());
    }
    let target = folder.join(NAME);
    let exists = target.try_exists().map_err(error)?;
    let reuse = exists
        && ask(
            Question::Rebuild,
            "Enter — подключить существующую базу, 1 — пересоздать: ",
        )? != "1";
    if reuse {
        let db = open(&target)?;
        let count = validate(&db)?;
        report(&format!("Готовая база, регионов: {count}\n"))?;
        if db.table_exists(None, "omissions").map_err(error)? {
            let omitted: String = db
                .query_row("SELECT regions FROM omissions", [], |row| row.get(0))
                .map_err(error)?;
            report(&format!("В базе отсутствуют регионы: {omitted}\n"))?;
        }
    } else {
        let source = PathBuf::from(ask(
            Question::Source,
            "Папка клиента (Maps, Textures, StaticMeshes) или папка .l2j: ",
        )?);
        if !source.is_absolute() {
            return Err("Укажите полный путь к источнику".into());
        }

        let regions = ask(
            Question::Regions,
            "Регионы через пробел (пример 17_22), Enter — все, retry — продолжить неполный набор. Выбор заменяет весь набор: ",
        )?;
        let start = Instant::now();
        let mut waiting = std::time::Duration::ZERO;
        build_with_confirmation(
            &source,
            &target,
            &regions,
            |msg| report(&format!("{msg}\n")),
            |count, missing| {
                let pause = Instant::now();
                let prompt = format!(
                    "Нет ресурсов для регионов {missing}. Опубликовать {count} готовых регионов \
                     и заменить базу в {}?",
                    folder.display()
                );
                let answer = ask(Question::Publish, &prompt)?;
                waiting = pause.elapsed();
                Ok(answer == "1")
            },
        )?;
        report(&format!(
            "event=geodata_encoded seconds={:.2} bytes={}\n",
            start.elapsed().saturating_sub(waiting).as_secs_f64(),
            fs::metadata(&target).map_err(error)?.len()
        ))?;
    }
    activate(release, &folder)?;
    report(&format!("Геодата подключена: {}\n", target.display()))
}

fn activate(release: &Path, folder: &Path) -> Result<()> {
    let config = root(release).join("eidolon-geodata.path");
    crate::doors::install(folder)?;
    if folder != root(release).join("data") || config.exists() {
        let temp = config.with_extension(format!("{}.tmp", std::process::id()));
        fs::write(&temp, folder.to_string_lossy().as_bytes()).map_err(error)?;
        fs::rename(&temp, &config).map_err(|e| {
            format!(
                "База готова, не удалось сохранить {}: {e}",
                config.display()
            )
        })?;
    }
    Ok(())
}

pub(crate) fn open(path: &Path) -> Result<Connection> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(error)?;
    let app: i64 = db
        .query_row("PRAGMA application_id", [], |row| row.get(0))
        .map_err(error)?;
    let version: i64 = db
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(error)?;
    if app != APP || version != FORMAT {
        return Err(format!("Несовместимая база {}", path.display()));
    }
    Ok(db)
}

fn verify_and_sync(db: Connection, path: &Path, completed: usize) -> Result<()> {
    if completed > 0 && validate(&db)? != completed {
        return Err("Несовпадение числа регионов".into());
    }
    db.close().map_err(|(_, e)| error(e))?;
    fs::OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(error)?
        .sync_all()
        .map_err(error)?;
    Ok(())
}

fn validate(db: &Connection) -> Result<usize> {
    let check: String = db
        .query_row("PRAGMA quick_check", [], |row| row.get(0))
        .map_err(error)?;
    if check != "ok" {
        return Err(check);
    }
    let (count, tiles): (usize, usize) = db
        .query_row(
            "SELECT count(*), (SELECT count(*) FROM tiles) FROM regions",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(error)?;
    if count == 0 || tiles != count * 64 {
        return Err("Неполная база геодаты".into());
    }
    // Проверяем также декодер на самом крупном регионе. Остальные CRC
    // сверяются по мере чтения, без полной распаковки мира при подключении.
    let sample: i32 = db
        .query_row(
            "SELECT id FROM regions ORDER BY size DESC LIMIT 1",
            [],
            |row| row.get(0),
        )
        .map_err(error)?;
    read(db, sample / 256, sample % 256)?.ok_or("Недопустимый ключ региона")?;
    Ok(count)
}

#[cfg(any(test, windows))]
pub(crate) fn database(release: &Path) -> Result<Option<(PathBuf, Connection)>> {
    let path = directory(release)?.join(NAME);
    if path.try_exists().map_err(error)? {
        let db = open(&path)?;
        #[cfg(windows)]
        if db.table_exists(None, "client_cache").map_err(error)? {
            cache::check_game(&db, &crate::release_login::client_path::game()?)?;
        }
        return Ok(Some((path, db)));
    }
    if root(release).join("eidolon-geodata.path").exists() {
        return Err(format!("Нет файла {}", path.display()));
    }
    Ok(None)
}

fn key((x, y): Region) -> i64 {
    i64::from(x) * 256 + i64::from(y)
}

pub(crate) fn read(db: &Connection, x: i32, y: i32) -> Result<Option<Vec<u8>>> {
    use rusqlite::OptionalExtension;
    let (Ok(x), Ok(y)) = (u8::try_from(x), u8::try_from(y)) else {
        return Ok(None);
    };
    let id = key((x, y));
    let Some((size, crc)) = db
        .query_row("SELECT size,crc FROM regions WHERE id=?1", [id], |row| {
            Ok((row.get::<_, usize>(0)?, row.get::<_, u32>(1)?))
        })
        .optional()
        .map_err(error)?
    else {
        return Ok(None);
    };
    if size > MAX_REGION {
        return Err("Размер региона вне предела".into());
    }
    let mut output = Vec::with_capacity(size);
    let mut rows = vec![Vec::new(); 32];
    for index in 0..64 {
        let tile = read_tile(db, id * 64 + index)?;
        for (row, data) in rows.iter_mut().zip(tile) {
            row.extend(data);
        }
        if index % 8 == 7 {
            for line in &mut rows {
                if output.len() + line.len() > size {
                    return Err("Переполнение региона".into());
                }
                output.extend_from_slice(line);
                line.clear();
            }
        }
    }
    if output.len() != size || crc32fast::hash(&output) != crc {
        return Err(format!("Ошибка CRC региона {x}_{y}"));
    }
    Ok(Some(output))
}

pub(crate) fn read_tile(db: &Connection, id: i64) -> Result<Vec<Vec<u8>>> {
    let mut query = db
        .prepare_cached("SELECT layered,crc,payload FROM tiles WHERE id=?1")
        .map_err(error)?;
    let mut result = query.query([id]).map_err(error)?;
    let row = result.next().map_err(error)?.ok_or("Пропущен фрагмент")?;
    let crc: u32 = row.get(1).map_err(error)?;
    let data = row.get_ref(2).map_err(error)?.as_blob().map_err(error)?;
    let mut decoder = zstd::bulk::Decompressor::new().map_err(error)?;
    decoder
        .set_parameter(zstd::zstd_safe::DParameter::WindowLogMax(23))
        .map_err(error)?;
    let bytes = decoder.decompress(data, codec::MAX_FRAME).map_err(error)?;
    let mut rows = vec![Vec::new(); 32];
    codec::Predictor::default().decode(&bytes, row.get(0).map_err(error)?, &mut rows)?;
    let mut checksum = crc32fast::Hasher::new();
    for row in &rows {
        checksum.update(row);
    }
    if checksum.finalize() != crc {
        return Err(format!("Ошибка CRC фрагмента {id}"));
    }
    Ok(rows)
}

type RegionResult<T> = std::result::Result<T, RegionError>;

#[derive(Debug)]
enum RegionError {
    Missing(String),
    Failed(String),
}
impl From<String> for RegionError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}
impl From<&str> for RegionError {
    fn from(message: &str) -> Self {
        Self::Failed(message.to_owned())
    }
}

struct Encoded {
    size: usize,
    crc: u32,
    tiles: Vec<(bool, u32, Vec<u8>)>,
    detail: String,
}
fn encode(
    path: &Path,
    id: Region,
    client: bool,
    width: impl Fn() -> usize,
) -> RegionResult<Encoded> {
    let started = Instant::now();
    let (bytes, detail) = if client {
        client::generate(path, id, &width)?
    } else {
        if fs::metadata(path).map_err(error)?.len() > MAX_REGION as u64 {
            return Err("Слишком большой регион".into());
        }
        (fs::read(path).map_err(error)?, String::new())
    };
    if bytes.len() > MAX_REGION {
        return Err("Слишком большой регион".into());
    }
    let generated = started.elapsed();
    let fragments = codec::split(&bytes)?;
    let size = bytes.len();
    let crc = crc32fast::hash(&bytes);
    drop(bytes);
    let groups = parallel::ranges(fragments.len(), width(), |range| {
        let mut compressor = zstd::bulk::Compressor::new(COMPRESSION_LEVEL).map_err(error)?;
        let mut predictor = codec::Predictor::default();
        let mut tiles = Vec::with_capacity(range.len());
        for raw in &fragments[range] {
            // Малые фрагменты не окупят второй проход. Остальные сравниваем по реальному размеру.
            let simple = predictor.encode(raw, false)?;
            let mut frame = compressor.compress(&simple).map_err(error)?;
            let mut layered = false;
            if frame.len() > 1024 && simple[..1024].contains(&2) {
                let alternative = compressor
                    .compress(&predictor.encode(raw, true)?)
                    .map_err(error)?;
                if alternative.len() + 1024 <= frame.len() {
                    frame = alternative;
                    layered = true;
                }
            }
            frame.shrink_to_fit();
            tiles.push((layered, crc32fast::hash(raw), frame));
        }
        Ok(tiles)
    })?;
    Ok(Encoded {
        size,
        crc,
        tiles: groups.into_iter().flatten().collect(),
        detail: format!(
            "{detail} input_ms={} encode_ms={}",
            generated.as_millis(),
            (started.elapsed() - generated).as_millis()
        ),
    })
}

fn sources(source: &Path) -> Result<(bool, Vec<(Region, PathBuf)>)> {
    let client = source.join("Maps").is_dir();
    let dir = if client {
        source.join("Maps")
    } else {
        source.to_owned()
    };
    let mut jobs = Vec::new();
    for entry in fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        let path = entry.map_err(error)?.path();
        let ext = if client { "unr" } else { "l2j" };
        if !path
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case(ext))
        {
            continue;
        }
        let Some((a, b)) = path
            .file_stem()
            .and_then(|v| v.to_str())
            .and_then(|s| s.split_once('_'))
        else {
            continue;
        };
        let (Ok(x), Ok(y)) = (a.parse::<u8>(), b.parse::<u8>()) else {
            continue;
        };
        jobs.push(((x, y), path));
    }
    if jobs.is_empty() {
        return Err("Нет карт Maps/XX_YY.unr или файлов XX_YY.l2j".into());
    }
    jobs.sort();
    Ok((client, jobs))
}

// Черновик нельзя подключить как карту даже после переименования.
const PARTIAL_APP: i64 = 0x45494750;

fn source_stamp(path: &Path) -> Result<String> {
    let info = fs::metadata(path).map_err(error)?;
    let modified = info
        .modified()
        .map_err(error)?
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(error)?;
    Ok(format!("{}:{}", info.len(), modified.as_nanos()))
}

fn resume(db: &Connection, source: &str, jobs: &mut Vec<(Region, PathBuf)>) -> Result<usize> {
    let app: i64 = db
        .query_row("PRAGMA application_id", [], |row| row.get(0))
        .map_err(error)?;
    if app != PARTIAL_APP {
        return Err("Неизвестный формат черновика геодаты".into());
    }
    let previous: String = db
        .query_row("SELECT source FROM batch", [], |row| row.get(0))
        .map_err(error)?;
    if previous != source {
        return Err("Другой источник или версия кодировщика. Запустите генерацию заново".into());
    }
    let mut pending = std::collections::BTreeMap::new();
    let mut rows = db.prepare("SELECT id,stamp FROM inputs").map_err(error)?;
    for item in rows
        .query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?))
        })
        .map_err(error)?
    {
        let (id, stamp) = item.map_err(error)?;
        pending.insert(id, stamp);
    }
    let total = pending.len();
    let mut retry = Vec::new();
    for (region, path) in jobs.drain(..) {
        let Some(stamp) = pending.remove(&key(region)) else {
            continue;
        };
        if let Some(stamp) = stamp {
            if source_stamp(&path)? != stamp {
                return Err(format!(
                    "Изменён готовый регион {}. Нужна новая генерация",
                    path.display()
                ));
            }
            read(db, region.0.into(), region.1.into())?
                .ok_or("В черновике нет готового региона")?;
        } else {
            retry.push((region, path));
        }
    }
    if !pending.is_empty() || retry.is_empty() {
        return Err("Проверьте состав регионов в источнике и черновике".into());
    }
    *jobs = retry;
    Ok(total)
}

#[cfg(test)]
pub(crate) fn build(
    source: &Path,
    target: &Path,
    selection: &str,
    progress: impl FnMut(&str) -> Result<()>,
) -> Result<()> {
    build_with_confirmation(source, target, selection, progress, |_, _| Ok(false))
}

fn build_with_confirmation(
    source: &Path,
    target: &Path,
    selection: &str,
    progress: impl FnMut(&str) -> Result<()>,
    confirm: impl FnOnce(usize, &str) -> Result<bool>,
) -> Result<()> {
    build_map(source, target, selection, progress, confirm, |_| Ok(()))
}

fn build_map(
    source: &Path,
    target: &Path,
    selection: &str,
    mut progress: impl FnMut(&str) -> Result<()>,
    confirm: impl FnOnce(usize, &str) -> Result<bool>,
    finalize: impl Fn(&Connection) -> Result<()>,
) -> Result<()> {
    let (client, mut jobs) = sources(source)?;
    let partial = target.with_extension("partial");
    let retry = selection.trim().eq_ignore_ascii_case("retry");
    if jobs.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return Err("В источнике несколько файлов одного региона".into());
    }
    if !retry && !selection.trim().is_empty() {
        let mut requested = std::collections::BTreeSet::new();
        for token in selection.split_whitespace() {
            let (x, y) = token
                .split_once('_')
                .ok_or("Укажите регионы в формате XX_YY")?;
            requested.insert((
                x.parse::<u8>().map_err(error)?,
                y.parse::<u8>().map_err(error)?,
            ));
        }
        jobs.retain(|(id, _)| requested.remove(id));
        if let Some((x, y)) = requested.first() {
            return Err(format!("Регион {x}_{y} отсутствует в источнике"));
        }
    }
    let identity = format!(
        "mesh2:{}:{client}:{}",
        env!("CARGO_PKG_VERSION"),
        source.canonicalize().map_err(error)?.display()
    );
    let parent = target.parent().ok_or("Нет папки")?;
    fs::create_dir_all(parent).map_err(error)?;
    let temp = target.with_extension(format!("{}.tmp", std::process::id()));
    fs::File::create_new(&temp).map_err(error)?;
    let result = (|| {
        if retry {
            fs::copy(&partial, &temp)
                .map_err(|e| format!("Черновик {}: {e}", partial.display()))?;
        }
        let mut db = Connection::open(&temp).map_err(error)?;
        let total = if retry {
            resume(&db, &identity, &mut jobs)?
        } else {
            db.execute_batch(
                "PRAGMA page_size=1024;
                 PRAGMA journal_mode=OFF;
                 PRAGMA synchronous=OFF;
                 CREATE TABLE batch(source TEXT NOT NULL);
                 CREATE TABLE inputs(id INTEGER PRIMARY KEY,stamp TEXT);
                 CREATE TABLE regions(id INTEGER PRIMARY KEY,size INTEGER NOT NULL,crc INTEGER NOT NULL);
                 CREATE TABLE tiles(id INTEGER PRIMARY KEY,layered INTEGER NOT NULL,
                                    crc INTEGER NOT NULL,payload BLOB NOT NULL);",
            )
            .map_err(error)?;
            db.execute("INSERT INTO batch VALUES (?1)", [&identity])
                .map_err(error)?;
            for (region, _) in &jobs {
                db.execute("INSERT INTO inputs(id) VALUES (?1)", [key(*region)])
                    .map_err(error)?;
            }
            jobs.len()
        };
        let budget = parallel::Budget::new(client, jobs.len());
        // Крупные пакеты лучше начать до того, как очередь почти опустела.
        jobs.sort_by_cached_key(|(_, path)| {
            std::cmp::Reverse(fs::metadata(path).map_or(0, |m| m.len()))
        });
        let threads = budget.regions;
        progress(&format!(
            "event=geodata_workers threads={} parallel_regions={threads} available_mib={:?} zstd_level={COMPRESSION_LEVEL}",
            budget.threads, budget.memory
        ))?;
        progress(&format!(
            "Источник {}, регионов {}, потоков {}, сохранено {}",
            source.display(),
            jobs.len(),
            budget.threads,
            total - jobs.len()
        ))?;
        let mut failed = Vec::new();
        let mut missing = Vec::new();
        db.pragma_update(None, "application_id", PARTIAL_APP)
            .map_err(error)?;
        db.pragma_update(None, "user_version", FORMAT)
            .map_err(error)?;
        let tx = db.transaction().map_err(error)?;
        let queue = Mutex::new(jobs.iter());
        std::thread::scope(|scope| -> Result<()> {
            let (send, recv) = mpsc::sync_channel(threads.min(4));
            let budget = &budget;
            for slot in 0..threads {
                let sender = send.clone();
                let pending = &queue;
                std::thread::Builder::new()
                    .spawn_scoped(scope, move || loop {
                        let Some(&(id, ref path)) = pending.lock().unwrap().next() else {
                            break;
                        };
                        let region = source_stamp(path)
                            .map_err(RegionError::Failed)
                            .and_then(|stamp| {
                                encode(path, id, client, || budget.width(slot))
                                    .map(|region| (stamp, region))
                            })
                            .map_err(|err| match err {
                                RegionError::Failed(msg) => {
                                    RegionError::Failed(format!("{}: {msg}", path.display()))
                                }
                                other => other,
                            });
                        budget.finish_region();
                        if sender.send((id, region)).is_err() {
                            break;
                        }
                    })
                    .map_err(error)?;
            }
            drop(send);
            let mut insert = tx
                .prepare("INSERT INTO tiles VALUES (?1,?2,?3,?4)")
                .map_err(error)?;
            for (index, (id, result)) in recv.into_iter().enumerate() {
                let (stamp, region) = match result {
                    Ok(done) => done,
                    Err(RegionError::Missing(reason)) => {
                        let name = format!("{}_{}", id.0, id.1);
                        progress(&format!(
                            "event=region_missing region={name} reason={reason}"
                        ))?;
                        missing.push(name);
                        continue;
                    }
                    Err(RegionError::Failed(err)) => {
                        let name = format!("{}_{}", id.0, id.1);
                        progress(&format!("event=region_failed region={name} error={err}"))?;
                        failed.push(name);
                        continue;
                    }
                };
                tx.execute(
                    "UPDATE inputs SET stamp=?1 WHERE id=?2",
                    params![stamp, key(id)],
                )
                .map_err(error)?;
                tx.execute(
                    "INSERT INTO regions VALUES (?1,?2,?3)",
                    params![key(id), region.size, region.crc],
                )
                .map_err(error)?;
                for (i, (mode, crc, data)) in region.tiles.into_iter().enumerate() {
                    insert
                        .execute(params![key(id) * 64 + i as i64, mode, crc, data])
                        .map_err(error)?;
                }
                progress(&format!(
                    "[{}/{}] {}_{} crc={:08x} {}",
                    index + 1,
                    jobs.len(),
                    id.0,
                    id.1,
                    region.crc,
                    region.detail
                ))?;
            }
            Ok(())
        })?;
        tx.commit().map_err(error)?;
        let completed = total - failed.len() - missing.len();
        failed.sort();
        missing.sort();
        let omitted = missing.join(" ");
        progress(&format!(
            "event=geodata_summary total={total} completed={completed} failed={} regions=[{}] missing={} missing_regions=[{omitted}]",
            failed.len(), failed.join(" "), missing.len()
        ))?;
        let incomplete = !failed.is_empty() || !missing.is_empty();
        if !incomplete {
            finalize(&db)?;
            db.execute_batch("DROP TABLE inputs; DROP TABLE batch;")
                .map_err(error)?;
            db.pragma_update(None, "application_id", APP)
                .map_err(error)?;
        }
        verify_and_sync(db, &temp, completed)?;
        if incomplete {
            fs::rename(&temp, &partial).map_err(error)?;
            if completed == 0 || !failed.is_empty() || !confirm(completed, &omitted)? {
                return Err(format!(
                    "Готово {completed}/{total}. Рабочая база не изменена. Черновик {}. \
                     Исправьте ошибки и введите retry вместо регионов",
                    partial.display()
                ));
            }
            // Оставляем черновик для retry после получения отсутствующих пакетов.
            fs::File::create_new(&temp).map_err(error)?;
            fs::copy(&partial, &temp).map_err(error)?;
            let db = Connection::open(&temp).map_err(error)?;
            db.execute_batch(
                "DROP TABLE inputs;
                 DROP TABLE batch;
                 CREATE TABLE omissions(regions TEXT NOT NULL);",
            )
            .map_err(error)?;
            db.execute("INSERT INTO omissions VALUES (?1)", [&omitted])
                .map_err(error)?;
            finalize(&db)?;
            db.pragma_update(None, "application_id", APP)
                .map_err(error)?;
            verify_and_sync(db, &temp, completed)?;
        }
        fs::rename(&temp, target).map_err(error)?;
        if incomplete {
            return progress(&format!(
                "event=geodata_published_partial completed={completed} missing_regions=[{omitted}]"
            ));
        }
        if let Err(e) = fs::remove_file(&partial) {
            if e.kind() != std::io::ErrorKind::NotFound {
                progress(&format!(
                    "Не удалось удалить черновик {}: {e}",
                    partial.display()
                ))?;
            }
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}
