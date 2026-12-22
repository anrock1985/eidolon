//! Подготовка значков панели. Диск читается один раз до открытия окна.
use image::{ImageFormat, ImageReader, Limits, RgbaImage};
use std::collections::BTreeMap;
use std::io::{BufReader, Read};
use std::path::Path;
use std::sync::OnceLock;

static CLASSES: OnceLock<BTreeMap<u8, RgbaImage>> = OnceLock::new();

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

pub(super) fn load(directory: &Path) -> (usize, usize) {
    let mut invalid = 0;
    let classes = CLASSES.get_or_init(|| {
        let mut icons = BTreeMap::new();
        for id in (0..=118u8).filter(|id| super::profession::find((*id).into()).is_some()) {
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
        }
        icons
    });
    (classes.len(), invalid)
}

pub(super) fn pixels(id: u8, background: u32) -> Option<[u32; 256]> {
    let image = CLASSES.get()?.get(&id)?;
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
    let dir = std::env::temp_dir().join(format!("eidolon-icons-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("0.png"), b"broken").unwrap();
    RgbaImage::new(16, 16).save(dir.join("0.tga")).unwrap();
    assert_eq!(load(&dir), (1, 1));
    assert_eq!(pixels(0, 0x112233), Some([0x332211; 256]));
    assert_eq!(pixels(1, 0), None);
    std::fs::remove_dir_all(dir).unwrap();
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
