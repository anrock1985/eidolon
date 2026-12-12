use crate::run_log::{self, RunLog};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Instant;

const STARTING: &str = "Eidolon: запуск меню…\n";
const MENU: &str = "\nEidolon\n1. Verify release files\n2. Run offline scenarios\n\
                    3. Launch game and log in (LS x10)\n4. Save or update account (LS x10)\n\
                    5. Launch game and log in (Ghostline default mode)\n\
                    6. Launch client without login\n\
                    7. Visit three targets and send a chat message\n\
                    8. Launch game and capture events while playing manually\n\
                    0. Exit\nSelect a scenario and press Enter: ";

pub(crate) enum LoginMode {
    Approach,
    AgentDefault,
    WithoutLogin,
    RouteAndChat,
    Capture,
}
const FIXTURES: &[&str] = &[
    "existing",
    "create",
    "adapter",
    "wire-existing",
    "wire-create",
];

pub(crate) fn start(entry: Instant) -> Result<(), String> {
    write_console(STARTING)?;
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    let release = executable.parent().ok_or("Не найден каталог релиза")?;
    let directory = run_log::create_run_directory(&release.join("logs"), "menu")
        .map_err(|error| format!("Не удалось создать каталог меню: {error}"))?;
    let log = RunLog::create(&directory.join("bootstrap.log"))
        .map_err(|error| format!("Не удалось открыть журнал запуска: {error}"))?;
    log.record(format_args!(
        "event=bootstrap_ready elapsed_from_entry_ms={}",
        entry.elapsed().as_millis()
    ))?;
    log.record(format_args!("event=visible text={STARTING:?}"))?;
    show(&log, &format!("Журналы: {}\n", directory.display()))?;
    let mut command = Command::new(&executable);
    command
        .current_dir(release)
        .arg("release-menu")
        .arg(directory);
    let result = run_child(&mut command, &log);
    match &result {
        Ok(()) => log.finish("event=bootstrap_finished result=success")?,
        Err(error) => log.finish(format_args!(
            "event=bootstrap_finished result=failed error={error:?}"
        ))?,
    }
    result
}

pub(crate) fn run(directory: &Path) -> Result<(), String> {
    let transcript = run_log::path_under_logs(&directory.join("transcript.log"))
        .map_err(|error| format!("Не удалось найти каталог журнала: {error}"))?;
    let log = RunLog::create(&transcript)
        .map_err(|error| format!("Не удалось открыть журнал меню: {error}"))?;
    let result = menu(&log);
    match &result {
        Ok(()) => log.finish("event=menu_finished result=success")?,
        Err(error) => log.finish(format_args!(
            "event=menu_finished result=failed error={error:?}"
        ))?,
    }
    result
}

fn menu(log: &RunLog) -> Result<(), String> {
    let release = std::env::current_dir().map_err(|error| error.to_string())?;
    let mut selection = String::new();
    loop {
        show(log, MENU)?;
        selection.clear();
        if io::stdin()
            .read_line(&mut selection)
            .map_err(|error| error.to_string())?
            == 0
        {
            log.record("event=menu_selection action=input_closed")?;
            return Ok(());
        }

        let choice = selection.trim();
        let action = action_for(choice);
        log.record(format_args!("event=menu_selection action={action}"))?;
        let result = match action {
            "exit" => return Ok(()),
            "verify" => verify_release(&release, log),
            "offline" => launch_replay(log),
            "login" => launch_login(&release, log, LoginMode::Approach),
            "account" => configure_account(log),
            "login_agent_default" => launch_login(&release, log, LoginMode::AgentDefault),
            "launch_without_login" => launch_login(&release, log, LoginMode::WithoutLogin),
            "route_and_chat" => launch_login(&release, log, LoginMode::RouteAndChat),
            "capture" => launch_login(&release, log, LoginMode::Capture),
            _ => {
                show(log, "Выберите пункт от 0 до 8.\n")?;
                continue;
            }
        };
        match result {
            Ok(()) => log.record(format_args!(
                "event=scenario_finished action={action} result=success"
            ))?,
            Err(error) => {
                log.record(format_args!(
                    "event=scenario_finished action={action} result=failed"
                ))?;
                show(log, &format!("FAIL: {error}\n"))?;
            }
        }
    }
}

