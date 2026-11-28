mod launch;
mod launcher;
mod world;

use std::fs::File;
use std::io::{self, BufReader};
use std::path::Path;

fn main() {
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    if arguments.is_empty() {
        if let Err(error) = launcher::show() {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }
    let [command, path] = arguments.as_slice() else {
        eprintln!("ERR-IG-001: укажите replay <запись> или launch <файл настроек>");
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

fn replay(path: &Path) -> Result<(), String> {
    let file = File::open(path)
        .map_err(|error| format!("ERR-IG-005: не удалось открыть запись: {error}"))?;
    world::replay(BufReader::new(file), io::stdout().lock())
}
