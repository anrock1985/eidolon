use super::*;
#[test]
fn round_trip() {
    let root = crate::run_log::create_run_directory(&std::env::temp_dir(), "geodata").unwrap();
    let release = root.join("version");
    let path = root.join("data").join(NAME);
    let mut raw = vec![2];
    for _ in 0..64 {
        raw.extend([2, 0xff, 0xff, 0x04, 0x80]);
    }
    raw.push(1);
    raw.extend(0..128);
    for i in 2..65536 {
        raw.extend([0, i as u8, 0xf0]);
    }
    let file = root.join("17_22.l2j");
    fs::write(&file, &raw).unwrap();
    build(&root, &path, "17_22", |_| Ok(())).unwrap();
    assert!(build(&root, &path, "17_22 18_22", |_| Ok(())).is_err());
    let mut legacy = crate::navigation::Navigator::new(&root);
    let mut tiled = crate::navigation::Navigator::new(&path);
    tiled.database = Some(open(&path).unwrap());
    for x in 0..8 {
        for y in 0..8 {
            let point = [-98304 + x * 4096 + 8, 131072 + y * 4096 + 8, -4096];
            assert!(tiled.covers(point).unwrap());
            assert_eq!(
                legacy.can_walk(point, point).unwrap(),
                tiled.can_walk(point, point).unwrap()
            );
        }
    }
    drop(tiled);
    fs::write(file, [2, 0]).unwrap();
    assert!(build(&root, &path, "", |_| Ok(())).is_err());
    let (_, db) = database(&release).unwrap().unwrap();
    assert_eq!(read(&db, 17, 22).unwrap().unwrap(), raw);
    assert!(read(&db, 17, 21).unwrap().is_none());
    drop(db);
    let db = Connection::open(path).unwrap();
    db.execute(
        "UPDATE tiles SET crc=crc+1 WHERE id=?1",
        [key((17, 22)) * 64],
    )
    .unwrap();
    assert!(read_tile(&db, key((17, 22)) * 64).is_err());
    db.execute(
        "UPDATE tiles SET crc=crc-1 WHERE id=?1",
        [key((17, 22)) * 64],
    )
    .unwrap();
    db.execute("UPDATE regions SET crc=0", []).unwrap();
    assert!(read(&db, 17, 22).is_err());
    drop(db);
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn retry_only_failed_regions() {
    let root = crate::run_log::create_run_directory(&std::env::temp_dir(), "retry").unwrap();
    let target = root.join(NAME);
    let valid = vec![0; 65536 * 3];
    fs::write(root.join("17_22.l2j"), &valid).unwrap();
    build(&root, &target, "17_22", |_| Ok(())).unwrap();
    let original = fs::read(&target).unwrap();
    fs::write(root.join("16_10.l2j"), [2]).unwrap();
    fs::write(root.join("18_22.l2j"), [2]).unwrap();
    let mut messages = Vec::new();
    assert!(build(&root, &target, "", |line| {
        messages.push(line.to_owned());
        Ok(())
    })
    .is_err());
    assert_eq!(
        messages
            .iter()
            .filter(|line| line.contains("event=region_failed"))
            .count(),
        2
    );
    assert_eq!(fs::read(&target).unwrap(), original);
    let partial = target.with_extension("partial");
    assert!(partial.exists());
    assert!(open(&partial).is_err());
    let other = root.join("other");
    fs::create_dir(&other).unwrap();
    fs::write(other.join("17_22.l2j"), &valid).unwrap();
    assert!(build(&other, &target, "retry", |_| Ok(())).is_err());
    fs::write(root.join("16_10.l2j"), &valid).unwrap();
    assert!(build(&root, &target, "retry", |_| Ok(())).is_err());
    assert_eq!(fs::read(&target).unwrap(), original);
    fs::write(root.join("18_22.l2j"), &valid).unwrap();
    messages.clear();
    build(&root, &target, "retry", |line| {
        messages.push(line.to_owned());
        Ok(())
    })
    .unwrap();
    assert_eq!(
        messages
            .iter()
            .filter(|line| line.contains(" crc="))
            .count(),
        1
    );
    assert_eq!(validate(&open(&target).unwrap()).unwrap(), 3);
    assert!(!partial.exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
#[ignore = "нужна папка .l2j"]
fn corpus() {
    let Some(source) = std::env::var_os("EIDOLON_ENCODER_SAMPLE") else {
        return;
    };
    let root = crate::run_log::create_run_directory(&std::env::temp_dir(), "corpus").unwrap();
    let path = root.join(NAME);
    let start = Instant::now();
    build(Path::new(&source), &path, "", |_| Ok(())).unwrap();
    eprintln!(
        "encode {:?}, bytes {}",
        start.elapsed(),
        fs::metadata(&path).unwrap().len()
    );
    let db = open(&path).unwrap();
    let start = Instant::now();
    for ((x, y), file) in sources(Path::new(&source)).unwrap().1 {
        assert!(read(&db, x.into(), y.into()).unwrap().unwrap() == fs::read(file).unwrap());
    }
    eprintln!("read and compare {:?}", start.elapsed());
    drop(db);
    fs::remove_dir_all(root).unwrap();
}

// Сравнение логических слоёв независимо от типа блока и сжатия SQLite.
#[derive(Default)]
struct Comparison {
    cells: usize,
    equal: usize,
    different_counts: usize,
    city: usize,
    city_equal: usize,
    street: usize,
    street_equal: usize,
}

fn block(r: &mut package::Reader<'_>, cells: &mut [Vec<i32>]) -> Result<()> {
    let kind = r.byte()?;
    let flat = if kind == 0 {
        Some((i32::from(r.word()? as i16) << 4) | 15)
    } else {
        None
    };
    for layers in cells {
        layers.clear();
        if let Some(value) = flat {
            layers.push(value);
            continue;
        }
        let count = match kind {
            1 => 1,
            2 => r.byte()?,
            _ => return Err("Неизвестный блок".into()),
        };
        for _ in 0..count {
            let word = i32::from(r.word()? as i16);
            layers.push(((word >> 4) << 7) | (word & 15));
        }
    }
    Ok(())
}

impl Comparison {
    fn compare(&mut self, region: Region, generated: &[u8], reference: &[u8]) -> Result<()> {
        let mut a = package::Reader(generated);
        let mut b = package::Reader(reference);
        let mut actual = vec![Vec::new(); 64];
        let mut expected = vec![Vec::new(); 64];
        for index in 0..65536i32 {
            block(&mut a, &mut actual)?;
            block(&mut b, &mut expected)?;
            for (cell, (left, right)) in actual.iter().zip(&expected).enumerate() {
                self.cells += 1;
                self.equal += usize::from(left == right);
                self.different_counts += usize::from(left.len() != right.len());
                if region != (17, 22) {
                    continue;
                }
                let x = -98304 + (index / 256 * 8 + cell as i32 / 8) * 16 + 8 + 82000;
                let y = 131072 + (index % 256 * 8 + cell as i32 % 8) * 16 + 8 - 151000;
                if x * x + y * y > 4096 * 4096 {
                    continue;
                }
                self.city += 1;
                self.city_equal += usize::from(left == right);
                let mut street = right.iter().filter(|v| ((*v >> 4i32) + 3120i32).abs() < 96);
                if street.clone().next().is_some() {
                    self.street += 1;
                    self.street_equal += usize::from(street.any(|v| left.contains(v)));
                }
            }
        }
        assert!(a.0.is_empty() && b.0.is_empty());
        Ok(())
    }
}

#[test]
#[ignore = "нужен клиент Interlude с картой 17_22"]
fn guild_threshold_of_0_2_58() {
    let client = std::env::var_os("EIDOLON_CLIENT_SAMPLE").unwrap();
    let root =
        crate::run_log::create_run_directory(&std::env::temp_dir(), "guild-threshold").unwrap();
    let path = root.join(NAME);
    build(Path::new(&client), &path, "17_22", |_| Ok(())).unwrap();
    let mut nav = crate::navigation::Navigator::new(&path);
    nav.database = Some(open(&path).unwrap());
    // В пунктах 5 и 7 карта возврата города не строится.
    let mut straight = vec![[-80776, 150616, -3032]];
    let street_start = [-80776, 150824, -3024];
    nav.align_corridors(street_start, &mut straight, &mut |_| Ok(()))
        .unwrap();
    assert!(straight.len() >= 3, "{straight:?}");
    assert!(nav
        .begin_leg(street_start, straight[0], Some(straight[1]))
        .unwrap());
    nav.reset_obstacles();
    let position = [-84625, 150218, -3127];
    let back = [-84600, 150257, -3129];
    let login = [-84632, 150216, -3120];
    let bounds = crate::navigation::CityBounds {
        center: [-82000, 151000],
        radius: 4096,
    };
    let temple = [-80792, 150920, -3040];
    let street = [-84347, 152491, -3178];
    let previous = [-84557, 152568, -3178];
    // Оба старта 0.2.75 и потеря слоя после поворота на шаге 60.
    for start in [
        [-84296, 152472, -3168],
        [-84216, 152536, -3168],
        [-84317, 152536, -3178],
    ] {
        assert_eq!(nav.nearest_height(start).unwrap(), Some(-3360));
        let exit = nav.threshold_start(start, bounds).unwrap().unwrap();
        assert_eq!(exit, [start[0], 152632, start[2]]);
        assert!(nav.has_start_layer(exit).unwrap());
    }
    assert!(!nav.has_start_layer(temple).unwrap());
    let exit = nav
        .threshold_start(temple, bounds)
        .unwrap()
        .expect("выход с порога храма");
    assert_eq!(exit, [-80792, 150952, -3032]);
    nav.record_probe(temple, exit, true);
    assert!(nav
        .threshold_start([temple[0], temple[1], -2700], bounds)
        .unwrap()
        .is_none());
    assert!(nav.has_start_layer(exit).unwrap());
    assert!(exit[2].abs_diff(temple[2]) <= 32);
    nav.update_actors(std::iter::once(exit));
    assert_ne!(nav.threshold_start(temple, bounds).unwrap(), Some(exit));
    nav.update_actors(std::iter::empty());
    assert!(!nav.has_start_layer(login).unwrap());
    let probe = nav.threshold_start(login, bounds).unwrap().unwrap();
    assert!(nav.has_start_layer(probe).unwrap());
    assert!(nav.threshold_start(probe, bounds).unwrap().is_none());
    nav.update_actors(std::iter::once(probe));
    assert_ne!(nav.threshold_start(login, bounds).unwrap(), Some(probe));
    nav.update_actors(std::iter::empty());
    let sectors = nav
        .city_sectors(
            [-83976, 150920, -3120],
            crate::navigation::CityBounds {
                center: [-82000, 151000],
                radius: 4096,
            },
        )
        .unwrap();
    use crate::navigation::Route;
    let lost = [-84317, 152536, -3178];
    let exit = nav.threshold_start(lost, bounds).unwrap().unwrap();
    assert_eq!(exit, [-84317, 152632, -3178]);
    assert!(nav.on_city_floor(exit).unwrap());
    assert_eq!(nav.nearest_height(street).unwrap(), Some(-3360));
    assert!(!nav.has_start_layer(street).unwrap());
    assert!(nav.can_reverse_trace(street, previous).unwrap());
    nav.update_actors(std::iter::once([-84450, 152529, -3178]));
    assert!(!nav.can_reverse_trace(street, previous).unwrap());
    nav.update_actors(std::iter::empty());
    // Три пропуска no_matching_layer в обходе 0.2.62.
    let visitor = [-81858, 153867, -3178];
    let vendors = [
        [-81857, 153545, -3171],
        [-81913, 153545, -3171],
        [-81966, 153547, -3170],
    ];
    for vendor in vendors {
        nav.reset_obstacles();
        nav.update_actors(vendors.into_iter().filter(|other| *other != vendor));
        assert_eq!(nav.route(visitor, vendor, 80).unwrap(), Route::Unreachable);
        let Route::Found(path) = nav.dialog_approach(visitor, vendor, false).unwrap() else {
            panic!("Нет места для разговора с {vendor:?}");
        };
        let stand = *path.last().unwrap();
        assert!(nav.can_request_dialog(stand, vendor).unwrap(), "{stand:?}");
        assert!(!nav.can_request_dialog(visitor, vendor).unwrap());
        assert!(nav.has_passages());
        let Route::Found(retry) = nav.dialog_approach(stand, vendor, true).unwrap() else {
            panic!("Нет второй точки для {vendor:?}");
        };
        let other = *retry.last().unwrap();
        assert_ne!(stand, other);
        assert!(nav.can_request_dialog(other, vendor).unwrap());
    }
    nav.update_actors(std::iter::empty());
    nav.reset_obstacles();
    let from = [-80721, 150839, -3033];
    let actual = [-80770, 150868, -3035];
    let mut through = vec![[-80776, 151064, -3032]];
    nav.align_corridors([-80776, 150840, -3024], &mut through, &mut |_| Ok(()))
        .unwrap();
    assert!(through.len() >= 3, "{through:?}");
    nav.observe_corridor(through[0], [-80780, 150877, -3035], true, &mut |_| Ok(()))
        .unwrap();
    nav.observe_corridor(through[1], [-80780, 150972, -3044], true, &mut |_| Ok(()))
        .unwrap();
    nav.reset_obstacles();
    let mut trace = vec![[-80776, 151064, -3032]];
    nav.align_corridors([-80776, 150840, -3024], &mut trace, &mut |_| Ok(()))
        .unwrap();
    assert_eq!(trace[0], [-80780, 150877, -3035]);
    assert!(!nav.aligned_for_turn(actual, trace[0]));
    assert!(nav.within_corridor(from, trace[0], actual).unwrap());
    assert!(nav.can_enter_corridor(actual, trace[0], trace[1]).unwrap());
    nav.update_actors(std::iter::once([-80776, 150920, -3040]));
    assert!(!nav.can_enter_corridor(actual, trace[0], trace[1]).unwrap());
    nav.update_actors(std::iter::empty());
    nav.reset_obstacles();
    // В 0.2.61 разрыв дальше по пути отключал выравнивание на южном входе.
    let start = [-79854, 151558, -3044];
    let aren = [-80324, 150762, -3039];
    let crate::navigation::Route::Found(mut mixed) = nav
        .route_with_passages(start, aren, 80, &mut |_| Ok(()))
        .unwrap()
    else {
        panic!("нет маршрута к Aren")
    };
    let landing = [-80296, 150840, -3024];
    assert!(nav.has_passages(), "{mixed:?}");
    nav.align_corridors(start, &mut mixed, &mut |_| Ok(()))
        .unwrap();
    assert!(
        mixed.iter().any(|&point| nav.corridor_point(point)),
        "{mixed:?}"
    );
    assert!(
        mixed
            .windows(2)
            .any(|pair| pair[0] == [-80440, 150840, -3024] && pair[1] == landing),
        "{mixed:?}"
    );
    let lost = [-80797, 150915, -3035];
    let entry = mixed
        .iter()
        .position(|&point| nav.corridor_point(point))
        .unwrap();
    assert!(nav
        .begin_leg(mixed[entry - 1], mixed[entry], Some(mixed[entry + 1]))
        .unwrap());
    assert!(nav
        .turn_extension(mixed[entry - 1], mixed[entry], mixed[entry + 1], None, 128)
        .unwrap()
        .is_none());
    assert!(nav
        .begin_leg(mixed[entry], mixed[entry + 1], Some(mixed[entry + 2]))
        .unwrap());
    assert!(!nav.aligned_for_turn(
        [mixed[entry][0] + 12, mixed[entry][1], mixed[entry][2]],
        mixed[entry]
    ));
    assert!(nav.aligned_for_turn(mixed[entry], mixed[entry]));
    let temple_back = [-80802, 150940, -3044];
    assert!(!nav.has_start_layer(lost).unwrap());
    assert!(nav.can_reverse_gap(lost, temple_back).unwrap());
    assert!(!nav.can_reverse_gap(lost, [-80772, 150957, -3044]).unwrap());
    nav.update_actors(std::iter::once(temple_back));
    assert!(!nav.can_reverse_gap(lost, temple_back).unwrap());
    nav.update_actors(std::iter::empty());
    let east = nav
        .local_choice(
            [-79614, 150681, -3041],
            &[(1, [-79557, 150982, -3043]), (2, [-79256, 150676, -3043])],
        )
        .unwrap();
    assert_eq!(east.unwrap().id, 1);
    nav.reset_obstacles();
    // В храме NPC за стеной ближе по прямой, но для него надо выйти наружу.
    let inside = [-80514, 150341, -3044];
    let street = [-80430, 150694, -3040];
    let local = [-80685, 149807, -3040];
    let candidates = [(1, street), (2, local)];
    let choice = nav.local_choice(inside, &candidates).unwrap().unwrap();
    assert_eq!(choice.id, 2);
    assert_eq!(choice.crossings, 0);
    let mut path = vec![[-80776, 150776, -3024], [-80728, 149896, -3032]];
    let entrance = [-80753, 150777, -3035];
    nav.align_corridors(entrance, &mut path, &mut |_| Ok(()))
        .unwrap();
    assert!(path.len() > 2, "{path:?}");
    assert!(path[1][1] >= 150680 && path[1][1] < 150744, "{path:?}");
    assert_eq!(path[1][0], -80776);
    assert_eq!(path.last(), Some(&[-80728, 149896, -3032]));
    let mut previous = entrance;
    for &point in &path {
        assert!(
            nav.can_walk(previous, point).unwrap(),
            "{previous:?} -> {point:?}"
        );
        previous = point;
    }
    let mut trace = Vec::new();
    let mut log = |line: &str| {
        trace.push(line.to_owned());
        Ok(())
    };
    assert_eq!(nav.realign(entrance, &path).unwrap().unwrap(), path);
    nav.observe_corridor(path[0], path[0], true, &mut log)
        .unwrap();
    nav.observe_corridor(path[1], path[1], true, &mut log)
        .unwrap();
    nav.reset_obstacles();
    let mut reverse = vec![path[0]];
    nav.align_corridors(path[1], &mut reverse, &mut log)
        .unwrap();
    assert!(
        trace.iter().any(|line| line.contains("known=true"))
            && trace.iter().any(|line| line.contains("reused=true")),
        "{trace:?}"
    );
    let mut regular = vec![
        [-80728, 150808, -3016],
        [-80776, 150760, -3024],
        [-80712, 149864, -3032],
    ];
    nav.align_corridors([-80440, 150840, -3024], &mut regular, &mut |_| Ok(()))
        .unwrap();
    assert!(
        regular.contains(&path[0]) && regular.contains(&path[1]),
        "{regular:?}"
    );
    nav.observe_corridor(path[1], entrance, false, &mut |_| Ok(()))
        .unwrap();
    nav.reset_obstacles();
    let mut retry = vec![
        [-80744, 150760, -3024],
        [-80776, 150760, -3024],
        [-80776, 149832, -3032],
    ];
    let mut log = Vec::new();
    nav.align_corridors([-80749, 150779, -3035], &mut retry, &mut |event| {
        log.push(event.to_owned());
        Ok(())
    })
    .unwrap();
    assert!(
        log.iter()
            .any(|line| line.contains("route_corridor_group candidates=2"))
            && retry[0][0] == -80824,
        "{retry:?} {log:?}"
    );
    assert_ne!(retry[0], [-80744, 150760, -3024]);
    nav.reset_obstacles();
    let detour_start = [-80749, 150779, -3035];
    let crate::navigation::Route::Found(mut detour) = nav
        .route(detour_start, [-80752, 149776, -3044], 80)
        .unwrap()
    else {
        panic!("нет обхода")
    };
    nav.align_corridors(detour_start, &mut detour, &mut |_| Ok(()))
        .unwrap();
    assert!(detour.iter().any(|point| point[0] == -80824), "{detour:?}");
    nav.update_actors([[-80776, 150744, -3024], [-80824, 150744, -3024]].into_iter());
    let mut occupied = vec![path[0], path[1]];
    let mut events = Vec::new();
    nav.align_corridors(entrance, &mut occupied, &mut |event| {
        events.push(event.to_string());
        Ok(())
    })
    .unwrap();
    assert!(events.is_empty());
    nav.update_actors(std::iter::empty());
    nav.reset_obstacles();
    let from = [-84807, 149774, -3129];
    let pivot = [-84808, 150264, -3112];
    let next = [-84664, 150440, -3112];
    let end = nav
        .turn_extension(from, pivot, next, None, 96)
        .unwrap()
        .unwrap();
    assert!(end[1] > pivot[1]);
    assert!(nav.can_walk(from, end).unwrap());
    assert!(nav.can_merge(end, next).unwrap());
    // У разрыва пола вместо открытой улицы запас хода недопустим.
    assert_eq!(
        nav.turn_extension(
            [-84664, 149921, -3127],
            [-84648, 149752, -3112],
            [-84648, 149704, -3112],
            None,
            96
        )
        .unwrap(),
        None
    );
    assert!(!sectors.contains(&[-84648, 149736, -3240]));
    let sector = [-84472, 150440, -3112];
    let crate::navigation::Route::Found(path) = nav
        .route(
            [-84807, 149774, -3129],
            sector,
            crate::navigation::SECTOR_RADIUS,
        )
        .unwrap()
    else {
        panic!("Нет пути после выхода из гильдии")
    };
    assert!(
        crate::world::distance_squared(*path.last().unwrap(), sector) <= 176 * 176,
        "{path:?}"
    );
    assert!(!nav.has_start_layer(position).unwrap());
    assert!(!nav
        .can_retrace_threshold(position, [-84604, 150237, -3127])
        .unwrap());
    assert!(nav.has_start_layer(back).unwrap());
    assert!(nav.can_retrace_threshold(position, back).unwrap());
    assert!(matches!(
        nav.route_with_passages(
            back,
            [-84472, 150440, -3112],
            crate::navigation::SECTOR_RADIUS,
            &mut |_| Ok(())
        )
        .unwrap(),
        crate::navigation::Route::Found(_)
    ));
    nav.update_actors(std::iter::once(back));
    assert!(!nav.can_retrace_threshold(position, back).unwrap());
    nav.update_actors(std::iter::empty());
    nav.reset_obstacles();
    let wall = [-81080, 149032, -3032];
    let stopped = [-81102, 149049, -3099];
    assert!(nav.failed_transition(stopped, wall).unwrap().is_some());
    assert!(nav.failed_transition(stopped, wall).unwrap().is_some());
    let crate::navigation::Route::Found(detour) = nav
        .route_with_passages(
            [-81201, 149015, -3104],
            [-80664, 149256, -3032],
            crate::navigation::SECTOR_RADIUS,
            &mut |_| Ok(()),
        )
        .unwrap()
    else {
        panic!("нет обхода стены")
    };
    assert!(!detour.contains(&wall), "{detour:?}");
    drop(nav);
    fs::remove_dir_all(&root).unwrap();
}

#[test]
#[ignore = "нужны клиент Interlude и контрольный набор L2J"]
fn compare_client_to_l2j() {
    let Some(client) = std::env::var_os("EIDOLON_CLIENT_SAMPLE") else {
        return;
    };
    let reference = std::env::var_os("EIDOLON_ENCODER_SAMPLE").expect("Укажите контрольные L2J");
    let root =
        crate::run_log::create_run_directory(&std::env::temp_dir(), "compare-client").unwrap();
    let target = root.join(NAME);
    let start = Instant::now();
    build_with_confirmation(
        Path::new(&client),
        &target,
        "",
        |msg| {
            if msg.starts_with("event=") {
                eprintln!("{msg}");
            }
            Ok(())
        },
        |count, missing| {
            assert_eq!(count, 151);
            assert_eq!(missing, "19_11 20_11");
            Ok(true)
        },
    )
    .unwrap();
    eprintln!(
        "client elapsed={:?} bytes={}",
        start.elapsed(),
        fs::metadata(&target).unwrap().len()
    );
    let db = open(&target).unwrap();
    assert_eq!(validate(&db).unwrap(), 151);
    assert!(read(&db, 19, 11).unwrap().is_none());
    assert!(read(&db, 20, 11).unwrap().is_none());
    let mut total = Comparison::default();
    let mut exact = 0;
    let (client_input, files) = sources(Path::new(&reference)).unwrap();
    assert!(!client_input);
    assert_eq!(files.len(), 151);
    for (id, file) in files {
        let data = read(&db, id.0.into(), id.1.into()).unwrap().unwrap();
        let base = fs::read(file).unwrap();
        exact += usize::from(data == base);
        let before = total.equal;
        total.compare(id, &data, &base).unwrap();
        eprintln!(
            "comparison {}_{} equal={}",
            id.0,
            id.1,
            total.equal - before
        );
    }
    eprintln!(
        "exact_regions={exact} equal={}/{} different_counts={} city={}/{} street={}/{}",
        total.equal,
        total.cells,
        total.different_counts,
        total.city_equal,
        total.city,
        total.street_equal,
        total.street
    );
    assert!(total.city_equal * 1000 >= total.city * 998);
    assert!(total.street > 150000);
    assert_eq!(total.street, total.street_equal);
    assert!(total.equal * 1000 >= total.cells * 999);
    let mut tiled = crate::navigation::Navigator::new(&target);
    tiled.database = Some(db);
    check_narrow_exit(tiled);
    check_narrow_exit(crate::navigation::Navigator::new(reference));
    fs::remove_dir_all(root).unwrap();
}

fn check_narrow_exit(mut nav: crate::navigation::Navigator) {
    let sectors = nav
        .city_sectors(
            [-83992, 150984, -3120],
            crate::navigation::CityBounds {
                center: [-82000, 151000],
                radius: 4096,
            },
        )
        .unwrap();
    assert!(!sectors.contains(&[-84440, 151704, -3360]));
    // Первый свежий отчёт после коррекции на шаге 38 ещё лежит на улице.
    let start = [-84819, 151965, -3129];
    let goal = [-85019, 152887, -3178];
    assert!(!nav.record_stall([-84832, 151994, -3129]).unwrap());
    nav.reset_obstacles();
    assert!(nav.record_stall([-84819, 151965, -3129]).unwrap());
    nav.reset_obstacles();
    let crate::navigation::Route::Found(points) = nav
        .route_with_passages(start, goal, 80, &mut |event| {
            eprintln!("{event}");
            Ok(())
        })
        .unwrap()
    else {
        panic!("Нет выхода из прохода")
    };
    assert!(
        points.first().is_some_and(|p| p[1] < start[1]),
        "{points:?}"
    );
    assert!(points.iter().all(|p| p[2] >= -3258), "{points:?}");
    // На соседней клетке открытого обратного ребра уже нет.
    // Штраф не должен закрыть оставшийся выход.
    let trapped = [-84814, 151945, -3129];
    assert!(matches!(
        nav.route(trapped, goal, 80).unwrap(),
        crate::navigation::Route::Found(_)
    ));
}
