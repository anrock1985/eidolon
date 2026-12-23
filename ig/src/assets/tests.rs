use super::*;

#[test]
#[ignore = "Локальная выборка пакетов клиента"]
fn local_assets() {
    let dir = PathBuf::from(std::env::var_os("EIDOLON_GAME").unwrap());
    let app = std::env::temp_dir().join(format!("eidolon-local-{}", std::process::id()));
    fs::create_dir(&app).unwrap();
    let run = || {
        import(&dir, &app, false, &AtomicBool::new(false), |line| {
            println!("{line}");
            Ok(())
        })
    };
    let result = run().and_then(|_| run()).and_then(|_| {
        let catalog = Catalog::open(&app, &dir)?;
        for filter in [
            "skill0462",
            "checkbox_checked",
            "accessory_party_hat_blue_i00",
        ] {
            if let Some(item) = catalog.search(filter, 0)?.first() {
                let pixels = catalog.image(item)?;
                let saved = export(&app, item, &pixels)?;
                assert_eq!(image::open(saved).unwrap().to_rgba8(), pixels);
            }
        }
        for filter in [
            "party",
            "class",
            "skill",
            "icon.utx",
            "l2ui.utx",
            "occupation",
            "profession",
        ] {
            let items = catalog.search(filter, 0)?;
            for item in items.iter().take(3) {
                println!("{} {} {}x{}", item.file, item.name, item.width, item.height);
                assert_eq!(catalog.image(item)?.dimensions(), (item.width, item.height));
            }
        }
        let mut offset = 0;
        loop {
            let items = catalog.search("", offset)?;
            for item in items.iter().take(100) {
                assert_eq!(catalog.image(item)?.dimensions(), (item.width, item.height));
                offset += 1;
            }
            if items.len() <= 100 {
                break;
            }
        }
        println!("decoded={offset}");
        println!("bytes={}", app.join(DB).metadata().unwrap().len());
        Ok(())
    });
    fs::remove_dir_all(&app).unwrap();
    result.unwrap();
}

fn block(format: u8, bytes: &[u8]) -> Texture {
    Texture {
        name: "Icon".into(),
        width: 4,
        height: 4,
        format,
        bytes: bytes.to_vec(),
    }
}

#[test]
fn blocks_preserve_cutouts_explicit_and_interpolated_alpha() {
    let c = [0, 0, 0, 248, 0b00001101, 0, 0, 0];
    let icon = block(3, &c).decode().unwrap();
    assert_eq!(icon.get_pixel(0, 0).0, [255, 0, 0, 255]);
    assert_eq!(icon.get_pixel(1, 0).0, [0, 0, 0, 0]);
    let mut bytes = [0; 16];
    bytes[8..].copy_from_slice(&c);
    bytes[0] = 0x87;
    assert_eq!(block(7, &bytes).decode().unwrap().get_pixel(1, 0)[3], 136);
    bytes[..3].copy_from_slice(&[0, 255, 2 | (7 << 3)]);
    let alpha = block(8, &bytes).decode().unwrap();
    assert_eq!(alpha.get_pixel(0, 0)[3], 51);
    assert_eq!(alpha.get_pixel(1, 0)[3], 255);
    assert!(block(3, &bytes[..7]).decode().is_err());
    assert!(block(0, &bytes).decode().is_err());
    assert!(block(99, &bytes).decode().is_err());
}

// Один экспорт 4 × 4 в несжатом контейнере UE2.
fn fixture(color: u16) -> Vec<u8> {
    let mut data = vec![0; 36];
    data[..4].copy_from_slice(&0x9e2a83c1u32.to_le_bytes());
    data[4] = 123;
    for name in ["None", "Texture", "Sample", "USize", "VSize", "Format"] {
        data.push((name.len() + 1) as u8);
        data.extend(name.as_bytes());
        data.extend([0; 5]);
    }
    let imports = data.len();
    data.extend([0, 0, 0, 0, 0, 0, 1]);
    let offset = data.len();
    data.extend([3, 0x22, 4, 0, 0, 0, 4, 0x22, 4, 0, 0, 0, 5, 1, 3, 0]);
    data.extend([1, 0, 0, 0, 0, 8]);
    data.extend(color.to_le_bytes());
    data.extend([0; 6]);
    data.extend([4, 0, 0, 0, 4, 0, 0, 0, 2, 2]);
    let exports = data.len();
    data.extend([
        0x81,
        0,
        0,
        0,
        0,
        0,
        2,
        0,
        0,
        0,
        0,
        (exports - offset) as u8,
        64 | (offset as u8 & 63),
        (offset >> 6) as u8,
    ]);
    for (i, n) in [6, 36, 1, exports, 1, imports].into_iter().enumerate() {
        data[12 + i * 4..16 + i * 4].copy_from_slice(&(n as u32).to_le_bytes());
    }
    data
}

