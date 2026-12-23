#[cfg(any(test, windows))]
mod acceptance_login;
#[cfg(any(test, windows))]
mod channel;
#[cfg(any(test, windows))]
mod characters;
#[cfg(any(windows, test))]
mod resources;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::close_release_session;

#[cfg(any(test, windows))]
mod live_actions;
#[cfg(any(test, windows))]
mod live_state;
#[cfg(any(test, windows))]
mod login;
#[cfg(any(test, windows))]
mod party;
#[cfg(any(test, windows))]
mod protocol;
#[cfg(any(test, windows))]
mod step;

use crate::run_log::{create_run_directory, RunLog};
use std::ffi::OsString;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[cfg(any(test, windows))]
#[derive(Clone, Copy)]
#[repr(u32)]
pub(crate) enum Backend {
    AgentDefault = 0,
    EnginePacket = 1,
}

pub(crate) fn login(arguments: &[OsString]) -> Result<String, String> {
    let directory = std::env::current_dir()
        .and_then(|current| create_run_directory(&current.join("logs"), "stage1-login"))
        .map_err(|error| format!("ERR-IG-024: не удалось выделить каталог журнала: {error}"))?;
    logged_login(&directory, &AtomicBool::new(false), |log| {
        login_on_platform(arguments, &directory, log)
    })
}

pub(crate) fn logged_login(
    directory: &Path,
    cancelled: &AtomicBool,
    login: impl FnOnce(&Arc<RunLog>) -> Result<String, String>,
) -> Result<String, String> {
    let path = directory.join("debug.log");
    let log = Arc::new(
        RunLog::create(&path)
            .map_err(|error| format!("ERR-IG-024: не удалось открыть журнал: {error}"))?,
    );
    println!("Журнал: {}", path.display());
    log.record(format_args!(
        "event=run_started mode={} eidolon_version={} pid={}",
        if directory
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("panel-"))
        {
            "panel"
        } else {
            "stage1-login"
        },
        env!("CARGO_PKG_VERSION"),
        std::process::id()
    ))?;
    #[cfg(windows)]
    let result = resources::monitor(&log, resources::sample, || login(&log));
    #[cfg(not(windows))]
    let result = login(&log);
    if cancelled.load(Ordering::Acquire) {
        log.finish("result=cancelled reason=operator_stop")?;
    } else {
        match &result {
            Ok(summary) => log.finish(format_args!("result=success {summary}"))?,
            Err(error) => log.finish(format_args!("result=failed error={error:?}"))?,
        }
    }
    result
}

#[cfg(windows)]
#[derive(Clone, Copy)]
pub(crate) enum ActionPlan {
    Acceptance(crate::release_login::Acceptance),
    Approach(u32),
    ApproachOnMap(u32),
    CityTour,
    RouteAndChat {
        radius: u32,
        settle: std::time::Duration,
    },
    Capture,
}

#[cfg(windows)]
pub(crate) struct LoginSettings<'a> {
    pub game_path: &'a str,
    pub backend: Backend,
    pub server_id: u8,
    pub character: &'a str,
    pub credentials: Option<(&'a str, &'a str)>,
    pub actions: Option<ActionPlan>,
    pub panel: Option<Arc<crate::sessions::Watch>>,
    pub title: std::sync::Weak<crate::window_title::Session>,
    pub pipe: &'a str,
    pub launched_session: Arc<std::sync::atomic::AtomicU32>,
}

#[cfg(windows)]
pub(crate) fn login_from_release(
    directory: &Path,
    settings: LoginSettings<'_>,
    cancelled: &Arc<AtomicBool>,
) -> Result<String, String> {
    logged_login(directory, cancelled, |log| {
        login_configured(directory, settings, log, cancelled)
    })
}

#[cfg(not(windows))]
fn login_on_platform(_: &[OsString], _: &Path, _: &Arc<RunLog>) -> Result<String, String> {
    Err("ERR-IG-002: запуск через API IG доступен только на Windows".into())
}

