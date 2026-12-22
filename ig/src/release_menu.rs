#[cfg(any(not(windows), feature = "standalone"))]
use crate::console::run_child;
use crate::console::show;
#[cfg(all(not(feature = "standalone"), any(not(windows), test)))]
use crate::release_login;
#[cfg(all(not(feature = "standalone"), not(windows)))]
use crate::release_login::LoginMode;
use crate::run_log::{self, RunLog};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

#[cfg(not(feature = "standalone"))]
#[cfg(test)]
mod acceptance_summary;
#[cfg(not(feature = "standalone"))]
#[cfg(any(not(windows), test))]
mod plan_scenarios;

#[cfg(any(not(windows), feature = "standalone"))]
const STARTING: &str = "Eidolon: запуск меню…\n";
#[cfg(feature = "standalone")]
const MENU: &str = "\nEidolon\n9. Game logs\n0. Exit\nSelect a scenario and press Enter: ";
#[cfg(all(not(windows), not(feature = "standalone")))]
const MENU: &str =
    "\nEidolon\n3. Launch game and log in (LS x10)\n4. Save or update account (LS x10)\n\
                    5. Launch game and log in (default IG mode)\n\
                    6. Launch client without login\n\
                    7. Visit three targets and send a chat message\n\
                    8. Launch game and capture events while playing manually\n\
                    9. Game logs\n10. Visit reachable NPCs and players in town\n\
                    11. Prepare or connect geodata\n\
                    12. Visit town with legacy door frames (control)\n\
                    99. Repeat scenario 10 (1 run + 100 repeats, Enter to stop)\n";

pub(crate) fn start(entry: Instant) -> Result<(), String> {
    let executable = std::env::current_exe()
        .map_err(|error| format!("ERR-IG-024: не найден путь запуска: {error}"))?;
    let release = executable
        .parent()
        .ok_or("ERR-IG-024: нет каталога релиза")?;
    bootstrap(release, entry, |directory, log| {
        #[cfg(all(windows, not(feature = "standalone")))]
        {
            log.record("event=interface_selected mode=gui")?;
            run_in(directory, release)
        }
        #[cfg(any(not(windows), feature = "standalone"))]
        {
            show(log, STARTING)?;
            show(log, &format!("Журналы: {}\n", directory.display()))?;
            let mut command = Command::new(&executable);
            command
                .current_dir(release)
                .arg("release-menu")
                .arg(directory);
            run_child(&mut command, log)
        }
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

#[cfg(any(not(windows), feature = "standalone"))]
pub(crate) fn run(directory: &Path) -> Result<(), String> {
    let release = std::env::current_dir().map_err(|error| error.to_string())?;
    run_in(directory, &release)
}

fn run_in(directory: &Path, release: &Path) -> Result<(), String> {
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
    let result = verified_menu(release, &log, &id);
    match &result {
        Ok(()) => log.finish("event=menu_finished result=success")?,
        Err(error) => log.finish(format_args!(
            "event=menu_finished result=failed error={error:?}"
        ))?,
    }
    result
}

fn verified_menu(release: &Path, log: &RunLog, launch_id: &str) -> Result<(), String> {
    verify_release(release, log, launch_id).map_err(|error| {
        format!("ERR-IG-038: проверка комплекта не пройдена. {error} Распакуйте исходный ZIP в новую папку.")
    })?;
    #[cfg(all(windows, not(feature = "standalone")))]
    {
        crate::panel::open(release, log)
    }
    #[cfg(any(not(windows), feature = "standalone"))]
    {
        console_menu(release, log)
    }
}

#[cfg(any(not(windows), feature = "standalone"))]
fn console_menu(release: &Path, log: &RunLog) -> Result<(), String> {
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
        if let Some(item) = release_login::Acceptance::parse(choice) {
            log.record("event=menu_selection action=stage1")?;
            if let Err(error) = plan_scenarios::execute(release, log, item) {
                log.record(format_args!("event=plan_menu_failed error={error:?}"))?;
                crate::console::show_failure(log, &error)?;
            }
            continue;
        }
        let action = action_for(choice);
        log.record(format_args!("event=menu_selection action={action}"))?;
        let result = match action {
            "exit" => return Ok(()),
            "game_logs" => show_log_directories(release, log),
            #[cfg(not(feature = "standalone"))]
            "login" => release_login::start(release, log, LoginMode::Approach),
            #[cfg(not(feature = "standalone"))]
            "account" => release_login::configure_account(log),
            #[cfg(not(feature = "standalone"))]
            "login_agent_default" => release_login::start(release, log, LoginMode::AgentDefault),
            #[cfg(not(feature = "standalone"))]
            "launch_without_login" => release_login::start(release, log, LoginMode::WithoutLogin),
            #[cfg(not(feature = "standalone"))]
            "route_and_chat" => release_login::start(release, log, LoginMode::RouteAndChat),
            #[cfg(not(feature = "standalone"))]
            "city_tour" => release_login::start(release, log, LoginMode::CityTour),
            #[cfg(not(feature = "standalone"))]
            "city_tour_legacy" => release_login::start(release, log, LoginMode::CityTourLegacy),
            #[cfg(not(feature = "standalone"))]
            "city_series" => release_login::start(release, log, LoginMode::CitySeries),
            #[cfg(not(feature = "standalone"))]
            "geodata" => crate::geodata::menu(release, log),
            #[cfg(not(feature = "standalone"))]
            "capture" => release_login::start(release, log, LoginMode::Capture),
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
                crate::console::show_failure(log, &error)?;
            }
        }
    }
}

#[cfg(any(not(windows), feature = "standalone"))]
fn action_for(choice: &str) -> &'static str {
    match choice {
        "0" => "exit",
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
        "9" => "game_logs",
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
        if (name.starts_with("stage1-login-")
            || name.starts_with("stage1-capture-")
            || name.starts_with("city-series-"))
            && path.join("startup.log").is_file()
            || name.starts_with("panel-") && path.join("debug.log").is_file()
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
    // Префикс панели состоит из одного слова, у остальных запусков из двух.
    paths.sort_by_cached_key(|path| {
        let timestamp = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| {
                name.split('-')
                    .nth(if name.starts_with("panel-") { 1 } else { 2 })
            })
            .and_then(|value| value.parse::<u128>().ok())
            .unwrap_or_default();
        std::cmp::Reverse(timestamp)
    });
    paths.dedup();
    Ok(paths)
}

