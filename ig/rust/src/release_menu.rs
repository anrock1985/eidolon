use crate::console::{run_child, show, write_console};
#[cfg(not(feature = "standalone"))]
use crate::release_login::{self, LoginMode};
use crate::run_log::{self, RunLog};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::Instant;

#[cfg(not(feature = "standalone"))]
mod acceptance_summary;
mod plan_scenarios;

const STARTING: &str = "Eidolon: запуск меню…\n";
#[cfg(feature = "standalone")]
const MENU: &str = "\nEidolon\n1. Verify release files\n2. Run offline scenarios\n\
                    3. Plan scenarios\n9. Offline logs\n0. Exit\nSelect a scenario and press Enter: ";
#[cfg(not(feature = "standalone"))]
const MENU: &str = "\nEidolon\n1. Verify release files\n2. Run offline scenarios\n\
                    3. Launch game and log in (LS x10)\n4. Save or update account (LS x10)\n\
                    5. Launch game and log in (default IG mode)\n\
                    6. Launch client without login\n\
                    7. Visit three targets and send a chat message\n\
                    8. Launch game and capture events while playing manually\n\
                    9. Offline logs\n10. Visit reachable NPCs and players in town\n\
                    11. Prepare or connect geodata\n\
                    12. Visit town with legacy door frames (control)\n\
                    99. Repeat scenario 10 (1 run + 100 repeats, Enter to stop)\n";

const FIXTURES: &[(&str, &[u8])] = &[
    (
        "existing",
        include_bytes!("../../fixtures/stage1-existing.csv"),
    ),
    ("create", include_bytes!("../../fixtures/stage1-create.csv")),
    (
        "adapter",
        include_bytes!("../../fixtures/stage1-adapter.csv"),
    ),
    (
        "wire-existing",
        include_bytes!("../../fixtures/stage1-wire-existing.csv"),
    ),
    (
        "wire-create",
        include_bytes!("../../fixtures/stage1-wire-create.csv"),
    ),
];

pub(crate) fn start(entry: Instant) -> Result<(), String> {
    let executable = std::env::current_exe()
        .map_err(|error| format!("ERR-IG-024: не найден путь запуска: {error}"))?;
    let release = executable
        .parent()
        .ok_or("ERR-IG-024: нет каталога релиза")?;
    bootstrap(release, entry, |directory, log| {
        show(log, STARTING)?;
        show(log, &format!("Журналы: {}\n", directory.display()))?;
        let mut command = Command::new(&executable);
        command
            .current_dir(release)
            .arg("release-menu")
            .arg(directory);
        run_child(&mut command, log)
    })
}

fn fallback_logs() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|root| root.is_absolute())
        .map(|root| root.join("Eidolon").join("logs"))
}

fn open_attempt(
    primary: &Path,
    fallback: Option<&Path>,
    mode: &str,
    name: &str,
) -> Result<(PathBuf, RunLog), String> {
    let open = |root: &Path| -> io::Result<_> {
        let directory = run_log::create_run_directory(root, mode)?;
        let log = RunLog::create(&directory.join(name))?;
        Ok((directory, log))
    };
    open(primary).or_else(|error| {
        let message = format!("ERR-IG-024: журнал {mode} недоступен: {error}");
        let Some(root) = fallback else {
            return Err(message);
        };
        let (directory, log) = open(root)
            .map_err(|other| format!("{message}. Резервный журнал недоступен: {other}"))?;
        log.record(format_args!(
            "event=log_fallback code=ERR-IG-024 kind={:?}",
            error.kind()
        ))?;
        Ok((directory, log))
    })
}

fn bootstrap(
    release: &Path,
    entry: Instant,
    start_menu: impl FnOnce(&Path, &RunLog) -> Result<(), String>,
) -> Result<(), String> {
    let (directory, log) = open_attempt(
        &release.join("logs"),
        fallback_logs().as_deref(),
        "menu",
        "bootstrap.log",
    )?;
    let id = directory.file_name().unwrap().to_string_lossy();
    log.record(format_args!(
        "event=bootstrap_ready run={id} version={} elapsed_from_entry_ms={}",
        env!("CARGO_PKG_VERSION"),
        entry.elapsed().as_millis()
    ))?;
    let result = start_menu(&directory, &log);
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
    let id = directory
        .file_name()
        .ok_or("ERR-IG-024: нет идентификатора меню")?
        .to_string_lossy();
    log.record(format_args!(
        "event=menu_started run={id} version={}",
        env!("CARGO_PKG_VERSION")
    ))?;
    let result = menu(&log, &id);
    match &result {
        Ok(()) => log.finish("event=menu_finished result=success")?,
        Err(error) => log.finish(format_args!(
            "event=menu_finished result=failed error={error:?}"
        ))?,
    }
    result
}

