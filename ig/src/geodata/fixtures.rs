//! Минимальные пакеты UE2 для автономной проверки всей цепочки из клиента.
use super::*;

fn compact(n: usize) -> Vec<u8> {
    let mut bytes = vec![(n & 63) as u8];
    let mut rest = n >> 6;
    if rest != 0 {
        bytes[0] |= 64;
    }
    while rest != 0 {
        let mut b = (rest & 127) as u8;
        rest >>= 7;
        if rest != 0 {
            b |= 128;
        }
        bytes.push(b);
    }
    bytes
}
fn package(names: &[&str], body: Vec<u8>, path: &Path, version: u16) {
    let mut data = vec![0; 36];
    data[..4].copy_from_slice(&0x9e2a83c1u32.to_le_bytes());
    data[4] = 133;
    for name in names {
        data.push((name.len() + 1) as u8);
        data.extend(name.as_bytes());
        data.extend([0; 5]);
    }
    let imports = data.len();
    data.extend([0, 0, 0, 0, 0, 0, 1]);
    // Второй экспорт карты ссылается на модель Wall из отдельного пакета.
    let with_mesh = names.contains(&"StaticMeshActor");
    if with_mesh {
        data.extend([0, 0, 0, 0, 0, 0, 5]);
        data.extend([0, 0, 0, 0, 0, 0, 6]);
        data.extend([0, 0, 0xfd, 0xff, 0xff, 0xff, 7]);
    }
    let offset = data.len();
    data.extend(&body);
    let actor = data.len();
    if with_mesh {
        data.extend([8, 5, 0x84, 0]);
    }
    let exports = data.len();
    data.extend([0x81, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0]);
    data.extend(compact(body.len()));
    data.extend(compact(offset));
    if with_mesh {
        data.extend([0x82, 0, 0, 0, 0, 0, 9, 0, 0, 0, 0, 4]);
        data.extend(compact(actor));
    }
    for (i, n) in [
        names.len(),
        36,
        if with_mesh { 2 } else { 1 },
        exports,
        if with_mesh { 4 } else { 1 },
        imports,
    ]
    .into_iter()
    .enumerate()
    {
        data[12 + i * 4..16 + i * 4].copy_from_slice(&(n as u32).to_le_bytes());
    }
    let mut file: Vec<_> = format!("Lineage2Ver{version}")
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let key = if version == 111 {
        172
    } else {
        path.file_name()
            .unwrap()
            .to_string_lossy()
            .to_lowercase()
            .bytes()
            .fold(0u8, u8::wrapping_add)
    };
    file.extend(data.iter().map(|b| b ^ key));
    fs::write(path, file).unwrap();
}

