use std::ffi::OsStr;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

pub(crate) fn resolve(input: &str) -> Result<PathBuf, String> {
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