fn action_for(choice: &str) -> &'static str {
    match choice {
        "0" => "exit",
        "1" => "verify",
        "2" => "offline",
        "3" => "login",
        "4" => "account",
        "5" => "login_agent_default",
        "6" => "launch_without_login",
        "7" => "route_and_chat",
        "8" => "capture",
        _ => "invalid",
    }
}

pub(crate) fn show(log: &RunLog, text: &str) -> Result<(), String> {
    log.record(format_args!("event=visible text={text:?}"))?;
    write_console(text)
}

fn write_console(text: &str) -> Result<(), String> {
    let mut output = io::stdout().lock();
    output
        .write_all(text.as_bytes())
        .and_then(|()| output.flush())
        .map_err(|error| error.to_string())
}

fn windows_tool(name: &str) -> Result<PathBuf, String> {
    let root = std::env::var_os("SystemRoot").ok_or("Не найден каталог Windows (SystemRoot)")?;
    Ok(PathBuf::from(root).join("System32").join(name))
}

fn launch_replay(log: &RunLog) -> Result<(), String> {
    let mut command = Command::new(std::env::current_exe().map_err(|error| error.to_string())?);
    command.arg("release-offline");
    run_child(&mut command, log)
}

#[cfg(windows)]
fn launch_login(release: &Path, log: &RunLog, mode: LoginMode) -> Result<(), String> {
    crate::release_login::start(release, log, mode)
}

#[cfg(not(windows))]
fn launch_login(_: &Path, _: &RunLog, _: LoginMode) -> Result<(), String> {
    Err("Запуск клиента через Ghostline доступен только на Windows".into())
}

#[cfg(windows)]
fn configure_account(log: &RunLog) -> Result<(), String> {
    crate::release_login::configure_account(log)
}

#[cfg(not(windows))]
fn configure_account(_: &RunLog) -> Result<(), String> {
    Err("Хранилище учётных данных доступно только на Windows".into())
}

pub(crate) fn replay_release() -> Result<(), String> {
    let directory = run_log::create_run_directory(Path::new("logs"), "stage1-replay")
        .map_err(|error| format!("Не удалось создать каталог офлайн-прогона: {error}"))?;
    let log = RunLog::create(&directory.join("launcher.log"))
        .map_err(|error| format!("Не удалось открыть журнал офлайн-прогона: {error}"))?;
    show(&log, &format!("Журналы: {}\n", directory.display()))?;

    let mut failed = 0;
    for &fixture in FIXTURES {
        let scenario = directory.join(fixture);
        fs::create_dir(&scenario).map_err(|error| error.to_string())?;
        let source = format!("stage1-{fixture}.csv");
        show(&log, &format!("Проверка: {fixture}\n"))?;
        match crate::stage1::replay(Path::new(&source), &scenario.join("debug.log")) {
            Ok(()) => show(&log, &format!("PASS: {fixture}\n"))?,
            Err(error) => {
                failed += 1;
                let detail = match error {
                    crate::stage1::RunError::Recorded => "см. debug.log".to_owned(),
                    crate::stage1::RunError::Log(error) => {
                        format!("ошибка записи журнала: {error}")
                    }
                };
                show(&log, &format!("FAIL: {fixture}: {detail}\n"))?;
            }
        }
    }
    if failed != 0 {
        log.finish(format_args!("result=failed failed_scenarios={failed}"))?;
        return Err(format!(
            "Не прошли офлайн-сценарии: {failed} из {}",
            FIXTURES.len()
        ));
    }
    show(&log, "PASS: all five offline scenarios completed.\n")?;
    log.finish("result=success")
}

pub(crate) fn run_child(command: &mut Command, log: &RunLog) -> Result<(), String> {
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
        let stdout = scope.spawn(|| relay(stdout, log, "stdout"));
        let stderr = scope.spawn(|| relay(stderr, log, "stderr"));
        let status = child.wait().map_err(|error| error.to_string());
        (status, stdout.join(), stderr.join())
    });
    let status = status?;
    log.record(format_args!("event=child_exited status={status}"))?;
    start_record?;
    stdout.map_err(|_| "Чтение вывода прервано")??;
    stderr.map_err(|_| "Чтение ошибок прервано")??;
    if !status.success() {
        return Err(format!("Процесс проверки завершился с ошибкой ({status})."));
    }
    Ok(())
}

