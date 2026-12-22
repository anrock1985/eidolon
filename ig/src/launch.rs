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

#[cfg(windows)]
mod windows {
    use std::thread;
    use std::time::{Duration, Instant};

    #[link(name = "user32")]
    extern "system" {
        fn EnumWindows(callback: extern "system" fn(isize, isize) -> i32, context: isize) -> i32;
        fn GetWindowThreadProcessId(window: isize, process: *mut u32) -> u32;
        fn IsWindowVisible(window: isize) -> i32;
    }

    struct Search {
        pid: u32,
        window: isize,
    }

    extern "system" fn inspect_window(window: isize, context: isize) -> i32 {
        // EnumWindows вызывает обработчик синхронно, пока Search живёт на стеке.
        let search = unsafe { &mut *(context as *mut Search) };
        let mut owner = 0;
        let thread = unsafe { GetWindowThreadProcessId(window, &mut owner) };
        if thread != 0 && owner == search.pid && unsafe { IsWindowVisible(window) } != 0 {
            search.window = window;
            return 0;
        }
        1
    }

    pub fn wait_for_window(pid: u32) -> Result<isize, String> {
        let mut search = Search { pid, window: 0 };
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            unsafe { EnumWindows(inspect_window, &mut search as *mut Search as isize) };
            if search.window != 0 {
                return Ok(search.window);
            }
            thread::sleep(Duration::from_millis(100));
        }
        Err(format!(
            "ERR-IG-006: за 30 секунд не появилось видимое окно процесса {pid}"
        ))
    }
}
