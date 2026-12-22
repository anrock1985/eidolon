use std::ffi::OsStr;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

#[cfg(windows)]
fn settings_path() -> Result<PathBuf, String> {
    let dir = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or("ERR-IG-024: нет каталога пользователя Windows.")?;
    Ok(dir.join("Eidolon").join("client.path"))
}

#[cfg(windows)]
pub(crate) fn game() -> Result<PathBuf, String> {
    match fs::read_to_string(settings_path()?) {
        Ok(value) if Path::new(&value).is_absolute() => Ok(PathBuf::from(value)),
        Ok(_) => Err("ERR-IG-001: заново выберите папку игры в настройках.".into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(PathBuf::from(r"C:\L2CAT")),
        Err(e) => Err(format!(
            "ERR-IG-024: не удалось прочитать настройки клиента. {e}"
        )),
    }
}

#[cfg(windows)]
pub(super) fn configured() -> Result<PathBuf, String> {
    executable(&game()?)
}

fn executable(root: &Path) -> Result<PathBuf, String> {
    let file = root.join("system").join("l2.exe");
    resolve(
        file.to_str()
            .ok_or("ERR-IG-001: недопустимое имя каталога.")?,
    )
    .map_err(|e| {
        format!(
            "ERR-IG-001: {}. {e} Проверьте папку игры в настройках.",
            file.display()
        )
    })
}

#[cfg(windows)]
pub(crate) fn save(input: &str) -> Result<PathBuf, String> {
    save_to(&settings_path()?, input)
}

fn save_to(settings: &Path, input: &str) -> Result<PathBuf, String> {
    let mut root = PathBuf::from(input.trim().trim_matches('"'));
    if root
        .file_name()
        .is_some_and(|s| s.eq_ignore_ascii_case("system"))
        && root.join("l2.exe").is_file()
    {
        root.pop();
    }
    executable(&root)?;
    let temp = settings.with_extension("tmp");
    fs::write(
        &temp,
        root.to_str()
            .ok_or("ERR-IG-001: недопустимое имя каталога.")?,
    )
    .and_then(|_| fs::rename(&temp, settings))
    .map_err(|e| format!("ERR-IG-024: не удалось сохранить каталог игры. {e}"))?;
    Ok(root)
}

pub(super) fn resolve(input: &str) -> Result<PathBuf, String> {
    let input = input.trim();
    let unquoted = input
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .unwrap_or(input);
    let path = Path::new(unquoted);
    if !path.is_absolute() {
        return Err("Путь не абсолютный. Скопируйте полный путь из Проводника.".into());
    }
    let metadata = fs::metadata(path).map_err(|error| path_error(&error, false))?;
    let executable = if metadata.is_dir() {
        let executable = path.join("l2.exe");
        let metadata = fs::metadata(&executable).map_err(|error| path_error(&error, true))?;
        if !metadata.is_file() {
            return Err("В выбранной папке l2.exe не является файлом.".into());
        }
        executable
    } else {
        if !metadata.is_file()
            || !path
                .file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|name| name.eq_ignore_ascii_case("l2.exe"))
        {
            return Err("Выбранный файл должен называться l2.exe.".into());
        }
        path.to_owned()
    };
    File::open(&executable).map_err(|error| path_error(&error, false))?;
    Ok(executable)
}

fn path_error(error: &io::Error, inside_directory: bool) -> String {
    match error.kind() {
        io::ErrorKind::NotFound if inside_directory => "В выбранной папке нет l2.exe.".into(),
        io::ErrorKind::NotFound => "Файл не найден по указанному пути.".into(),
        io::ErrorKind::PermissionDenied => format!("Нет доступа к указанному пути: {error}."),
        _ => format!("Не удалось прочитать указанный путь: {error}."),
    }
}

#[cfg(test)]
mod tests {
    use super::resolve;
    use crate::run_log::create_run_directory;
    use std::fs;

    #[test]
    fn saving_the_game_accepts_system_and_keeps_the_previous_path_on_error() {
        let game = create_run_directory(&std::env::temp_dir(), "Игра с пробелами").unwrap();
        let system = game.join("system");
        let settings = game.join("client.path");
        fs::create_dir(&system).unwrap();
        fs::write(system.join("l2.exe"), []).unwrap();
        for path in [&game, &system] {
            assert_eq!(
                super::save_to(&settings, path.to_str().unwrap()).unwrap(),
                game
            );
        }
        assert!(super::save_to(&settings, "missing").is_err());
        assert_eq!(
            fs::read_to_string(settings).unwrap(),
            game.to_str().unwrap()
        );
        fs::remove_dir_all(game).unwrap();
    }

    #[test]
    fn accepts_quoted_file_and_its_directory() {
        let directory = create_run_directory(&std::env::temp_dir(), "eidolon client").unwrap();
        let executable = directory.join("l2.exe");
        fs::File::create_new(&executable).unwrap();

        let direct = resolve(&format!("  \"{}\"  ", executable.display()));
        let from_directory = resolve(directory.to_str().unwrap());
        fs::remove_dir_all(directory).unwrap();

        assert_eq!(direct.unwrap(), executable);
        assert_eq!(from_directory.unwrap(), executable);
    }

    #[test]
    fn distinguishes_missing_executable_and_relative_path() {
        let directory = create_run_directory(&std::env::temp_dir(), "eidolon-path").unwrap();
        let missing = resolve(directory.join("l2.exe").to_str().unwrap()).unwrap_err();
        let relative = resolve("system/l2.exe").unwrap_err();
        fs::remove_dir(directory).unwrap();

        assert!(missing.contains("Файл не найден"));
        assert!(relative.contains("Путь не абсолютный"));
    }
}
