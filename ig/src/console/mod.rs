//! Вывод с журналированием и пересылка обоих потоков дочернего процесса.
use crate::run_log::RunLog;
use std::io::{self, Read, Write};
use std::process::{Command, Stdio};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::SyncSender,
    Arc,
};
use std::thread;

pub(crate) struct Control {
    pub stop: Arc<AtomicBool>,
    pub output: SyncSender<String>,
    pub character: Option<String>,
}

// Дочерний процесс уже показал причину и записал её в журнал попытки.
pub(crate) const REPORTED_EXIT: i32 = 42;
pub(crate) const REPORTED_FAILURE: &str = "Ошибка показана в окне запуска";

#[cfg(any(test, not(windows), feature = "standalone"))]
pub(crate) fn show_failure(log: &RunLog, error: &str) -> Result<(), String> {
    if error == REPORTED_FAILURE {
        return Ok(());
    }
    show(log, &format!("FAIL: {error}\n"))
}

pub(crate) fn show(log: &RunLog, text: &str) -> Result<(), String> {
    log.record(format_args!("event=visible text={text:?}"))?;
    write_console(text)
}

pub(crate) fn write_console(text: &str) -> Result<(), String> {
    let mut output = io::stdout().lock();
    output
        .write_all(text.as_bytes())
        .and_then(|()| output.flush())
        .map_err(|error| error.to_string())
}

#[cfg(any(test, not(windows), feature = "standalone"))]
pub(crate) fn run_child(command: &mut Command, log: &RunLog) -> Result<(), String> {
    run_controlled(command, log, None)
}

pub(crate) fn run_controlled(
    command: &mut Command,
    log: &RunLog,
    control: Option<&Control>,
) -> Result<(), String> {
    if control.is_some() {
        command.stdin(Stdio::piped());
    }
    log.record("event=child_launch_requested")?;
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("Не удалось запустить проверку: {error}"))?;
    let stdout = child.stdout.take().ok_or("Нет потока вывода проверки")?;
    let stderr = child.stderr.take().ok_or("Нет потока ошибок проверки")?;
    let start_record = log.record(format_args!("event=child_started pid={}", child.id()));
    let (status, stdout, stderr) = thread::scope(|scope| {
        let stdout = scope.spawn(|| relay(stdout, log, "stdout", control));
        let stderr = scope.spawn(|| relay(stderr, log, "stderr", control));
        let status = wait_child(&mut child, control).map_err(|error| error.to_string());
        (status, stdout.join(), stderr.join())
    });
    let status = status?;
    log.record(format_args!("event=child_exited status={status}"))?;
    start_record?;
    stdout.map_err(|_| "Чтение вывода прервано")??;
    stderr.map_err(|_| "Чтение ошибок прервано")??;
    if status.code() == Some(REPORTED_EXIT) {
        return Err(REPORTED_FAILURE.into());
    }
    if !status.success() {
        return Err(format!("Процесс проверки завершился с ошибкой ({status})."));
    }
    Ok(())
}

fn wait_child(
    child: &mut std::process::Child,
    control: Option<&Control>,
) -> io::Result<std::process::ExitStatus> {
    let Some(control) = control else {
        return child.wait();
    };
    let mut input = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("Нет канала команд сценария"))?;
    if let Some(name) = &control.character {
        if let Err(error) = writeln!(input, "{name}") {
            drop(input);
            child.wait()?;
            return Err(error);
        }
    }
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if control.stop.load(Ordering::Acquire) {
            // Один и тот же сигнал завершает одиночный прогон и всю серию.
            let _ = input.write_all(b"\n");
            drop(input);
            return child.wait();
        }
        thread::sleep(std::time::Duration::from_millis(50));
    }
}

fn relay(
    mut input: impl Read,
    log: &RunLog,
    stream: &str,
    control: Option<&Control>,
) -> Result<(), String> {
    let mut bytes = [0; 4096];
    let mut pending = Vec::new();
    loop {
        let count = input.read(&mut bytes).map_err(|error| error.to_string())?;
        pending.extend(&bytes[..count]);
        let limit = match std::str::from_utf8(&pending) {
            Err(error) if count != 0 && error.error_len().is_none() => error.valid_up_to(),
            _ => pending.len(),
        };
        if limit != 0 {
            let text = String::from_utf8_lossy(&pending[..limit]);
            log.record(format_args!(
                "event=child_output stream={stream} text={text:?}"
            ))?;
            if let Some(control) = control {
                let _ = control.output.try_send(text.into_owned());
            } else {
                write_console(&text)?;
            }
            pending.drain(..limit);
        }
        if count == 0 {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run_log::create_run_directory;
    use std::fs;

    #[test]
    fn gui_sends_the_name_and_stop_as_separate_messages() {
        const CHILD: &str = "EIDOLON_TEST_GUI_INPUT";
        if std::env::var_os(CHILD).is_some() {
            let input = io::stdin();
            let mut line = String::new();
            input.read_line(&mut line).unwrap();
            assert_eq!(line.trim(), "Герой");
            write_console("Имя принято\n").unwrap();
            line.clear();
            assert_eq!(input.read_line(&mut line).unwrap(), 1);
            assert_eq!(line, "\n");
            eprintln!("Остановка подтверждена");
            return;
        }

        let root = create_run_directory(&std::env::temp_dir(), "gui").unwrap();
        let log = RunLog::create(&root.join("debug.log")).unwrap();
        let (output, lines) = std::sync::mpsc::sync_channel(16);
        let control = Control {
            stop: Arc::new(AtomicBool::new(false)),
            output,
            character: Some("Герой".into()),
        };
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.env(CHILD, "1").args([
            "--exact",
            "console::tests::gui_sends_the_name_and_stop_as_separate_messages",
            "--nocapture",
        ]);
        thread::scope(|scope| {
            let worker = scope.spawn(|| run_controlled(&mut command, &log, Some(&control)));
            let mut received = String::new();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !received.contains("Имя принято") {
                let Ok(line) = lines
                    .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
                else {
                    break;
                };
                received.push_str(&line);
            }
            control.stop.store(true, Ordering::Release);
            worker.join().unwrap().unwrap();
            assert!(received.contains("Имя принято"));
        });
        let transcript = fs::read_to_string(root.join("debug.log")).unwrap();
        assert!(transcript.contains("Остановка подтверждена"));
        assert!(!transcript.contains("Герой"));
        drop(log);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reported_failure_is_not_printed_again() {
        let root = create_run_directory(&std::env::temp_dir(), "console").unwrap();
        let path = root.join("debug.log");
        let log = RunLog::create(&path).unwrap();
        show_failure(&log, REPORTED_FAILURE).unwrap();
        show_failure(&log, "ERR-IG-022").unwrap();
        drop(log);
        let text = fs::read_to_string(path).unwrap();
        assert_eq!(text.matches("FAIL:").count(), 1);
        assert!(text.contains("ERR-IG-022"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn failed_spawn_records_request_without_reporting_a_started_process() {
        let root = create_run_directory(&std::env::temp_dir(), "console").unwrap();
        let path = root.join("debug.log");
        let log = RunLog::create(&path).unwrap();
        let result = run_child(&mut Command::new(root.join("missing.exe")), &log);
        drop(log);

        assert!(result.is_err());
        let contents = fs::read_to_string(path).unwrap();
        assert!(contents.contains("event=child_launch_requested"));
        assert!(!contents.contains("event=child_started"));
        fs::remove_dir_all(root).unwrap();
    }
}