#[cfg(all(windows, not(feature = "standalone")))]
pub(crate) fn open_logs(root: &Path) -> Result<(), String> {
    let windows = std::env::var_os("SystemRoot").ok_or("ERR-IG-024: нет каталога Windows.")?;
    Command::new(PathBuf::from(windows).join("explorer.exe"))
        .arg(root.join("logs"))
        .spawn()
        .map_err(|error| format!("ERR-IG-024: не удалось открыть журналы: {error}"))?;
    Ok(())
}

pub(crate) fn show_log_directories(root: &Path, log: &RunLog) -> Result<(), String> {
    let paths = history(&root.join("logs"), fallback_logs().as_deref(), log)?;
    let Some(latest) = paths.first() else {
        #[cfg(all(windows, not(feature = "standalone")))]
        return open_logs(root);
        #[cfg(any(not(windows), feature = "standalone"))]
        return show(log, "Нет журналов игровых запусков.\n");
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
    #[cfg(any(not(windows), feature = "standalone"))]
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
        let older = primary.join("stage1-login-111");
        let newer = fallback.join("stage1-capture-222");
        for run in [&older, &newer] {
            std::fs::create_dir_all(run).unwrap();
            std::fs::write(run.join("startup.log"), "test").unwrap();
        }
        let latest = primary.join("city-series-1000-1-0");
        std::fs::create_dir(&latest).unwrap();
        std::fs::write(latest.join("startup.log"), "test").unwrap();
        let panel = primary.join("panel-2000-3-0");
        std::fs::create_dir(&panel).unwrap();
        std::fs::write(panel.join("debug.log"), "test").unwrap();
        let both = super::history(&primary, Some(&fallback), &log).unwrap();
        assert_eq!(both, [panel, latest, newer.clone(), older]);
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
    fn invalid_kit_stops_before_prompt() {
        let root =
            super::run_log::create_run_directory(&std::env::temp_dir(), "menu-test").unwrap();
        let log = super::RunLog::create(&root.join("test.log")).unwrap();
        let error = super::verified_menu(&root, &log, "menu-test").unwrap_err();
        assert!(error.contains("BUILD-INFO.txt"));
        assert!(error.contains("ERR-IG-038"));
        drop(log);
        let text = std::fs::read_to_string(root.join("test.log")).unwrap();
        assert!(!text.contains("Select a scenario"));
        let attempt = std::fs::read_dir(root.join("logs"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert!(std::fs::read_to_string(attempt.join("verify.log"))
            .unwrap()
            .contains("result=failed"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    #[cfg(any(not(windows), feature = "standalone"))]
    fn offline_actions_are_absent() {
        for choice in ["1", "2", "307", "308", "309", "313"] {
            assert_eq!(action_for(choice), "invalid");
            assert!(!super::MENU.contains(&format!("\n{choice}. ")));
        }
    }

    #[cfg(feature = "standalone")]
    #[test]
    fn standalone_does_not_offer_gameplay() {
        for choice in ["3", "4", "5", "6", "7", "8", "10", "11", "12", "13", "99"] {
            assert_eq!(action_for(choice), "invalid");
            assert!(!super::MENU.contains(&format!("\n{choice}. ")));
        }
        assert_eq!(action_for("9"), "game_logs");
        assert_eq!(action_for("0"), "exit");
    }

    #[cfg(not(feature = "standalone"))]
    #[test]
    #[cfg(not(windows))]
    fn menu_selects_recording_for_item_eight() {
        assert_eq!(action_for("10"), "city_tour");
        assert_eq!(action_for("11"), "geodata");
        assert_eq!(action_for("12"), "city_tour_legacy");
        assert_eq!(action_for("13"), "invalid");
        assert_eq!(action_for("99"), "city_series");
        assert!(super::MENU.contains("\n99. Repeat scenario 10"));
        assert!(super::MENU.contains("\n12. Visit town with legacy door frames"));
        assert_eq!(action_for("7"), "route_and_chat");
        assert_eq!(action_for("8"), "capture");
        assert_eq!(action_for("9"), "game_logs");
        assert_eq!(action_for(""), "invalid");
    }
}
