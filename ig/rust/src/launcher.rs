#[cfg(windows)]
pub fn show() -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::process::Command;

    const CREATE_NO_WINDOW: u32 = 0x08000000;
    let executable = std::env::current_exe()
        .map_err(|error| format!("ERR-IG-007: не удалось определить путь приложения: {error}"))?;
    let root = std::env::var_os("SystemRoot").ok_or("ERR-IG-007: не найдена папка Windows")?;
    let powershell = PathBuf::from(root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let output = Command::new(powershell)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-STA",
            "-Command",
            "& ([scriptblock]::Create($env:LINEAGE2_IG_UI))",
        ])
        .env("LINEAGE2_IG_EXE", executable)
        .env("LINEAGE2_IG_UI", include_str!("../../go/launcher.ps1"))
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|error| format!("ERR-IG-007: не удалось открыть окно IG: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "ERR-IG-007: окно IG завершилось с ошибкой\n{}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn show() -> Result<(), String> {
    Err("ERR-IG-002: графический запуск клиента доступен на Windows".into())
}
