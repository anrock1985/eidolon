//! Политика запуска главного окна и диагностика необязательных подсказок.
use crate::run_log::RunLog;

pub(super) fn dialog_result(closed: bool, error: Option<String>) -> Result<(), String> {
    if let Some(error) = error {
        return Err(error);
    }
    if !closed {
        return Err("ERR-IG-024: панель не завершила инициализацию.".into());
    }
    Ok(())
}

// Сбой подсказки допускает продолжение работы. Потеря самого журнала остаётся ошибкой запуска.
pub(super) fn optional<T>(
    log: &RunLog,
    area: &str,
    result: Result<T, String>,
) -> Result<Option<T>, String> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(detail) => {
            log.record(format_args!(
                "event=tooltip_warning code=ERR-IG-024 area={area} {detail}"
            ))?;
            Ok(None)
        }
    }
}

// Старые реализации Common Controls могут отклонить размер с полем lpReserved.
pub(super) fn register_tool(
    full: u32,
    compatible: u32,
    mut add: impl FnMut(u32) -> Result<(), u32>,
) -> Result<u32, String> {
    let Err(first) = add(full) else {
        return Ok(full);
    };
    add(compatible).map_err(|second| {
        format!("operation=TTM_ADDTOOLW size={full} win32={first} retry_size={compatible} retry_win32={second}")
    })?;
    Ok(compatible)
}

#[test]
fn failed_initialization_reaches_the_launcher() {
    let error = "ERR-IG-024: таймер панели недоступен.".to_owned();
    assert_eq!(dialog_result(false, Some(error.clone())), Err(error));
    assert!(dialog_result(false, None).is_err());
    assert!(dialog_result(true, None).is_ok());
}

#[test]
fn registration_retries_only_rejected_sizes() {
    let mut calls = Vec::new();
    assert_eq!(
        register_tool(72, 64, |size| {
            calls.push(size);
            Ok(())
        }),
        Ok(72)
    );
    assert_eq!(calls, [72]);
    calls.clear();
    assert_eq!(
        register_tool(72, 64, |size| {
            calls.push(size);
            if size == 72 {
                Err(87)
            } else {
                Ok(())
            }
        }),
        Ok(64)
    );
    assert_eq!(calls, [72, 64]);
    let error = register_tool(72, 64, Err).unwrap_err();
    assert!(error.contains("win32=72") && error.contains("retry_win32=64"));
}

#[test]
fn tooltip_failures_are_logged_without_aborting_the_panel() {
    let path = std::env::temp_dir().join(format!("eidolon-tooltip-{}.log", std::process::id()));
    let log = RunLog::create(&path).unwrap();
    let steps = [
        "InitCommonControlsEx",
        "CreateWindowExW",
        "GetDlgItem",
        "TTM_ADDTOOLW",
        "SetWindowSubclass",
    ];
    for step in steps {
        let failed = Err::<(), _>(format!("operation={step} win32=0"));
        assert_eq!(optional(&log, "list", failed), Ok(None));
    }
    assert_eq!(optional(&log, "buttons", Ok(7)), Ok(Some(7)));
    log.finish("event=panel_ready").unwrap();
    assert!(optional::<()>(&log, "list", Err("ошибка".into())).is_err());
    let contents = std::fs::read_to_string(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    assert_eq!(
        contents.matches("event=tooltip_warning").count(),
        steps.len()
    );
    for step in steps {
        assert!(contents.contains(&format!("area=list operation={step} win32=0")));
    }
}

#[test]
fn panel_requests_common_controls_v6() {
    let manifest = include_str!("../../eidolon.manifest");
    assert!(manifest.contains("name=\"Microsoft.Windows.Common-Controls\""));
    assert!(manifest.contains("version=\"6.0.0.0\""));
}
