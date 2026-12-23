//! Чтение таблиц UE2 и свойств нужных экспортов. Все смещения в пакете
//! проверяются до чтения, индекс ссылки отличается от индекса имени.
use super::{geometry::Point, Result};
use std::path::Path;
const BAD: &str = "некорректное поле пакета UE2";

#[derive(Clone, Copy)]
pub(crate) struct Reader<'a>(pub &'a [u8]);
impl<'a> Reader<'a> {
    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (head, tail) = self.0.split_at_checked(n).ok_or(BAD)?;
        self.0 = tail;
        Ok(head)
    }
    pub fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    pub fn word(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    pub fn int(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    pub fn float(&mut self) -> Result<f64> {
        let value = f32::from_bits(self.int()? as u32);
        if !value.is_finite() {
            return Err(BAD.into());
        }
        Ok(value.into())
    }
    pub fn point(&mut self) -> Result<Point> {
        Ok([self.float()?, self.float()?, self.float()?])
    }
    pub fn ci(&mut self) -> Result<i32> {
        let first = self.byte()?;
        let mut value = i64::from(first & 63);
        if first & 64 != 0 {
            for shift in [6, 13, 20, 27] {
                let b = self.byte()?;
                value |= i64::from(b & 127) << shift;
                if b & 128 == 0 {
                    break;
                }
                if shift == 27 {
                    return Err(BAD.into());
                }
            }
        }
        i32::try_from(if first & 128 != 0 { -value } else { value }).map_err(super::error)
    }
    pub fn count(&mut self, max: usize) -> Result<usize> {
        let n = self.ci()? as usize;
        if n > max {
            return Err(format!("Недопустимый размер массива {n}"));
        }
        Ok(n)
    }
    fn name(&mut self) -> Result<String> {
        let n = self.ci()?;
        let len = n.unsigned_abs() as usize;
        if len > 4096 {
            return Err(BAD.into());
        }
        let text = if n < 0 {
            let words: Vec<_> = self
                .take(2 * len)?
                .as_chunks::<2>()
                .0
                .iter()
                .map(|p| u16::from_le_bytes([p[0], p[1]]))
                .collect();
            String::from_utf16_lossy(&words)
        } else {
            self.take(len)?.iter().map(|&c| char::from(c)).collect()
        };
        Ok(text.trim_end_matches('\0').to_owned())
    }
}

pub(crate) struct Export {
    pub class: i32,
    #[cfg(any(test, windows))]
    parent: i32,
    pub name: usize,
    flags: i32,
    offset: usize,
    pub size: usize,
}
pub(crate) struct Package {
    data: Vec<u8>,
    names: Vec<String>,
    imports: Vec<(i32, usize)>,
    pub exports: Vec<Export>,
    pub surface_tail: usize,
}

pub(crate) struct Props<'a>(std::collections::HashMap<&'a str, &'a [u8]>);
impl<'a> Props<'a> {
    pub fn get(&self, key: &str) -> Option<Reader<'a>> {
        self.0.get(key).map(|v| Reader(v))
    }
    pub fn reference(&self, key: &str) -> Result<i32> {
        self.get(key).map_or(Ok(0), |mut r| r.ci())
    }
    pub fn point(&self, key: &str, default: Point) -> Result<Point> {
        self.get(key).map_or(Ok(default), |mut r| r.point())
    }
    pub fn enabled(&self, key: &str) -> bool {
        !matches!(self.0.get(key), Some(&[0]))
    }
}
impl Package {
    pub fn load(path: &Path) -> Result<Self> {
        let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
        if meta.len() > 512 * 1024 * 1024 {
            return Err("Пакет больше 512 МиБ".into());
        }
        let mut data = std::fs::read(path).map_err(super::error)?;
        if data.starts_with(b"L\0") {
            let header: String = data
                .iter()
                .take(28)
                .step_by(2)
                .map(|&v| char::from(v))
                .collect();
            let key = match header.as_str() {
                "Lineage2Ver111" => 0xac,
                "Lineage2Ver121" => path
                    .file_name()
                    .ok_or(BAD)?
                    .to_string_lossy()
                    .to_lowercase()
                    .bytes()
                    .fold(0u8, u8::wrapping_add),
                _ => return Err(format!("Неизвестная версия {header}")),
            };
            data.drain(..28);
            for b in &mut data {
                *b ^= key;
            }
        }
        Self::parse(data).map_err(|e| format!("{}: {e}", path.display()))
    }
    fn parse(data: Vec<u8>) -> Result<Self> {
        let mut header = Reader(&data);
        if header.int()? as u32 != 0x9e2a83c1 {
            return Err("Нет сигнатуры UE2".into());
        }
        let version = header.word()?;
        let licensee = header.word()?;
        // В проверенных пакетах 123 у ранних редакций поверхность BSP короче.
        // Для прочих версий сохраняем прежний профиль чтения.
        let surface_tail = match (version, licensee) {
            (123, 16 | 18 | 19 | 20) => 20,
            _ => 24,
        };
        header.take(4)?;
        let mut table = || -> Result<_> {
            let count = header.int()? as usize;
            if count > 1_000_000 {
                return Err(BAD.into());
            }
            Ok((
                count,
                Reader(data.get(header.int()? as usize..).ok_or(BAD)?),
            ))
        };
        let (nn, mut names_in) = table()?;
        let (ne, mut exports_in) = table()?;
        let (ni, mut imports_in) = table()?;
        let mut names = Vec::new();
        for _ in 0..nn {
            names.push(names_in.name()?);
            names_in.take(4)?;
        }
        let mut imports = Vec::new();
        for _ in 0..ni {
            imports_in.ci()?;
            imports_in.ci()?;
            imports.push((imports_in.int()?, imports_in.count(nn.saturating_sub(1))?));
        }
        let mut exports = Vec::new();
        for _ in 0..ne {
            let class = exports_in.ci()?;
            exports_in.ci()?;
            let _parent = exports_in.int()?;
            let name = exports_in.count(nn.saturating_sub(1))?;
            let flags = exports_in.int()?;
            let size = exports_in.count(data.len())?;
            let offset = if size == 0 {
                0
            } else {
                exports_in.count(data.len() - size)?
            };
            exports.push(Export {
                class,
                #[cfg(any(test, windows))]
                parent: _parent,
                name,
                flags,
                size,
                offset,
            });
        }
        Ok(Self {
            data,
            names,
            imports,
            exports,
            surface_tail,
        })
    }
    pub fn name(&self, i: usize) -> &str {
        self.names.get(i).map_or("", String::as_str)
    }
    pub fn object(&self, id: i32) -> &str {
        if id < 0 {
            self.imports
                .get(id.unsigned_abs() as usize - 1)
                .map_or("", |i| self.name(i.1))
        } else if id > 0 {
            self.exports
                .get(id as usize - 1)
                .map_or("", |e| self.name(e.name))
        } else {
            ""
        }
    }
    pub fn library(&self, mut id: i32) -> Result<&str> {
        for _ in 0..64 {
            if id >= 0 {
                break;
            }
            let &(parent, name) = self
                .imports
                .get(id.unsigned_abs() as usize - 1)
                .ok_or(BAD)?;
            if parent == 0 {
                let stem = self.name(name);
                if stem.is_empty() || stem.contains(['/', '\\', ':']) || stem.contains("..") {
                    return Err(BAD.into());
                }
                return Ok(stem);
            }
            id = parent;
        }
        Err("Неверная ссылка на пакет".into())
    }
    #[cfg(any(test, windows))]
    pub fn qualified_name<'a>(&'a self, mut e: &'a Export) -> Result<String> {
        let mut parts = Vec::new();
        loop {
            let name = self.name(e.name);
            if name.is_empty()
                || name.contains(['.', '/', '\\', ':'])
                || name.chars().any(char::is_control)
                || parts.len() >= 32
            {
                return Err(BAD.into());
            }
            parts.push(name);
            if e.parent == 0 {
                parts.reverse();
                return Ok(parts.join("."));
            }
            let index = usize::try_from(e.parent).map_err(super::error)?;
            e = self.exports.get(index - 1).ok_or(BAD)?;
        }
    }

    pub fn bytes(&self, e: &Export) -> &[u8] {
        &self.data[e.offset..e.offset + e.size]
    }
    pub fn props(&self, e: &Export) -> Result<(Props<'_>, Reader<'_>)> {
        let mut r = Reader(self.bytes(e));
        if e.flags & 0x02000000 != 0 {
            r.ci()?;
            r.ci()?;
            r.take(12)?;
            r.ci()?;
        }
        let props = self
            .list(&mut r)
            .map_err(|err| format!("{} {}: {err}", self.object(e.class), self.name(e.name)))?;
        Ok((props, r))
    }
    pub fn list<'a>(&'a self, r: &mut Reader<'a>) -> Result<Props<'a>> {
        let mut props = Props(std::collections::HashMap::new());
        loop {
            let name = self.names.get(r.ci()? as usize).ok_or(BAD)?.as_str();
            if name == "None" {
                return Ok(props);
            }
            let info = r.byte()?;
            let kind = info & 15;
            if kind == 10 {
                r.ci()?;
            }
            let size = match (info >> 4) & 7 {
                5 => r.byte()? as usize,
                6 => r.word()? as usize,
                7 => r.int()? as usize,
                i => [1, 2, 4, 12, 16][i as usize],
            };
            if kind == 3 {
                props
                    .0
                    .insert(name, if info & 128 != 0 { &[1] } else { &[0] });
                continue;
            }
            if info & 128 != 0 {
                let idx = r.byte()?;
                if idx & 128 != 0 {
                    r.take(if idx & 64 != 0 { 3 } else { 1 })?;
                }
            }
            let value = if kind == 5 || kind == 6 {
                let mut copy = *r;
                copy.ci()?;
                r.take(r.0.len() - copy.0.len())?
            } else {
                r.take(size)?
            };
            props.0.entry(name).or_insert(value);
        }
    }
}
