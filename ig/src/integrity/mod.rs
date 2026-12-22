//! Проверка файлов поставки и контрольных сумм на Windows.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub(crate) fn verify_release(
    directory: &Path,
    report: impl FnMut(&str) -> Result<(), String>,
) -> Result<(), String> {
    verify(directory, sha256, report)
}

fn verify(
    directory: &Path,
    hash: impl Fn(&Path) -> Result<String, String>,
    mut report: impl FnMut(&str) -> Result<(), String>,
) -> Result<(), String> {
    let metadata = fs::read_to_string(directory.join("BUILD-INFO.txt"))
        .map_err(|error| format!("Не удалось прочитать BUILD-INFO.txt: {error}"))?;
    let expected = metadata
        .lines()
        .find_map(|line| line.strip_prefix("manifest_sha256="))
        .filter(|value| is_sha256(value))
        .ok_or("В BUILD-INFO.txt нет корректной контрольной суммы манифеста")?;
    let manifest = directory.join("SHA256SUMS.txt");
    if !hash(&manifest)?.eq_ignore_ascii_case(expected) {
        return Err("Контрольная сумма SHA256SUMS.txt не совпадает с BUILD-INFO.txt".into());
    }
    let manifest = fs::read_to_string(manifest)
        .map_err(|error| format!("Не удалось прочитать SHA256SUMS.txt: {error}"))?;
    let mut checked = std::collections::HashSet::new();
    for line in manifest.lines() {
        let (digest, name) = line
            .split_once("  ")
            .ok_or("Некорректная строка SHA256SUMS.txt")?;
        if !is_sha256(digest)
            || !name.starts_with(|c: char| c.is_ascii_alphanumeric())
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
            || !checked.insert(name.to_ascii_lowercase())
        {
            return Err("Некорректная или повторная строка SHA256SUMS.txt".into());
        }
        let path = directory.join(name);
        if !path.is_file() {
            return Err(format!("Отсутствует файл: {name}"));
        }
        if !hash(&path)?.eq_ignore_ascii_case(digest) {
            return Err(format!("Контрольная сумма не совпадает: {name}"));
        }
        report(&format!("OK: {name}\n"))?;
    }
    if checked.is_empty() {
        return Err("Манифест не содержит файлов".into());
    }
    report(&format!("PASS: проверено файлов: {}.\n", checked.len()))
}

fn windows_tool(name: &str) -> Result<PathBuf, String> {
    let root = std::env::var_os("SystemRoot").ok_or("Не найден каталог Windows (SystemRoot)")?;
    Ok(PathBuf::from(root).join("System32").join(name))
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(crate) fn sha256(path: &Path) -> Result<String, String> {
    let mut command = Command::new(windows_tool("certutil.exe")?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let output = command
        .arg("-hashfile")
        .arg(path)
        .arg("SHA256")
        .output()
        .map_err(|error| format!("Не удалось запустить системную проверку SHA-256: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "Не удалось вычислить SHA-256 для {} ({})",
            path.display(),
            output.status
        ));
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find_map(|line| {
            let digest: String = line
                .chars()
                .filter(|char| !char.is_ascii_whitespace())
                .collect();
            is_sha256(&digest).then_some(digest)
        })
        .ok_or_else(|| {
            format!(
                "Системная проверка не вернула SHA-256 для {}",
                path.display()
            )
        })
}

#[cfg(test)]
mod manifest_tests {
    use super::verify;
    use crate::run_log::create_run_directory;
    use std::fs;

    #[test]
    fn manifest_requires_unique_local_files_and_matching_digests() {
        let root = create_run_directory(&std::env::temp_dir(), "manifest").unwrap();
        let digest = "a".repeat(64);
        fs::write(
            root.join("BUILD-INFO.txt"),
            format!("manifest_sha256={digest}\n"),
        )
        .unwrap();
        fs::write(root.join("tool.exe"), b"fixture").unwrap();

        let check = |contents: &str| {
            fs::write(root.join("SHA256SUMS.txt"), contents).unwrap();
            let mut messages = String::new();
            verify(
                &root,
                |_| Ok(digest.to_uppercase()),
                |message| {
                    messages.push_str(message);
                    Ok(())
                },
            )
            .map(|()| messages)
        };
        let valid = format!("{digest}  tool.exe\n");
        assert_eq!(
            check(&valid).unwrap(),
            "OK: tool.exe\nPASS: проверено файлов: 1.\n"
        );
        for invalid in [
            String::new(),
            format!("{digest}  ../tool.exe"),
            format!("{valid}{digest}  TOOL.EXE"),
            format!("{}  tool.exe", "b".repeat(64)),
        ] {
            assert!(check(&invalid).is_err());
        }
        fs::remove_dir_all(root).unwrap();
    }
}
