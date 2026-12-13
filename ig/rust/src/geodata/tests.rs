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
