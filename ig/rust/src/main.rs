#[cfg(any(test, windows))]
mod client_path;
#[cfg(windows)]
mod credential_store;
mod ghostline;
mod interlude;
mod launch;
#[cfg(any(test, windows))]
mod navigation;
mod preflight;
#[cfg(windows)]
mod release_login;
mod release_menu;
mod run_log;
mod scenario;
mod session;
mod stage1;
mod world;

use std::fs::File;
use std::io::{self, BufReader};
use std::path::Path;
use std::time::Instant;

fn main() {
    let entry = Instant::now();
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    if arguments.is_empty() {
        if let Err(error) = release_menu::start(entry) {
            eprintln!("{error}");
            eprintln!("Нажмите Enter для закрытия окна.");
            let _ = io::stdin().read_line(&mut String::new());
            std::process::exit(1);
        }
        return;
    }
    if arguments.as_slice() == ["release-offline"] {
        if let Err(error) = release_menu::replay_release() {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    if let [command, directory] = arguments.as_slice() {
        if command == "release-menu" {
            if let Err(error) = release_menu::run(Path::new(directory)) {
                eprintln!("{error}");
                std::process::exit(1);
            }
            return;
        }
    }
    #[cfg(windows)]
    if let [command, directory, backend] = arguments.as_slice() {
        if command == "release-login" {
            if let Err(error) = release_login::run(directory, backend) {
                eprintln!("{error}");
                std::process::exit(1);
            }
            return;
        }
    }
    if arguments
        .first()
        .is_some_and(|command| command == "stage1-login")
    {
        match ghostline::login(&arguments[1..]) {
            Ok(summary) => println!("{summary}"),
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if let [command, recording, rest @ ..] = arguments.as_slice() {
        if command == "stage1-replay" && rest.len() <= 1 {
            let result = match rest.first() {
                Some(log) => run_log::path_under_logs(Path::new(log)),
                None => run_log::create_run_directory(Path::new("logs"), "stage1-replay")
                    .map(|directory| directory.join("debug.log")),
            }
            .map_err(stage1::RunError::Log)
            .and_then(|path| {
                println!("Журнал: {}", path.display());
                stage1::replay(Path::new(recording), &path)
            });
            if let Err(error) = result {
                std::process::exit(report_stage1_error(&error));
            }
            return;
        }
    }
    let [command, path] = arguments.as_slice() else {
        eprintln!("ERR-IG-001: укажите replay <запись>, launch <файл настроек>, stage1-replay <запись> [путь журнала] или stage1-login <l2.exe> <ID сервера> <персонаж> [канал]");
        std::process::exit(2);
    };

    let path = Path::new(path);
    let result = match command.to_str() {
        Some("launch") => launch::client(path),
        Some("replay") => replay(path),
        _ => Err("ERR-IG-001: неизвестная команда".into()),
    };
    if let Err(error) = result {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

fn report_stage1_error(error: &stage1::RunError) -> i32 {
    match error {
        stage1::RunError::Recorded => 1,
        stage1::RunError::Log(error) => {
            eprintln!("ERR-IG-024: не удалось записать журнал: {error}");
            1
        }
    }
}

fn replay(path: &Path) -> Result<(), String> {
    let file = File::open(path)
        .map_err(|error| format!("ERR-IG-005: не удалось открыть запись: {error}"))?;
    world::replay(BufReader::new(file), io::stdout().lock())
}
