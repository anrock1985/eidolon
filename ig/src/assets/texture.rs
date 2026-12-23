//! Основной уровень текстуры UE2. Младшие уровни не дублируем в каталоге.
use super::Result;
use crate::geodata::package::{Export, Package, Reader};
use image::RgbaImage;

pub(super) struct Texture {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub format: u8,
    pub bytes: Vec<u8>,
}

fn size(w: u32, h: u32, format: u8) -> Result<usize> {
    if !(1..=4096).contains(&w) || !(1..=4096).contains(&h) {
        return Err("недопустимый размер текстуры".into());
    }
    let blocks = w.div_ceil(4) * h.div_ceil(4);
    let bytes = match format {
        3 => blocks * 8,
        7 | 8 => blocks * 16,
        5 => w * h * 4,
        0 | 9 => w * h,
        10 => w * h * 2,
        _ => return Err(format!("формат UE2 {format}")),
    };
    Ok(bytes as usize)
}

fn level(mut r: Reader<'_>, w: u32, h: u32, format: u8) -> Result<&[u8]> {
    let count = r.count(16)?;
    if count == 0 {
        return Err("нет уровней".into());
    }
    let mut first = &[][..];
    for i in 0..count {
        let x = (w >> i).max(1);
        let y = (h >> i).max(1);
        r.int()?;
        let n = r.count(size(x, y, format)?)?;
        let pixels = r.take(n)?;
        if n != size(x, y, format)? || r.int()? as u32 != x || r.int()? as u32 != y {
            return Err("размер уровня не совпадает".into());
        }
        r.take(2)?;
        if i == 0 {
            first = pixels;
        }
    }
    if !r.0.is_empty() {
        return Err("неизвестное окончание текстуры".into());
    }
    Ok(first)
}

impl Texture {
    pub fn parse(p: &Package, e: &Export, file: &str) -> Result<Option<Self>> {
        let (props, body) = p.props(e)?;
        let width = props.get("USize").ok_or("нет ширины")?.int()? as u32;
        let height = props.get("VSize").ok_or("нет высоты")?.int()? as u32;
        let name = p.qualified_name(e)?;
        if !super::gui_image(file, &name, width, height) {
            return Ok(None);
        }
        let format = props
            .get("Format")
            .map(|mut r| r.byte())
            .transpose()?
            .unwrap_or(0);
        size(width, height, format)?;
        // В проверенных пакетах интерфейса встречаются дополнительные поля перед
        // массивом. Принимаем только целую цепочку уровней вплоть до конца экспорта.
        let pixels = [0, 4, 1079, 1083]
            .into_iter()
            .find_map(|prefix| {
                let data = body.0.get(prefix..)?;
                level(Reader(data), width, height, format).ok()
            })
            .ok_or("нет полной цепочки уровней изображения")?;
        let mut bytes = pixels.to_vec();
        if format == 0 {
            let id = props.reference("Palette")?;
            let index = usize::try_from(id)
                .ok()
                .and_then(|i| i.checked_sub(1))
                .ok_or("нет локальной палитры")?;
            let colors = p
                .exports
                .get(index)
                .filter(|v| p.object(v.class) == "Palette")
                .ok_or("нет палитры")?;
            let (_, mut data) = p.props(colors)?;
            if data.count(256)? != 256 {
                return Err("неполная палитра".into());
            }
            bytes.extend_from_slice(data.take(1024)?);
        }
        Ok(Some(Self {
            name,
            width,
            height,
            format,
            bytes,
        }))
    }

    pub fn decode(&self) -> Result<RgbaImage> {
        let (w, h) = (self.width, self.height);
        let n = size(w, h, self.format)?;
        if self.bytes.len() != n + if self.format == 0 { 1024 } else { 0 } {
            return Err("ошибка размера изображения".into());
        }
        let mut image = RgbaImage::new(w, h);
        if self.format == 0 {
            let (indices, colors) = self.bytes.split_at(n);
            for (rgba, &index) in image.as_chunks_mut::<4>().0.iter_mut().zip(indices) {
                let i = 4 * usize::from(index);
                rgba.copy_from_slice(&colors[i..i + 4]);
            }
        } else if self.format == 10 {
            for (rgba, word) in image
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(self.bytes.as_chunks::<2>().0)
            {
                rgba.copy_from_slice(&[word[1], word[1], word[1], 255]);
            }
        } else if self.format == 5 {
            for (rgba, bgra) in image
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(self.bytes.as_chunks::<4>().0)
            {
                rgba.copy_from_slice(&[bgra[2], bgra[1], bgra[0], bgra[3]]);
            }
        } else if self.format == 9 {
            for (rgba, &value) in image.as_chunks_mut::<4>().0.iter_mut().zip(&self.bytes) {
                rgba.copy_from_slice(&[value, value, value, 255]);
            }
        } else {
            let stride = w.div_ceil(4) as usize;
            let block_size = if self.format == 3 { 8 } else { 16 };
            for (i, block) in self.bytes.chunks_exact(block_size).enumerate() {
                let x = (i % stride) as u32 * 4;
                let y = (i / stride) as u32 * 4;
                let colors = palette(&block[block_size - 8..], self.format == 3);
                let mut indices = u32::from_le_bytes(block[block_size - 4..].try_into().unwrap());
                let alpha = u64::from_le_bytes(block[..8].try_into().unwrap());
                let values = alpha_palette(block[0], block[1]);
                for j in 0..16 {
                    let mut pixel = colors[(indices & 3) as usize];
                    indices >>= 2;
                    if self.format == 7 {
                        pixel[3] = ((alpha >> (j * 4)) & 15) as u8 * 17;
                    } else if self.format == 8 {
                        pixel[3] = values[((alpha >> (16 + j * 3)) & 7) as usize];
                    }
                    if x + j % 4 < w && y + j / 4 < h {
                        image.put_pixel(x + j % 4, y + j / 4, image::Rgba(pixel));
                    }
                }
            }
        }
        Ok(image)
    }
}

fn palette(block: &[u8], bc1: bool) -> [[u8; 4]; 4] {
    let a = u16::from_le_bytes([block[0], block[1]]);
    let b = u16::from_le_bytes([block[2], block[3]]);
    let rgb = |v: u16| {
        [
            ((v >> 11) * 255 / 31) as u8,
            (((v >> 5) & 63) * 255 / 63) as u8,
            ((v & 31) * 255 / 31) as u8,
            255,
        ]
    };
    let mut c = [rgb(a), rgb(b), [255; 4], [255; 4]];
    let transparent = bc1 && a <= b;
    if transparent {
        c[3] = [0; 4];
    }
    for i in 0..3 {
        let (x, y) = (u16::from(c[0][i]), u16::from(c[1][i]));
        if transparent {
            c[2][i] = ((x + y) / 2) as u8;
        } else {
            c[2][i] = ((2 * x + y) / 3) as u8;
            c[3][i] = ((x + 2 * y) / 3) as u8;
        }
    }
    c
}

fn alpha_palette(a: u8, b: u8) -> [u8; 8] {
    let mut values = [a, b, 0, 0, 0, 0, 0, 255];
    let steps = if a > b { 7 } else { 5 };
    for k in 1..steps {
        values[k + 1] = (((steps - k) * usize::from(a) + k * usize::from(b)) / steps) as u8;
    }
    values
}