#[test]
fn client_to_shared_database() {
    let root = crate::run_log::create_run_directory(&std::env::temp_dir(), "ue2").unwrap();
    for dir in ["Maps", "Textures", "StaticMeshes"] {
        fs::create_dir(root.join(dir)).unwrap();
    }
    let mut actor = vec![3, 0x3a, 4];
    for value in [16384.0f32, 16384., -3155.35] {
        actor.extend(value.to_le_bytes());
    }
    actor.push(0);
    package(
        &[
            "None",
            "TerrainInfo",
            "TerrainInfo0",
            "Location",
            "Vector",
            "StaticMeshActor",
            "Building",
            "Wall",
            "StaticMesh",
            "Actor0",
        ],
        actor,
        &root.join("Maps/20_18.unr"),
        111,
    );
    let mut texture = vec![3, 1, 10, 0];
    texture.extend(compact(131072));
    for _ in 0..65536 {
        texture.extend(32768u16.to_le_bytes());
    }
    texture.extend([0; 10]);
    package(
        &["None", "Texture", "20_18", "Format"],
        texture,
        &root.join("Textures/T_20_18.utx"),
        121,
    );
    let mut wall = vec![0; 42];
    wall.push(1);
    wall.extend([0; 10]);
    // Секция объявляет две грани, индексный буфер содержит один треугольник.
    wall.extend([2, 0, 1, 0]);
    wall.extend([0; 25]);
    wall.push(3);
    for point in [
        [16.0f32, 0., -3200.],
        [16., 128., -3200.],
        [16., 0., -3000.],
    ] {
        for coord in point {
            wall.extend(coord.to_le_bytes());
        }
        wall.extend([0; 12]);
    }
    wall.extend([0; 15]);
    wall.extend([3, 0, 0, 1, 0, 2, 0]);
    let model = root.join("StaticMeshes/Building.usx");
    package(&["None", "StaticMesh", "wall"], wall, &model, 121);
    let release = root.join("v1");
    prepare_client(&release, &root, false, |_, _| Ok(false), |_| Ok(())).unwrap();
    let cache = directory(&release).unwrap().join(NAME);
    let db = open(&cache).unwrap();
    assert_eq!(validate(&db).unwrap(), 1);
    assert!(super::cache::check_game(&db, &root.join("Maps")).is_err());
    drop(db);
    let mut messages = Vec::new();
    prepare_client(
        &root.join("v2"),
        &root,
        false,
        |_, _| Ok(false),
        |line| {
            messages.push(line.to_owned());
            Ok(())
        },
    )
    .unwrap();
    assert!(messages.last().unwrap().contains("актуальна"));
    assert!(!messages.iter().any(|line| line.contains("geodata_workers")));
    let original_cache = fs::read(&cache).unwrap();
    let texture = root.join("Textures/other.utx");
    fs::write(&texture, [0]).unwrap();
    let mut rebuilt = false;
    prepare_client(
        &release,
        &root,
        false,
        |_, _| Ok(false),
        |line| {
            rebuilt |= line.contains("geodata_workers");
            Ok(())
        },
    )
    .unwrap();
    assert!(rebuilt);
    assert_ne!(fs::read(&cache).unwrap(), original_cache);
    let last_good = fs::read(&cache).unwrap();
    assert!(prepare_client(
        &release,
        &root,
        true,
        |_, _| Ok(false),
        |line| {
            if line.contains("geodata_workers") {
                fs::write(&texture, [0, 1]).unwrap();
            }
            Ok(())
        }
    )
    .is_err());
    assert_eq!(fs::read(&cache).unwrap(), last_good);
    assert_eq!(directory(&release).unwrap().join(NAME), cache);

    let target = root.join("shared").join(NAME);
    let started = Instant::now();
    build(&root, &target, "", |msg| {
        eprintln!("{msg}");
        Ok(())
    })
    .unwrap();
    eprintln!("synthetic {:?}", started.elapsed());
    fs::write(
        root.join("eidolon-geodata.path"),
        target.parent().unwrap().to_str().unwrap(),
    )
    .unwrap();
    for version in ["v1", "v2"] {
        let (_, db) = database(&root.join(version)).unwrap().unwrap();
        let data = read(&db, 20, 18).unwrap().unwrap();
        // Стена разделяет первые две ячейки по оси X. В обе стороны
        // переход закрыт, последняя ячейка региона остаётся плоской.
        assert_eq!(data[0], 1);
        assert_eq!(data[1] & 1, 0);
        assert_eq!(data[17] & 2, 0);
        assert!(data.ends_with(&[0, 0xd8, 0xf3]));
        let mut nav = crate::navigation::Navigator::from_database(&target, db);
        assert!(nav.covers([8, 8, -3112]).unwrap());
    }
    // У второй карты нет пакета высот. Отказ от публикации сохраняет
    // прежний файл, подтверждение при retry сохраняет сведения о пропуске.
    fs::copy(root.join("Maps/20_18.unr"), root.join("Maps/20_19.unr")).unwrap();
    prepare_client(
        &release,
        &root,
        false,
        |ready, missing| {
            assert_eq!((ready, missing), (1, "20_19"));
            Ok(true)
        },
        |_| Ok(()),
    )
    .unwrap();
    let mut warned = false;
    prepare_client(
        &release,
        &root,
        false,
        |_, _| panic!("Лишнее подтверждение"),
        |line| {
            warned |= line.contains("20_19");
            Ok(())
        },
    )
    .unwrap();
    assert!(warned);
    let original = fs::read(&target).unwrap();
    assert!(build_with_confirmation(
        &root,
        &target,
        "",
        |_| Ok(()),
        |count, missing| {
            assert_eq!((count, missing), (1, "20_19"));
            Ok(false)
        }
    )
    .is_err());
    assert_eq!(fs::read(&target).unwrap(), original);
    build_with_confirmation(&root, &target, "retry", |_| Ok(()), |_, _| Ok(true)).unwrap();
    assert!(target.with_extension("partial").exists());
    let partial_map = open(&target).unwrap();
    assert_eq!(
        partial_map
            .query_row("SELECT regions FROM omissions", [], |row| row
                .get::<_, String>(0))
            .unwrap(),
        "20_19"
    );
    assert!(read(&partial_map, 20, 19).unwrap().is_none());
    drop(partial_map);
    // Пакет присутствует, но испорчен. Подтверждение недоступно.
    fs::write(root.join("Textures/T_20_19.utx"), [0, 1]).unwrap();
    assert!(build_with_confirmation(
        &root,
        &target,
        "retry",
        |_| Ok(()),
        |_, _| panic!("Повреждённую карту нельзя исключить")
    )
    .is_err());
    fs::write(model, [0, 1]).unwrap();
    assert!(build(&root, &target, "", |_| Ok(())).is_err());
    assert_eq!(validate(&open(&target).unwrap()).unwrap(), 1);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn mesh_floor_and_wall_affect_distinct_levels() {
    let render = |width| {
        let start = Instant::now();
        let mut grid = geometry::Grid::new();
        grid.add(
            [[0., 0., -2900.], [1024., 0., -2900.], [0., 1024., -2900.]],
            false,
        )
        .unwrap();
        grid.add(
            [[16., 0., -3150.], [16., 128., -3150.], [16., 0., -3000.]],
            false,
        )
        .unwrap();
        let data = grid
            .render(
                &geometry::Terrain {
                    origin: [16384., 16384., -3155.35],
                    scale: [128., 128., 64.],
                    samples: vec![32768; 65536],
                },
                width,
            )
            .unwrap();
        eprintln!("render threads={width} elapsed={:?}", start.elapsed());
        data
    };
    let data = render(1);
    assert!(data == render(7));
    assert_eq!(&data[..2], &[2, 2]);
    assert_eq!(data[2] & 1, 1);
    assert_eq!(data[4] & 1, 0);
}
