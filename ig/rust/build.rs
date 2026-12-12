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
    println!("cargo:rerun-if-env-changed=EIDOLON_WINDRES");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("каталог проекта"))
            .join("eidolon.manifest");
        println!("cargo:rustc-link-arg-bin=lineage2-ig=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bin=lineage2-ig=/MANIFESTUAC:NO");
        println!(
            "cargo:rustc-link-arg-bin=lineage2-ig=/MANIFESTINPUT:{}",
            manifest.display()
        );
        return;
    }

    let windres =
        env::var_os("EIDOLON_WINDRES").unwrap_or_else(|| "x86_64-w64-mingw32-windres".into());
    let resource =
        PathBuf::from(env::var_os("OUT_DIR").expect("каталог сборки")).join("eidolon-manifest.o");
    let status = Command::new(windres)
        .args([
            "--input",
            "eidolon.rc",
            "--output-format",
            "coff",
            "--output",
        ])
        .arg(&resource)
        .status()
        .expect("не удалось запустить windres для манифеста Eidolon");
    assert!(status.success(), "не удалось собрать манифест Eidolon");
    println!(
        "cargo:rustc-link-arg-bin=lineage2-ig={}",
        resource.display()
    );
}