#[cfg(windows)]
fn login_on_platform(
    arguments: &[OsString],
    directory: &Path,
    log: &Arc<RunLog>,
) -> Result<String, String> {
    let invalid = || {
        "ERR-IG-001: укажите stage1-login <абсолютный путь к l2.exe> <ID сервера 1–255> <персонаж> [канал]"
            .to_owned()
    };
    let (game_path, server, character, pipe) = match arguments {
        [path, server, character] => (path, server, character, r"\\.\pipe\ghostline-agent"),
        [path, server, character, pipe] => {
            (path, server, character, pipe.to_str().ok_or_else(invalid)?)
        }
        _ => return Err(invalid()),
    };
    let valid_name = pipe
        .strip_prefix(r"\\.\pipe\")
        .is_some_and(|name| !name.is_empty() && !name.contains(['\\', '/', '\0']));
    if !valid_name {
        return Err(r"ERR-IG-001: ожидается локальный канал \\.\pipe\<имя>".into());
    }

    let game_path = game_path.to_str().ok_or_else(invalid)?;
    if !Path::new(game_path).is_absolute() || !Path::new(game_path).is_file() {
        return Err("ERR-IG-001: требуется абсолютный путь к существующему l2.exe".into());
    }
    let server_id = server
        .to_str()
        .and_then(|value| value.parse::<u8>().ok())
        .filter(|id| *id != 0)
        .ok_or_else(invalid)?;
    let character = character
        .to_str()
        .filter(|name| !name.trim().is_empty())
        .ok_or_else(invalid)?;
    let user = credential("EIDOLON_IG_USER")?;
    let password = credential("EIDOLON_IG_PASSWORD")?;
    let (title, checked) = crate::window_title::Session::once(log);
    let summary = login_configured(
        directory,
        LoginSettings {
            game_path,
            backend: Backend::EnginePacket,
            server_id,
            character,
            credentials: Some((&user, &password)),
            actions: None,
            panel: None,
            pipe,
            launched_session: Arc::default(),
            title: Arc::downgrade(&title),
        },
        log,
        &Arc::new(AtomicBool::new(false)),
    )?;
    // Одноразовая команда завершает процесс сразу после возврата. Панель здесь не ждёт.
    if checked
        .recv_timeout(std::time::Duration::from_millis(2200))
        .is_err()
    {
        log.record("event=client_title_check result=exit_timeout level=warning")?;
    }
    Ok(summary)
}

// Оператор может прервать в том числе паузу после переноса. При выходе
// из windows::login владелец канала отменяет ввод и вывод рабочего потока.
#[cfg(any(test, windows))]
fn wait_for_action(
    result: std::sync::mpsc::Receiver<Result<&'static str, String>>,
    timeout: std::time::Duration,
    cancelled: &AtomicBool,
) -> Result<&'static str, String> {
    use std::sync::mpsc::RecvTimeoutError;
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + timeout;
    while !cancelled.load(Ordering::Acquire) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("ERR-IG-025: истёк срок игрового сценария".into());
        }
        match result.recv_timeout(remaining.min(Duration::from_millis(100))) {
            Ok(value) => return value,
            Err(RecvTimeoutError::Disconnected) => {
                return Err("ERR-IG-023: сценарий прерван".into())
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
    Err("ERR-IG-025: сценарий остановлен оператором".into())
}

#[cfg(windows)]
pub(crate) fn login_configured(
    directory: &Path,
    settings: LoginSettings<'_>,
    log: &Arc<RunLog>,
    cancelled: &Arc<AtomicBool>,
) -> Result<String, String> {
    let agent_log_dir = directory
        .to_str()
        .ok_or("ERR-IG-024: путь к журналам сервис IG не представим в UTF-8")?;
    log.record(format_args!(
        "event=profile_validated server_id={} backend={} automatic_login={}",
        settings.server_id,
        settings.backend as u32,
        settings.credentials.is_some()
    ))?;
    let selection = match settings.actions {
        None if settings
            .panel
            .as_ref()
            .is_some_and(|watch| watch.create.load(Ordering::Acquire)) =>
        {
            Some(characters::SlotPolicy::CreateNew)
        }
        None if settings.panel.is_some() => Some(characters::SlotPolicy::Existing),
        Some(ActionPlan::Acceptance(case)) => {
            if !case.accepts(settings.character) {
                return Err("ERR-IG-001: имя не соответствует профилю проверки".into());
            }
            Some(acceptance_login::slot_policy(case))
        }
        _ => None,
    };
    let request = login::Login::prepare(
        settings.game_path,
        settings.backend,
        settings.server_id,
        settings.character,
        settings.credentials,
        agent_log_dir,
        selection,
    )?;
    windows::login(
        settings,
        directory.to_owned(),
        request,
        Arc::clone(log),
        cancelled,
    )
}

#[cfg(windows)]
fn credential(name: &str) -> Result<String, String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("ERR-IG-001: не задана переменная окружения {name}"))
}

#[cfg(test)]
mod tests {
    use super::{create_run_directory, logged_login, AtomicBool, Ordering};
    use std::fs;

    #[test]
    fn operator_can_cancel_while_movement_is_paused() {
        let (_sender, receiver) = std::sync::mpsc::channel();
        let cancelled = AtomicBool::new(true);
        let result =
            super::wait_for_action(receiver, std::time::Duration::from_secs(15), &cancelled);
        assert!(result.unwrap_err().contains("оператором"));
    }

    #[test]
    fn transport_stop_after_operator_cancel_is_logged_as_cancelled() {
        let directory = create_run_directory(&std::env::temp_dir(), "eidolon-cancel").unwrap();
        let cancelled = AtomicBool::new(false);
        let result = logged_login(&directory, &cancelled, |_| {
            cancelled.store(true, Ordering::Release);
            Err("ERR-GL-105: transport closed".into())
        });
        let content = fs::read_to_string(directory.join("debug.log")).unwrap();
        fs::remove_dir_all(directory).unwrap();

        assert!(result.is_err());
        assert!(content
            .lines()
            .last()
            .unwrap()
            .ends_with("result=cancelled reason=operator_stop"));
        assert!(!content.contains("result=failed"));
    }
}