fn relay(mut input: impl Read, log: &RunLog, stream: &str) -> Result<(), String> {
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
            write_console(&text)?;
            pending.drain(..limit);
        }
        if count == 0 {
            return Ok(());
        }
    }
}

fn verify_release(directory: &Path, menu_log: &RunLog) -> Result<(), String> {
    let run = run_log::create_run_directory(&directory.join("logs"), "verify-release")
        .map_err(|error| format!("Не удалось создать каталог проверки: {error}"))?;
    let path = run.join("verify.log");
    let log = RunLog::create(&path)
        .map_err(|error| format!("Не удалось создать журнал проверки: {error}"))?;
    show(menu_log, &format!("Журнал проверки: {}\n", path.display()))?;
    let result = verify(directory, sha256, |message| {
        log.record(format_args!("event=visible text={message:?}"))?;
        show(menu_log, message)
    });
    match &result {
        Ok(()) => log.finish("result=success")?,
        Err(error) => log.finish(format_args!("result=failed error={error:?}"))?,
    }
    result
}

fn verify(
    directory: &Path,
    hash: impl Fn(&Path) -> Result<String, String>,
    mut report: impl FnMut(&str) -> Result<(), String>,
) -> Result<(), String> {
    let metadata = fs::read_to_string(directory.join("BUILD-INFO.txt"))
        .map_err(|error| format!("Не удалось прочитать BUILD-INFO.txt: {error}"))?;
    let expected = metadata
        .lines()
        .find_map(|line| line.strip_prefix("manifest_sha256="))
        .filter(|value| is_sha256(value))
        .ok_or("В BUILD-INFO.txt нет корректной контрольной суммы манифеста")?;
    let manifest = directory.join("SHA256SUMS.txt");
    if !hash(&manifest)?.eq_ignore_ascii_case(expected) {
        return Err("Контрольная сумма SHA256SUMS.txt не совпадает с BUILD-INFO.txt".into());
    }
    let manifest = fs::read_to_string(manifest)
        .map_err(|error| format!("Не удалось прочитать SHA256SUMS.txt: {error}"))?;
    let mut checked = std::collections::HashSet::new();
    for line in manifest.lines() {
        let (digest, name) = line
            .split_once("  ")
            .ok_or("Некорректная строка SHA256SUMS.txt")?;
        if !is_sha256(digest)
            || !name.starts_with(|c: char| c.is_ascii_alphanumeric())
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
            || !checked.insert(name.to_ascii_lowercase())
        {
            return Err("Некорректная или повторная строка SHA256SUMS.txt".into());
        }
        let path = directory.join(name);
        if !path.is_file() {
            return Err(format!("Отсутствует файл: {name}"));
        }
        if !hash(&path)?.eq_ignore_ascii_case(digest) {
            return Err(format!("Контрольная сумма не совпадает: {name}"));
        }
        report(&format!("OK: {name}\n"))?;
    }
    if checked.is_empty() {
        return Err("Манифест не содержит файлов".into());
    }
    report(&format!("PASS: проверено файлов: {}.\n", checked.len()))
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(crate) fn sha256(path: &Path) -> Result<String, String> {
    let output = Command::new(windows_tool("certutil.exe")?)
        .arg("-hashfile")
        .arg(path)
        .arg("SHA256")
        .output()
        .map_err(|error| format!("Не удалось запустить системную проверку SHA-256: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "Не удалось вычислить SHA-256 для {} ({})",
            path.display(),
            output.status
        ));
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find_map(|line| {
            let digest: String = line
                .chars()
                .filter(|char| !char.is_ascii_whitespace())
                .collect();
            is_sha256(&digest).then_some(digest)
        })
        .ok_or_else(|| {
            format!(
                "Системная проверка не вернула SHA-256 для {}",
                path.display()
            )
        })
}

#[cfg(test)]
mod tests {
    use super::action_for;

    #[test]
    fn menu_selects_recording_for_item_eight() {
        assert_eq!(action_for("7"), "route_and_chat");
        assert_eq!(action_for("8"), "capture");
        assert_eq!(action_for("9"), "invalid");
        assert_eq!(action_for(""), "invalid");
    }
}
