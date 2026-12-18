use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    // Автономным проверкам не нужен манифест с запросом прав администратора.
    if env::var_os("CARGO_FEATURE_STANDALONE").is_some() {
        return;
    }
    println!("cargo:rerun-if-changed=eidolon.manifest");
    println!("cargo:rerun-if-changed=eidolon.rc");
    println!("cargo:rerun-if-changed=../../docs/branding/eidolon.ico");
    println!("cargo:rerun-if-env-changed=EIDOLON_WINDRES");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let output = PathBuf::from(env::var_os("OUT_DIR").expect("каталог сборки"));
    let msvc = env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    let resource = output.join(if msvc { "eidolon.res" } else { "eidolon.o" });
    let status = if msvc {
        // Манифест с запросом UAC уже входит в .res. Второй от линкера не нужен.
        println!("cargo:rustc-link-arg-bin=lineage2-ig=/MANIFEST:NO");
        Command::new("rc.exe")
            .args(["/nologo", "/fo"])
            .arg(&resource)
            .arg("eidolon.rc")
            .status()
            .expect("не удалось запустить rc.exe из Windows SDK")
    } else {
        let windres =
            env::var_os("EIDOLON_WINDRES").unwrap_or_else(|| "x86_64-w64-mingw32-windres".into());
        Command::new(windres)
            .args([
                "--input",
                "eidolon.rc",
                "--output-format",
                "coff",
                "--output",
            ])
            .arg(&resource)
            .status()
            .expect("не удалось запустить windres")
    };
    assert!(status.success(), "не удалось собрать ресурсы Eidolon");
    println!(
        "cargo:rustc-link-arg-bin=lineage2-ig={}",
        resource.display()
    );
}
