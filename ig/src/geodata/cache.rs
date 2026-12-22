//! Карта по данным локального клиента. Настройки и пункт 11 используют общий указатель на базу.
use super::{activate, build_map, error, open, root, source_stamp, validate, Result, NAME};
use rusqlite::Connection;
use std::fs;
use std::path::Path;

fn game_key(game: &Path) -> Result<String> {
    let path = game.canonicalize().map_err(error)?;
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| "Недопустимый путь к игре.".into())
}

pub(super) fn check_game(db: &Connection, game: &Path) -> Result<()> {
    let saved: String = db
        .query_row("SELECT game FROM client_cache", [], |row| row.get(0))
        .map_err(error)?;
    if saved != game_key(game)? {
        return Err(
            "Карта подготовлена для другого клиента. Откройте настройки и подготовьте геодату."
                .into(),
        );
    }
    Ok(())
}

fn manifest(game: &Path) -> Result<String> {
    // Общая модель или текстура может изменить несколько регионов. При её замене обновляем весь набор.
    let mut files = Vec::new();
    for (folder, extension) in [
        ("Maps", "unr"),
        ("Textures", "utx"),
        ("StaticMeshes", "usx"),
    ] {
        let dir = game.join(folder);
        let entries = fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        for entry in entries {
            let path = entry.map_err(error)?.path();
            if path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case(extension))
            {
                let stamp = source_stamp(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                files.push(format!("{folder}/{:?} {stamp}", path.file_name()));
            }
        }
    }
    files.sort_unstable();
    // Версию пересматриваем при изменении геометрии, независимо от номера выпуска панели.
    Ok(format!("mesh2\n{}", files.join("\n")))
}

fn reuse(path: &Path, game: &Path, expected: &str) -> Result<(usize, Option<String>)> {
    let db = open(path)?;
    check_game(&db, game)?;
    let saved: String = db
        .query_row("SELECT manifest FROM client_cache", [], |row| row.get(0))
        .map_err(error)?;
    if saved != expected {
        return Err("Ресурсы клиента изменились.".into());
    }
    let count = validate(&db)?;
    let omitted = if db.table_exists(None, "omissions").map_err(error)? {
        Some(
            db.query_row("SELECT regions FROM omissions", [], |row| row.get(0))
                .map_err(error)?,
        )
    } else {
        None
    };
    Ok((count, omitted))
}

pub(crate) fn prepare_client(
    release: &Path,
    game: &Path,
    force: bool,
    confirm: impl FnOnce(usize, &str) -> Result<bool>,
    mut report: impl FnMut(&str) -> Result<()>,
) -> Result<()> {
    report("Проверка карт, текстур и моделей клиента…")?;
    let key = game_key(game)?;
    let stamp = manifest(game)?;
    let id = crc32fast::hash(key.as_bytes());
    let folder = root(release).join("data").join(format!("client-{id:08x}"));
    let target = folder.join(NAME);
    if !force && target.try_exists().map_err(error)? {
        match reuse(&target, game, &stamp) {
            Ok((count, omitted)) => {
                if let Some(regions) = omitted {
                    report(&format!(
                        "Ранее подтверждён неполный набор. Пропущены регионы: {regions}"
                    ))?;
                }
                activate(release, &folder)?;
                return report(&format!(
                    "Геодата актуальна. Регионов: {count}. База подключена: {}",
                    target.display()
                ));
            }
            Err(reason) => report(&format!("Требуется пересоздание карты. {reason}"))?,
        }
    }
    report("Подготовка SQLite. Дождитесь окончания обработки регионов.")?;
    build_map(game, &target, "", &mut report, confirm, |db| {
        if manifest(game)? != stamp || game_key(game)? != key {
            return Err(
                "Во время обработки изменились ресурсы клиента. Повторите подготовку.".into(),
            );
        }
        db.execute_batch("CREATE TABLE client_cache(game TEXT NOT NULL, manifest TEXT NOT NULL);")
            .map_err(error)?;
        db.execute("INSERT INTO client_cache VALUES (?1,?2)", [&key, &stamp])
            .map_err(error)?;
        Ok(())
    })?;
    activate(release, &folder)?;
    report(&format!(
        "Геодата подготовлена и подключена: {}",
        target.display()
    ))
}
