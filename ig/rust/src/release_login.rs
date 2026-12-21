//! Выбор режима живого запуска. Работа с клиентом доступна только в Windows.
#[cfg(any(test, windows))]
#[cfg_attr(not(windows), allow(dead_code))]
mod client_info;
#[cfg(any(test, windows))]
mod client_path;
#[cfg(windows)]
mod credential_store;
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
pub(crate) use windows::{configure_account, run, start};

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
    Npc,
    Player,
}

impl Acceptance {
    pub(crate) const CASES: [Self; 6] = [
        Self::Existing,
        Self::Create,
        Self::Recover,
        Self::Repeat,
        Self::Npc,
        Self::Player,
    ];

    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Existing => "301",
            Self::Create => "302",
            Self::Recover => "303",
            Self::Repeat => "304",
            Self::Npc => "305",
            Self::Player => "306",
        }
    }

    pub(crate) fn parse(code: &str) -> Option<Self> {
        Self::CASES.into_iter().find(|case| case.code() == code)
    }

    pub(crate) fn character(self) -> &'static str {
        match self {
            Self::Create | Self::Recover | Self::Repeat => "EidolonTest",
            _ => "Pawn",
        }
    }
}

#[cfg(not(windows))]
pub(crate) fn start(
    _: &std::path::Path,
    _: &crate::run_log::RunLog,
    mode: LoginMode,
) -> Result<(), String> {
    if let LoginMode::Acceptance(case) = mode {
        return Err(format!(
            "ERR-IG-002: проверка {} для {} доступна только в Windows",
            case.code(),
            case.character()
        ));
    }
    Err("Запуск клиента через API IG доступен только на Windows".into())
}

#[cfg(not(windows))]
pub(crate) fn configure_account(_: &crate::run_log::RunLog) -> Result<(), String> {
    Err("Хранилище учётных данных доступно только на Windows".into())
}
