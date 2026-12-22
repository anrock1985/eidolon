//! Выбор режима живого запуска. Работа с клиентом доступна только в Windows.
#[cfg(any(test, windows))]
#[cfg_attr(not(windows), allow(dead_code))]
mod client_info;
#[cfg(any(test, windows))]
pub(crate) mod client_path;
#[cfg(windows)]
pub(crate) mod credential_store;
#[cfg(any(test, windows))]
#[cfg_attr(not(windows), allow(dead_code))]
mod series;
#[cfg(windows)]
mod windows;

// После сигнала остановки второй отправитель может сообщить только об окончании
// входа. ID публикуется раньше, поэтому не ждём завершения входа в мир.
#[cfg(any(test, windows))]
fn wait_for_launch_on_stop<T>(
    session: &std::sync::atomic::AtomicU32,
    finished: &std::sync::mpsc::Receiver<T>,
    timeout: std::time::Duration,
) -> &'static str {
    use std::sync::atomic::Ordering;
    use std::sync::mpsc::RecvTimeoutError;
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + timeout;
    while session.load(Ordering::Acquire) == 0 {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return "timeout";
        }
        match finished.recv_timeout(remaining.min(Duration::from_millis(50))) {
            Err(RecvTimeoutError::Timeout) => continue,
            Ok(_) | Err(RecvTimeoutError::Disconnected) => {
                if session.load(Ordering::Acquire) == 0 {
                    return "finished_without_ack";
                }
            }
        }
    }
    "confirmed"
}

#[test]
fn early_stop_waits_only_for_the_current_launch() {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    let session = AtomicU32::new(0);
    let (sender, events) = mpsc::channel();
    assert_eq!(
        wait_for_launch_on_stop(&session, &events, Duration::ZERO),
        "timeout"
    );
    sender.send(()).unwrap();
    assert_eq!(
        wait_for_launch_on_stop(&session, &events, Duration::from_secs(1)),
        "finished_without_ack"
    );
    std::thread::scope(|scope| {
        scope.spawn(|| {
            session.store(21, Ordering::Release);
            sender.send(()).unwrap();
        });
        assert_eq!(
            wait_for_launch_on_stop(&session, &events, Duration::from_secs(1)),
            "confirmed"
        );
    });
    assert_eq!(
        wait_for_launch_on_stop(&session, &events, Duration::ZERO),
        "confirmed"
    );
}

// Имена из контракта запуска сервиса IG.
#[cfg(windows)]
const AGENT_EXECUTABLE: &str = "ghostline-agent.exe";
#[cfg(windows)]
const GAME_DUMP_VARIABLE: &str = "GHOSTLINE_GAME_DUMP";

#[cfg(windows)]
pub(crate) use windows::{run, run_profile, start};

#[derive(Clone, Copy)]
pub(crate) enum LoginMode {
    Acceptance(Acceptance),
    Approach,
    AgentDefault,
    WithoutLogin,
    RouteAndChat,
    CityTour,
    CityTourLegacy,
    CitySeries,
    Capture,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Acceptance {
    Existing,
    Create,
    Recover,
    Repeat,
}

impl Acceptance {
    pub(crate) const CASES: [Self; 4] = [Self::Existing, Self::Create, Self::Recover, Self::Repeat];

    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Existing => "301",
            Self::Create => "302",
            Self::Recover => "303",
            Self::Repeat => "304",
        }
    }

    pub(crate) fn parse(code: &str) -> Option<Self> {
        Self::CASES.into_iter().find(|case| case.code() == code)
    }

    #[cfg(any(test, windows))]
    pub(crate) fn uses_pawn(self) -> bool {
        self == Self::Existing
    }

    #[cfg(any(test, windows))]
    pub(crate) fn accepts(self, name: &str) -> bool {
        if self.uses_pawn() {
            return name == "Pawn";
        }
        !name.is_empty()
            && !name.eq_ignore_ascii_case("Pawn")
            && name.encode_utf16().count() <= 16
            && name.chars().all(|c| c.is_alphanumeric() || c == '_')
    }

    #[cfg(test)]
    pub(crate) fn character(self) -> &'static str {
        if self.uses_pawn() {
            "Pawn"
        } else {
            "EidolonTest"
        }
    }
}

#[cfg(any(test, windows))]
pub(crate) fn identity_path(directory: &std::path::Path) -> Result<std::path::PathBuf, String> {
    Ok(directory
        .parent()
        .ok_or("ERR-IG-024: нет каталога журналов")?
        .join("ls-302.id"))
}

#[cfg(any(test, windows))]
pub(crate) fn confirmed_character(directory: &std::path::Path) -> Result<(String, u32), String> {
    let path = identity_path(directory)?;
    let value = std::fs::read_to_string(path)
        .map_err(|_| "ERR-IG-022: нет подтверждённого персонажа из пункта 302")?;
    let mut lines = value.lines();
    let name = lines.next().and_then(|line| line.strip_prefix("name="));
    let id = lines
        .next()
        .and_then(|line| line.strip_prefix("world_id="))
        .and_then(|id| id.parse::<u32>().ok());
    match (name, id, lines.next()) {
        (Some(name), Some(id), None) if Acceptance::Create.accepts(name) && id != 0 => {
            Ok((name.to_owned(), id))
        }
        _ => Err("ERR-IG-022: неверное имя или ID мира из пункта 302".into()),
    }
}

#[test]
fn acceptance_names_keep_the_two_profiles_separate() {
    for case in Acceptance::CASES {
        assert_eq!(case.accepts("Pawn"), case.uses_pawn());
        assert_eq!(case.accepts("Hero_15"), !case.uses_pawn());
        for invalid in [
            "",
            "pAwN",
            "A B",
            "a\nb",
            "a=b",
            "../abc",
            "abcdefghijklmnopq",
        ] {
            assert!(!case.accepts(invalid));
        }
    }
    assert!(Acceptance::Create.accepts("abcdefghijklmnop"));
    assert!(Acceptance::Create.accepts("Герой"));
}

#[cfg(not(windows))]
pub(crate) fn start(
    _: &std::path::Path,
    _: &crate::run_log::RunLog,
    mode: LoginMode,
) -> Result<(), String> {
    if let LoginMode::Acceptance(case) = mode {
        return Err(format!(
            "ERR-IG-002: проверка {} доступна только в Windows",
            case.code()
        ));
    }
    Err("Запуск клиента через API IG доступен только на Windows".into())
}

#[cfg(not(windows))]
pub(crate) fn configure_account(_: &crate::run_log::RunLog) -> Result<(), String> {
    Err("Хранилище учётных данных доступно только на Windows".into())
}