#[test]
fn incremental_replacement_deletion_failure_and_cancellation() {
    let dir = std::env::temp_dir().join(format!("eidolon-catalog-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let source = dir.join("SysTextures");
    fs::create_dir(&source).unwrap();
    let one = source.join("Icon.UTX");
    let two = source.join("L2UI.utx");
    fs::write(source.join("L2UI_CH2.utx"), [0xff, 0xed, 0xfa, 0xce]).unwrap();
    fs::write(source.join("LineageWeaponsTex.utx"), b"unrelated").unwrap();
    fs::create_dir(dir.join("Textures")).unwrap();
    fs::write(dir.join("Textures/Icon.utx"), b"unrelated").unwrap();
    fs::write(&one, fixture(0xf800)).unwrap();
    fs::write(&two, fixture(0x001f)).unwrap();
    let stop = AtomicBool::new(false);
    let run = |force| import(&dir, &dir, force, &stop, |_| Ok(()));
    run(false).unwrap();
    let get = || {
        let db = Catalog::open(&dir, &dir).unwrap();
        let items = db.search("ICON", 0).unwrap();
        let image = db.image(&items[0]).unwrap();
        (
            image.get_pixel(0, 0).0,
            db.search("Sample", 0).unwrap().len(),
        )
    };
    assert_eq!(get(), ([255, 0, 0, 255], 2));
    assert!(Catalog::open(&dir, &source).is_err());
    let mut progress = Vec::new();
    import(&dir, &dir, false, &stop, |line| {
        progress.push(line.to_owned());
        Ok(())
    })
    .unwrap();
    assert!(progress
        .iter()
        .any(|line| line.contains("без изменений 2, потоков 0")));
    let extra = source.join("ct1Icon.utx");
    assert!(import(&dir, &dir, true, &stop, |_| {
        fs::write(&extra, fixture(0x001f)).unwrap();
        Ok(())
    })
    .unwrap_err()
    .contains("изменились"));
    fs::remove_file(extra).unwrap();
    fs::remove_file(&two).unwrap();
    fs::write(&one, b"invalid").unwrap();
    assert!(run(false).is_err());
    assert_eq!(get(), ([255, 0, 0, 255], 2));
    fs::write(&one, fixture(0x001f)).unwrap();
    assert!(import(&dir, &dir, true, &stop, |_| {
        stop.store(true, Ordering::Release);
        Ok(())
    })
    .is_err());
    assert_eq!(get(), ([255, 0, 0, 255], 2));
    stop.store(false, Ordering::Release);
    run(false).unwrap();
    assert_eq!(get(), ([0, 0, 255, 255], 1));
    let image = RgbaImage::new(32, 32);
    let icon = save_icon(&dir, 24, &image).unwrap();
    assert!(save_icon(&dir, 24, &image).is_err());
    assert!(save_icon(&dir, 80, &image).is_err());
    let item = Item {
        file: "Icon.utx".into(),
        name: "../../escape".into(),
        width: 32,
        height: 32,
    };
    let png = export(&dir, &item, &image).unwrap();
    assert_eq!(png.parent(), Some(dir.as_path()));
    assert_eq!(fs::read(icon).unwrap(), fs::read(png).unwrap());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn legacy_catalog_is_replaced_only_after_success() {
    let dir = std::env::temp_dir().join(format!("eidolon-upgrade-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let source = dir.join("SysTextures");
    fs::create_dir(&source).unwrap();
    let path = dir.join(DB);
    let db = Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE packages(file TEXT PRIMARY KEY,root TEXT,stamp TEXT,skipped INTEGER);
        CREATE TABLE textures(file TEXT,name TEXT,width INTEGER,height INTEGER,format INTEGER,pixels BLOB);
        INSERT INTO textures VALUES('textures/world.utx','world',512,512,5,zeroblob(1048576));").unwrap();
    drop(db);
    let previous = fs::read(&path).unwrap();
    let file = source.join("Icon.utx");
    fs::write(&file, b"broken").unwrap();
    let run = || import(&dir, &dir, false, &AtomicBool::new(false), |_| Ok(()));
    assert!(run().is_err());
    assert_eq!(fs::read(&path).unwrap(), previous);
    fs::write(&file, fixture(0x001f)).unwrap();
    run().unwrap();
    assert!(path.metadata().unwrap().len() < previous.len() as u64 / 4);
    let catalog = Catalog::open(&dir, &dir).unwrap();
    assert_eq!(catalog.search("", 0).unwrap().len(), 1);
    assert!(catalog.search("world", 0).unwrap().is_empty());
    drop(catalog);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn selection_uses_package_and_purpose() {
    assert!(!gui_package("town_map.utx"));
    assert!(!gui_package("lineagenpcstex.utx"));
    assert!(gui_image("icon.utx", "Skill_i.skill0462", 32, 32));
    assert!(gui_image("symbol.utx", "Icon.Adena", 32, 32));
    assert!(!gui_image("symbol.utx", "credit.credit_L2", 64, 64));
    assert!(!gui_image("l2ui.utx", "Radar.MiniMap", 64, 64));
    assert!(!gui_image("l2ui.utx", "FullScreen", 1024, 512));
    assert!(!gui_image("in.utx", "Item_DF_Effect_01", 32, 32));
}
