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

// Имена из контракта запуска сервиса IG.
#[cfg(windows)]
const AGENT_EXECUTABLE: &str = "ghostline-agent.exe";
#[cfg(windows)]
const GAME_DUMP_VARIABLE: &str = "GHOSTLINE_GAME_DUMP";

#[cfg(windows)]
pub(crate) use windows::{configure_account, run, start};

pub(crate) enum LoginMode {
    Approach,
    AgentDefault,
    WithoutLogin,
    RouteAndChat,
    CityTour,
    CityTourLegacy,
    CitySeries,
    Capture,
}

#[cfg(not(windows))]
pub(crate) fn start(
    _: &std::path::Path,
    _: &crate::run_log::RunLog,
    _: LoginMode,
) -> Result<(), String> {
    Err("Запуск клиента через API IG доступен только на Windows".into())
}

#[cfg(not(windows))]
pub(crate) fn configure_account(_: &crate::run_log::RunLog) -> Result<(), String> {
    Err("Хранилище учётных данных доступно только на Windows".into())
}
