use std::path::Path;

#[cfg(windows)]
pub fn client(settings_path: &Path) -> Result<(), String> {
    use std::fs;
    use std::process::{Command, Stdio};

    let settings = fs::read_to_string(settings_path)
        .map_err(|error| format!("ERR-IG-003: не удалось прочитать настройки: {error}"))?;
    let configured = settings.strip_suffix('\n').unwrap_or(&settings);
    let configured = configured.strip_suffix('\r').unwrap_or(configured);
    let path = Path::new(configured);
    let has_exe_extension = path
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case("exe"));
    if !path.is_absolute() || configured.contains(['\r', '\n', '\0']) || !has_exe_extension {
        return Err("ERR-IG-003: укажите абсолютный путь к файлу .exe одной строкой".into());
    }
    if !path.is_file() {
        return Err("ERR-IG-003: исполняемый файл клиента недоступен".into());
    }
    let directory = path
        .parent()
        .ok_or("ERR-IG-003: каталог клиента недоступен")?;
    let child = Command::new(path)
        .current_dir(directory)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("ERR-IG-004: Windows не запустила процесс клиента: {error}"))?;
    let pid = child.id();
    let window = windows::wait_for_window(pid)?;
    println!("client_window_found pid={pid} hwnd=0x{window:x}");
    Ok(())
}

#[cfg(not(windows))]
pub fn client(_: &Path) -> Result<(), String> {
    Err("ERR-IG-002: запуск клиента доступен на Windows".into())
}

#[cfg(any(test, windows))]
fn character_title(name: &str) -> Option<Vec<u16>> {
    if name.trim().is_empty() || name.contains(['\0', '\n', '\r']) {
        return None;
    }
    Some(name.encode_utf16().chain([0]).collect())
}

#[cfg(windows)]
pub use windows::{check_character_title, set_character_title};

#[cfg(windows)]
mod windows {
    use std::thread;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    struct Search {
        pid: u32,
        window: HWND,
        main_only: bool,
    }

    fn visible_for(window: HWND, pid: u32) -> bool {
        let mut owner = 0;
        unsafe {
            GetWindowThreadProcessId(window, &mut owner) != 0
                && owner == pid
                && IsWindowVisible(window) != 0
        }
    }

    unsafe extern "system" fn inspect_window(window: HWND, context: LPARAM) -> i32 {
        // EnumWindows вызывает обработчик синхронно, пока Search живёт на стеке.
        let search = &mut *(context as *mut Search);
        if !visible_for(window, search.pid) {
            return 1;
        }
        if search.main_only {
            if !GetWindow(window, GW_OWNER).is_null()
                || GetWindowLongW(window, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW != 0
            {
                return 1;
            }
            if !search.window.is_null() {
                // Несколько самостоятельных окон. Выбирать одно наугад нельзя.
                search.window = std::ptr::null_mut();
                return 0;
            }
        }
        search.window = window;
        i32::from(search.main_only)
    }

    pub fn set_character_title(pid: u32, name: &str) -> &'static str {
        match check_character_title(pid, name) {
            "unchanged" => "confirmed",
            result => result,
        }
    }

    pub fn check_character_title(pid: u32, name: &str) -> &'static str {
        let Some(title) = super::character_title(name) else {
            return "missing_name";
        };
        let mut search = Search {
            pid,
            window: std::ptr::null_mut(),
            main_only: true,
        };
        let complete =
            unsafe { EnumWindows(Some(inspect_window), &mut search as *mut Search as LPARAM) };
        let window = search.window;
        if complete == 0 || window.is_null() || !visible_for(window, pid) {
            return "window_unresolved";
        }
        let mut actual = vec![0; title.len() + 1];
        let mut matches_title = || {
            let length =
                unsafe { GetWindowTextW(window, actual.as_mut_ptr(), actual.len() as i32) };
            actual[..length as usize] == title[..title.len() - 1]
        };
        if matches_title() {
            return "unchanged";
        }
        let mut result = 0;
        let sent = unsafe {
            SendMessageTimeoutW(
                window,
                WM_SETTEXT,
                0,
                title.as_ptr() as LPARAM,
                SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT,
                250,
                &mut result,
            )
        };
        // Во время загрузки клиент может принять текст, но не вернуть результат вовремя.
        if matches_title() {
            "confirmed"
        } else if sent == 0 || result == 0 {
            "write_failed"
        } else {
            "unconfirmed"
        }
    }

    pub fn wait_for_window(pid: u32) -> Result<isize, String> {
        let mut search = Search {
            pid,
            window: std::ptr::null_mut(),
            main_only: false,
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            unsafe { EnumWindows(Some(inspect_window), &mut search as *mut Search as isize) };
            if !search.window.is_null() {
                return Ok(search.window as isize);
            }
            thread::sleep(Duration::from_millis(100));
        }
        Err(format!(
            "ERR-IG-006: за 30 секунд не появилось видимое окно процесса {pid}"
        ))
    }
}

#[test]
fn title_uses_the_world_name_without_metadata() {
    let title = character_title("Лучник").unwrap();
    assert_eq!(title.last(), Some(&0));
    assert_eq!(
        String::from_utf16(&title[..title.len() - 1]).unwrap(),
        "Лучник"
    );
    for invalid in ["", " ", "name\0suffix", "a\nb"] {
        assert!(character_title(invalid).is_none());
    }
}