fn menu(log: &RunLog, launch_id: &str) -> Result<(), String> {
    let release = std::env::current_dir().map_err(|error| error.to_string())?;
    #[cfg(feature = "standalone")]
    let prompt = MENU;
    #[cfg(not(feature = "standalone"))]
    let prompt = &format!(
        "{MENU}{}\n0. Exit\nSelect a scenario and press Enter: ",
        plan_scenarios::catalog()
    );
    let mut selection = String::new();
    loop {
        show(log, prompt)?;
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
        #[cfg(not(feature = "standalone"))]
        if let Some(item) = plan_scenarios::find(choice) {
            log.record("event=menu_selection action=stage1")?;
            if let Err(error) = plan_scenarios::execute(&release, log, launch_id, item) {
                log.record(format_args!("event=plan_menu_failed error={error:?}"))?;
                show(log, &format!("FAIL: {error}\n"))?;
            }
            continue;
        }
        let action = action_for(choice);
        log.record(format_args!("event=menu_selection action={action}"))?;
        #[cfg(feature = "standalone")]
        if action == "plans" {
            if let Err(error) = plan_scenarios::select(&release, log, launch_id, io::stdin().lock())
            {
                log.record(format_args!("event=plan_menu_failed error={error:?}"))?;
                show(log, &format!("FAIL: {error}\n"))?;
            }
            continue;
        }
        let result = match action {
            "exit" => return Ok(()),
            "verify" => verify_release(&release, log, launch_id),
            "offline" => launch_replay(log, launch_id),
            "offline_logs" => show_log_directories(&release, log),
            #[cfg(not(feature = "standalone"))]
            "login" => release_login::start(&release, log, LoginMode::Approach),
            #[cfg(not(feature = "standalone"))]
            "account" => release_login::configure_account(log),
            #[cfg(not(feature = "standalone"))]
            "login_agent_default" => release_login::start(&release, log, LoginMode::AgentDefault),
            #[cfg(not(feature = "standalone"))]
            "launch_without_login" => release_login::start(&release, log, LoginMode::WithoutLogin),
            #[cfg(not(feature = "standalone"))]
            "route_and_chat" => release_login::start(&release, log, LoginMode::RouteAndChat),
            #[cfg(not(feature = "standalone"))]
            "city_tour" => release_login::start(&release, log, LoginMode::CityTour),
            #[cfg(not(feature = "standalone"))]
            "city_tour_legacy" => release_login::start(&release, log, LoginMode::CityTourLegacy),
            #[cfg(not(feature = "standalone"))]
            "city_series" => release_login::start(&release, log, LoginMode::CitySeries),
            #[cfg(not(feature = "standalone"))]
            "geodata" => crate::geodata::menu(&release, log),
            #[cfg(not(feature = "standalone"))]
            "capture" => release_login::start(&release, log, LoginMode::Capture),
            _ => {
                show(log, "Выберите один из показанных пунктов меню.\n")?;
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
        #[cfg(feature = "standalone")]
        "3" => "plans",
        #[cfg(not(feature = "standalone"))]
        "3" => "login",
        #[cfg(not(feature = "standalone"))]
        "4" => "account",
        #[cfg(not(feature = "standalone"))]
        "5" => "login_agent_default",
        #[cfg(not(feature = "standalone"))]
        "6" => "launch_without_login",
        #[cfg(not(feature = "standalone"))]
        "7" => "route_and_chat",
        #[cfg(not(feature = "standalone"))]
        "8" => "capture",
        "9" => "offline_logs",
        #[cfg(not(feature = "standalone"))]
        "10" => "city_tour",
        #[cfg(not(feature = "standalone"))]
        "11" => "geodata",
        #[cfg(not(feature = "standalone"))]
        "12" => "city_tour_legacy",
        #[cfg(not(feature = "standalone"))]
        "99" => "city_series",
        _ => "invalid",
    }
}

fn launch_replay(log: &RunLog, launch_id: &str) -> Result<(), String> {
    let mut command = Command::new(std::env::current_exe().map_err(|error| error.to_string())?);
    command
        .arg("release-offline")
        .env("EIDOLON_MENU_ID", launch_id);
    run_child(&mut command, log)
}

pub(crate) fn replay_release() -> Result<(), String> {
    let root = std::env::current_dir().map_err(|error| error.to_string())?;
    let (sender, receiver) = std::sync::mpsc::channel();
    // Ввод принадлежит только дочернему процессу повтора до его завершения.
    thread::spawn(move || {
        let mut line = String::new();
        if let Ok(1..) = io::stdin().read_line(&mut line) {
            let _ = sender.send(());
        }
    });
    offline_attempt(&root, || receiver.try_recv().is_ok()).map(|_| ())
}

fn offline_attempt(root: &Path, mut cancelled: impl FnMut() -> bool) -> Result<PathBuf, String> {
    let (directory, log) = open_attempt(
        &root.join("logs"),
        fallback_logs().as_deref(),
        "stage1-replay",
        "launcher.log",
    )?;
    let launch_id = std::env::var("EIDOLON_MENU_ID")
        .ok()
        .filter(|id| {
            id.starts_with("menu-")
                && id.len() <= 80
                && id[5..]
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || byte == b'-')
        })
        .unwrap_or_else(|| "standalone".into());
    let id = directory.file_name().unwrap().to_string_lossy();
    log.record(format_args!(
        "run={id} mode=offline launch_id={launch_id} version={}",
        env!("CARGO_PKG_VERSION")
    ))?;
    let result = (|| {
        show(&log, &format!("Журналы: {}\n", directory.display()))?;
        show(&log, "Для остановки между проверками нажмите Enter.\n")?;
        run_recordings(root, &directory, &log, &mut cancelled)
    })();
    let status = match &result {
        Ok(true) => "success",
        Ok(false) => "cancelled",
        Err(_) => "failed",
    };
    if let Err(error) = &result {
        log.record(format_args!("complete=false error={error:?}"))?;
    }
    log.finish(format_args!("result={status}"))?;
    if !result? {
        return Err("Проверка остановлена. Сохранены журналы выполненных проверок.".into());
    }
    write_console("PASS: all five offline scenarios completed.\n")?;
    Ok(directory)
}

fn run_recordings(
    root: &Path,
    directory: &Path,
    log: &RunLog,
    cancelled: &mut impl FnMut() -> bool,
) -> Result<bool, String> {
    let mut failed = 0;
    for (index, &(name, expected)) in FIXTURES.iter().enumerate() {
        if cancelled() {
            log.record(format_args!(
                "not_run_from={name} remaining={}",
                FIXTURES.len() - index
            ))?;
            return Ok(false);
        }
        show(log, &format!("Проверка: {name}\n"))?;
        let source = root.join(format!("stage1-{name}.csv"));
        let folder = directory.join(name);
        let output =
            fs::create_dir(&folder).and_then(|_| fs::File::create_new(folder.join("debug.log")));
        let result = match output {
            Err(_) => "ERR-IG-024",
            Ok(mut file) if !matches_fixture(&source, expected) => {
                if writeln!(file, "result=failed code=ERR-IG-021").is_ok() {
                    "ERR-IG-021"
                } else {
                    "ERR-IG-024"
                }
            }
            Ok(file) => match crate::stage1::replay_to(Ok(expected), io::BufWriter::new(file)) {
                Ok(()) => "success",
                Err(crate::stage1::RunError::Recorded) => "failed",
                Err(crate::stage1::RunError::Log(_)) => "ERR-IG-024",
            },
        };
        log.record(format_args!("scenario={name} outcome={result}"))?;
        if result == "success" {
            show(log, &format!("PASS: {name}\n"))?;
        } else {
            failed += 1;
            show(log, &format!("FAIL: {name} {result}\n"))?;
        }
    }
    if failed > 0 {
        log.record(format_args!("failed_scenarios={failed}"))?;
        return Err(format!(
            "Не прошли офлайн-сценарии: {failed} из {}",
            FIXTURES.len()
        ));
    }
    Ok(true)
}

fn matches_fixture(path: &Path, expected: &[u8]) -> bool {
    let mut buffer = Vec::with_capacity(expected.len() + 1);
    fs::File::open(path)
        .and_then(|file| {
            file.take(expected.len() as u64 + 1)
                .read_to_end(&mut buffer)
        })
        .is_ok()
        && buffer == expected
}

fn log_directories(root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if (name.starts_with("stage1-replay-") && path.join("launcher.log").is_file())
            || (name.starts_with("plan-") && path.join("debug.log").is_file())
        {
            paths.push(path);
        }
    }
    Ok(paths)
}

