//! Ресурсы строк списка. Отрисовка не обращается к диску.
use crate::assets::{Catalog, Item};
use image::{ImageFormat, ImageReader, Limits, RgbaImage};
use std::cell::LazyCell;
use std::collections::BTreeMap;
use std::io::{BufReader, Read};
use std::path::Path;
use std::sync::RwLock;

static CLASSES: RwLock<BTreeMap<u8, RgbaImage>> = RwLock::new(BTreeMap::new());

fn decode(bytes: &[u8], format: ImageFormat) -> Option<RgbaImage> {
    let mut reader = ImageReader::with_format(std::io::Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(256);
    limits.max_image_height = Some(256);
    limits.max_alloc = Some(4 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().ok()?;
    if image.width() != image.height() || !(16..=256).contains(&image.width()) {
        return None;
    }
    Some(
        image
            .resize_exact(16, 16, image::imageops::FilterType::Triangle)
            .into_rgba8(),
    )
}

// Альтернативное оформление InterludeClassicInterface. Значок умения может быть общим
// для нескольких профессий, поэтому по нему нельзя определять класс персонажа.
fn skill_id(class: u8) -> Option<u16> {
    Some(match class {
        1 | 2 | 88 => 1,
        0 | 18 | 31 | 44 => 3,
        7 | 22 | 35 => 16,
        8 | 23 | 36 | 93 | 101 | 108 => 30,
        4 | 5 | 6 | 90 | 91 => 92,
        9 | 24 | 37 | 92 | 102 | 109 => 101,
        19 | 20 | 32 | 33 | 99 | 106 => 153,
        56 | 57 | 118 => 172,
        45 | 46 | 113 => 176,
        53 | 54 | 55 | 117 => 254,
        21 | 100 => 267,
        34 | 107 => 276,
        47 | 48 | 114 => 284,
        3 | 89 => 452,
        49 | 50 => 1001,
        29 | 30 => 1013,
        42 | 43 | 112 => 1059,
        15 | 17 | 98 => 1062,
        10 | 25 | 38 => 1177,
        16 | 97 => 1218,
        11 | 12 | 94 => 1230,
        26 | 27 | 103 => 1235,
        39 | 40 | 110 => 1239,
        13 | 95 => 1263,
        14 | 96 => 1331,
        28 | 104 => 1332,
        41 | 111 => 1333,
        105 => 1355,
        52 | 116 => 1363,
        51 | 115 => 1414,
        _ => return None,
    })
}

fn imported_icon(catalog: &Catalog, class: u8) -> Option<RgbaImage> {
    let skill = skill_id(class)?;
    let texture = catalog
        .image(&Item {
            file: "systextures/icon.utx".into(),
            name: format!("skill_i.skill{skill:04}"),
            width: 32,
            height: 32,
        })
        .ok()?;
    Some(image::imageops::resize(
        &texture,
        16,
        16,
        image::imageops::FilterType::Triangle,
    ))
}

#[cfg(windows)]
pub(super) fn load(app: &Path, active: u128) -> (usize, usize) {
    refresh(&app.join("icons/classes"), active, || {
        let root = crate::release_login::client_path::game().ok()?;
        Catalog::open(app, &root).ok()
    })
}

fn refresh(
    directory: &Path,
    active: u128,
    open: impl FnOnce() -> Option<Catalog>,
) -> (usize, usize) {
    let catalog = LazyCell::new(open);
    let mut invalid = 0;
    let mut icons = CLASSES.write().unwrap();
    icons.retain(|id, _| active & (1u128 << id) != 0);
    for id in (0..=118u8)
        .filter(|id| active & (1u128 << id) != 0 && super::profession::find((*id).into()).is_some())
    {
        if icons.contains_key(&id) {
            continue;
        }
        for (extension, format) in [("png", ImageFormat::Png), ("tga", ImageFormat::Tga)] {
            let path = directory.join(format!("{id}.{extension}"));
            let Ok(file) = std::fs::File::open(path) else {
                continue;
            };
            let mut bytes = Vec::new();
            if BufReader::new(file)
                .take(1048577)
                .read_to_end(&mut bytes)
                .is_ok()
                && bytes.len() <= 1048576
            {
                if let Some(image) = decode(&bytes, format) {
                    icons.insert(id, image);
                    break;
                }
            }
            invalid += 1;
        }
        if let std::collections::btree_map::Entry::Vacant(slot) = icons.entry(id) {
            if let Some(icon) = catalog.as_ref().and_then(|db| imported_icon(db, id)) {
                slot.insert(icon);
            }
        }
    }
    (icons.len(), invalid)
}

pub(super) fn pixels(id: u8, background: u32) -> Option<[u32; 256]> {
    let classes = CLASSES.read().ok()?;
    let image = classes.get(&id)?;
    Some(composite(background, |index| {
        image.get_pixel((index % 16) as u32, (index / 16) as u32).0
    }))
}

/// Накладывает значок 16 × 16 на фон строки. В COLORREF младший байт красный, в DIB — синий.
pub(super) fn composite(background: u32, rgba: impl Fn(usize) -> [u8; 4]) -> [u32; 256] {
    let [red, green, blue, _] = background.to_le_bytes();
    std::array::from_fn(|index| {
        let [r, g, b, a] = rgba(index);
        let alpha = u32::from(a);
        let blend = |fg: u8, bg: u8| {
            ((u32::from(fg) * alpha + u32::from(bg) * (255 - alpha) + 127) / 255) as u8
        };
        u32::from_le_bytes([blend(b, blue), blend(g, green), blend(r, red), 0])
    })
}

#[test]
fn compositing_preserves_channel_order_and_rounds_partial_alpha() {
    let tile = composite(0x302010, |index| match index {
        0 => [0x80, 0x40, 0x20, 255],
        255 => [0x80, 0x40, 0x20, 128],
        _ => [0, 0, 0, 0],
    });
    assert_eq!(tile[0], 0x804020);
    assert_eq!(tile[1], 0x102030);
    assert_eq!(tile[255], 0x483028);
}

#[test]
fn malformed_png_falls_back_to_tga_and_preserves_transparency() {
    let load = |dir: &Path, active| refresh(dir, active, || panic!("Есть локальное назначение"));
    let dir = std::env::temp_dir().join(format!("eidolon-icons-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("0.png"), b"broken").unwrap();
    RgbaImage::new(16, 16).save(dir.join("0.tga")).unwrap();
    RgbaImage::new(16, 16).save(dir.join("1.png")).unwrap();
    assert_eq!(load(&dir, 1), (1, 1));
    assert_eq!(pixels(0, 0x112233), Some([0x332211; 256]));
    assert_eq!(pixels(1, 0), None);
    assert_eq!(load(&dir, 2), (1, 0));
    assert_eq!(pixels(0, 0), None);
    assert!(pixels(1, 0).is_some());
    assert_eq!(load(&dir, 0), (0, 0));
    assert_eq!(refresh(&dir, 1 << 2, || None), (0, 0));
    assert!(pixels(2, 0).is_none());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn skill_icons_cover_only_interlude_professions() {
    for id in 0..=u8::MAX {
        assert_eq!(
            skill_id(id).is_some(),
            super::profession::find(id.into()).is_some(),
            "{id}"
        );
    }
    assert_eq!(skill_id(0), Some(3));
    assert_eq!(skill_id(90), Some(92));
    assert_eq!(skill_id(115), Some(1414));
    assert_eq!(
        (0..=118)
            .filter_map(skill_id)
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        30
    );
}

#[test]
#[ignore = "Требуется SysTextures Interlude"]
fn local_assets_class_icons() {
    let root = std::path::PathBuf::from(std::env::var_os("EIDOLON_GAME").unwrap());
    let app = std::env::temp_dir().join(format!("eidolon-class-icons-{}", std::process::id()));
    std::fs::create_dir(&app).unwrap();
    let stop = std::sync::atomic::AtomicBool::new(false);
    crate::assets::import(&root, &app, false, &stop, |_| Ok(())).unwrap();
    let db = Catalog::open(&app, &root).unwrap();
    let mut count = 0;
    for class in (0..=118).filter(|id| super::profession::find((*id).into()).is_some()) {
        let icon = imported_icon(&db, class).unwrap_or_else(|| panic!("Класс {class}"));
        assert_eq!(icon.dimensions(), (16, 16));
        assert!(icon.pixels().any(|pixel| pixel[3] != 0));
        count += 1;
    }
    drop(db);
    std::fs::remove_dir_all(app).unwrap();
    assert_eq!(count, 89);
}

#[test]
fn import_accepts_square_icons_and_rejects_atlases_and_bad_data() {
    for format in [ImageFormat::Png, ImageFormat::Tga] {
        for width in [16, 32, 257] {
            let mut data = std::io::Cursor::new(Vec::new());
            RgbaImage::new(width, 32)
                .write_to(&mut data, format)
                .unwrap();
            assert_eq!(
                decode(data.get_ref(), format).map(|i| i.dimensions()),
                (width == 32).then_some((16, 16))
            );
        }
        assert!(decode(&[0; 8], format).is_none());
    }
}
