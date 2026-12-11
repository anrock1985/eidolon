use std::fmt::Display;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub(crate) fn create_run_directory(root: &Path, mode: &str) -> io::Result<PathBuf> {
    fs::create_dir_all(root)?;
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let pid = std::process::id();
    for attempt in 0..100 {
        let directory = root.join(format!("{mode}-{timestamp}-{pid}-{attempt}"));
        match fs::create_dir(&directory) {
            Ok(()) => return Ok(directory),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "не удалось выделить уникальный каталог журнала",
    ))
}

pub(crate) fn path_under_logs(path: &Path) -> io::Result<PathBuf> {
    let path_error = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "укажите путь журнала внутри каталога прогона в logs",
        )
    };
    let file = path.file_name().ok_or_else(path_error)?;
    let directory = path.parent().ok_or_else(path_error)?.canonicalize()?;
    if !directory
        .ancestors()
        .skip(1)
        .any(|parent| parent.file_name().is_some_and(|name| name == "logs"))
    {
        return Err(path_error());
    }
    Ok(directory.join(file))
}

pub(crate) struct RunLog {
    file: Mutex<Option<File>>,
    started: Instant,
}

impl RunLog {
    pub(crate) fn create(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new().write(true).create_new(true).open(path)?;
        Ok(Self {
            file: Mutex::new(Some(file)),
            started: Instant::now(),
        })
    }

    pub(crate) fn record(&self, event: impl Display) -> Result<(), String> {
        self.write(event, false)
    }

    pub(crate) fn finish(&self, event: impl Display) -> Result<(), String> {
        self.write(event, true)
    }

    fn write(&self, event: impl Display, last: bool) -> Result<(), String> {
        let mut file = self
            .file
            .lock()
            .map_err(|_| "ERR-IG-024: журнал недоступен")?;
        let writer = file.as_mut().ok_or("ERR-IG-024: журнал уже завершён")?;
        let utc_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let elapsed_ms = self.started.elapsed().as_millis();
        writeln!(writer, "utc_ms={utc_ms} elapsed_ms={elapsed_ms} {event}")
            .map_err(|error| format!("ERR-IG-024: не удалось записать журнал: {error}"))?;
        if last {
            file.take();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{create_run_directory, RunLog};
    use std::fs;
    use std::path::Path;

    #[test]
    fn successive_runs_keep_their_own_logs() {
        let root = create_run_directory(&std::env::temp_dir(), "eidolon-test").unwrap();
        let first = create_run_directory(&root, "stage1-login").unwrap();
        let second = create_run_directory(&root, "stage1-login").unwrap();
        assert_ne!(first, second);

        let first_log = first.join("debug.log");
        let second_log = second.join("debug.log");
        write_result(&first_log, "result=success");
        write_result(&second_log, "result=failed");
        assert!(RunLog::create(&first_log).is_err());
        assert!(fs::read_to_string(first_log)
            .unwrap()
            .contains("result=success"));
        assert!(fs::read_to_string(second_log)
            .unwrap()
            .contains("result=failed"));
        fs::remove_dir_all(root).unwrap();
    }

    fn write_result(path: &Path, result: &str) {
        let log = RunLog::create(path).unwrap();
        log.record("event=run_started").unwrap();
        log.finish(result).unwrap();
        assert!(log.record("event=late_event").is_err());
    }
}