fn history(primary: &Path, fallback: Option<&Path>, log: &RunLog) -> Result<Vec<PathBuf>, String> {
    let mut paths = Vec::new();
    let mut readable = false;
    for root in std::iter::once(primary).chain(fallback) {
        match log_directories(root) {
            Ok(entries) => {
                readable = true;
                paths.extend(entries);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => log.record(format_args!(
                "event=history_unavailable code=ERR-IG-024 kind={:?}",
                error.kind()
            ))?,
        }
    }
    if !readable {
        return Err("ERR-IG-024: каталоги журналов недоступны".into());
    }
    // У plan-<номер> и stage1-replay время стоит после второго дефиса.
    paths.sort_by_cached_key(|path| {
        let timestamp = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.split('-').nth(2))
            .and_then(|value| value.parse::<u128>().ok())
            .unwrap_or_default();
        std::cmp::Reverse(timestamp)
    });
    paths.dedup();
    Ok(paths)
}

fn show_log_directories(root: &Path, log: &RunLog) -> Result<(), String> {
    let paths = history(&root.join("logs"), fallback_logs().as_deref(), log)?;
    let Some(latest) = paths.first() else {
        return show(log, "Нет журналов офлайн-проверок.\n");
    };
    for path in &paths {
        show(log, &format!("{}\n", path.display()))?;
    }
    #[cfg(windows)]
    {
        let windows = std::env::var_os("SystemRoot").ok_or("Не найден каталог Windows")?;
        Command::new(PathBuf::from(windows).join("explorer.exe"))
            .arg(latest)
            .spawn()
            .map_err(|error| format!("ERR-IG-024: не удалось открыть папку: {error}"))?;
    }
    show(log, &format!("Последний прогон: {}\n", latest.display()))
}

fn verify_release(directory: &Path, menu_log: &RunLog, launch_id: &str) -> Result<(), String> {
    let (run, log) = open_attempt(
        &directory.join("logs"),
        fallback_logs().as_deref(),
        "verify-release",
        "verify.log",
    )?;
    let path = run.join("verify.log");
    log.record(format_args!(
        "event=verify_started launch_id={launch_id} version={}",
        env!("CARGO_PKG_VERSION")
    ))?;
    let result = (|| {
        show(menu_log, &format!("Журнал проверки: {}\n", path.display()))?;
        crate::integrity::verify_release(directory, |message| {
            log.record(format_args!("event=visible text={message:?}"))?;
            show(menu_log, message)
        })
    })();
    match &result {
        Ok(()) => log.finish("result=success")?,
        Err(error) => log.finish(format_args!("result=failed error={error:?}"))?,
    }
    result
}

#[cfg(test)]
mod tests {
    use super::action_for;

    #[test]
    fn unavailable_log_directory_uses_separate_fallback() {
        let root =
            super::run_log::create_run_directory(&std::env::temp_dir(), "menu-test").unwrap();
        let blocked = root.join("blocked");
        std::fs::write(&blocked, "untouched").unwrap();
        let fallback = root.join("profile/logs");
        let (directory, log) =
            super::open_attempt(&blocked, Some(&fallback), "menu", "bootstrap.log").unwrap();
        assert!(directory.starts_with(&fallback));
        drop(log);
        let text = std::fs::read_to_string(directory.join("bootstrap.log")).unwrap();
        assert!(text.contains("event=log_fallback"));
        assert!(super::open_attempt(&blocked, Some(&blocked), "menu", "bootstrap.log").is_err());
        assert_eq!(std::fs::read_to_string(blocked).unwrap(), "untouched");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn history_combines_both_roots_and_survives_an_unavailable_primary() {
        let root = super::run_log::create_run_directory(&std::env::temp_dir(), "history").unwrap();
        let primary = root.join("logs");
        let fallback = root.join("backup/logs");
        let log = super::RunLog::create(&root.join("test.log")).unwrap();
        let older = primary.join("stage1-replay-111");
        let newer = fallback.join("stage1-replay-222");
        for run in [&older, &newer] {
            std::fs::create_dir_all(run).unwrap();
            std::fs::write(run.join("launcher.log"), "test").unwrap();
        }
        let latest = primary.join("plan-302-1000-1-0");
        std::fs::create_dir(&latest).unwrap();
        std::fs::write(latest.join("debug.log"), "test").unwrap();
        let both = super::history(&primary, Some(&fallback), &log).unwrap();
        assert_eq!(both, [latest, newer.clone(), older]);
        let blocked = root.join("test.log");
        let remaining = super::history(&blocked, Some(&fallback), &log).unwrap();
        assert_eq!(remaining, [newer]);
        assert!(super::history(&blocked, None, &log).is_err());
        drop(log);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn early_failure_is_recorded_before_menu_starts() {
        let root =
            super::run_log::create_run_directory(&std::env::temp_dir(), "menu-test").unwrap();
        let result = super::bootstrap(&root, super::Instant::now(), |directory, _| {
            let text = std::fs::read_to_string(directory.join("bootstrap.log")).unwrap();
            assert!(text.contains("event=bootstrap_ready run=menu-"));
            assert!(text.contains(env!("CARGO_PKG_VERSION")));
            Err("console unavailable".into())
        });
        assert_eq!(result.unwrap_err(), "console unavailable");
        let run = std::fs::read_dir(root.join("logs"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let text = std::fs::read_to_string(run.join("bootstrap.log")).unwrap();
        assert!(text.contains("event=bootstrap_finished result=failed"));
        assert!(text.contains("console unavailable"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn offline_attempts_are_independent_and_reject_modified_data() {
        let root =
            super::run_log::create_run_directory(&std::env::temp_dir(), "offline-test").unwrap();
        for &(name, bytes) in super::FIXTURES {
            std::fs::write(root.join(format!("stage1-{name}.csv")), bytes).unwrap();
        }
        let first = super::offline_attempt(&root, || false).unwrap();
        assert!(!first.join("report.txt").exists());
        for &(name, _) in super::FIXTURES {
            let trace = std::fs::read_to_string(first.join(name).join("debug.log")).unwrap();
            assert!(trace.contains("result=success stage=Complete"));
        }
        let original = std::fs::read_to_string(first.join("launcher.log")).unwrap();
        assert!(original.ends_with("result=success\n"));

        std::fs::write(root.join("stage1-create.csv"), "sensitive-marker").unwrap();
        assert!(super::offline_attempt(&root, || false).is_err());
        let mut steps = 0;
        let cancelled = super::offline_attempt(&root, || {
            steps += 1;
            steps > 1
        });
        assert!(cancelled.is_err());

        let log_directories = super::log_directories(&root.join("logs")).unwrap();
        assert_eq!(log_directories.len(), 3);
        let text = log_directories
            .iter()
            .map(|path| std::fs::read_to_string(path.join("launcher.log")).unwrap())
            .collect::<String>();
        assert!(text.contains("result=cancelled"));
        assert!(text.contains("not_run_from=create remaining=4"));
        assert!(text.contains("result=failed"));
        assert!(text.contains("ERR-IG-021"));
        assert!(!text.contains("sensitive-marker"));
        assert_eq!(
            std::fs::read_to_string(first.join("launcher.log")).unwrap(),
            original
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(feature = "standalone")]
    #[test]
    fn standalone_offers_only_local_checks() {
        assert_eq!(action_for("3"), "plans");
        assert!(super::MENU.contains("3. Plan scenarios"));
        for choice in ["4", "5", "6", "7", "8", "10", "11", "12", "99"] {
            assert_eq!(action_for(choice), "invalid");
            assert!(!super::MENU.contains(&format!("\n{choice}. ")));
        }
        assert_eq!(action_for("1"), "verify");
        assert_eq!(action_for("2"), "offline");
        assert_eq!(action_for("9"), "offline_logs");
        assert_eq!(action_for("0"), "exit");
    }

    #[cfg(not(feature = "standalone"))]
    #[test]
    fn menu_selects_recording_for_item_eight() {
        assert_eq!(action_for("10"), "city_tour");
        assert_eq!(action_for("11"), "geodata");
        assert_eq!(action_for("12"), "city_tour_legacy");
        assert_eq!(action_for("99"), "city_series");
        assert!(super::MENU.contains("\n99. Repeat scenario 10"));
        assert!(super::MENU.contains("\n12. Visit town with legacy door frames"));
        assert_eq!(action_for("7"), "route_and_chat");
        assert_eq!(action_for("8"), "capture");
        assert_eq!(action_for("9"), "offline_logs");
        assert_eq!(action_for(""), "invalid");
    }
}
