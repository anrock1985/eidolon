//! Снимок игрового клиента для журнала выпуска.
//!
//! Сборка LS [x10] не заполняет поля версии в ресурсах `l2.exe`, поэтому
//! устойчивый идентификатор клиента — SHA-256 файла. Версию из ресурсов
//! добавляем, когда она есть, чтобы снимок оставался полным и на других
//! сборках. Разбор PE не зависит от Windows: тот же код работает в тестах
//! на другой платформе.

use crate::release_menu::sha256;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Сведения о клиенте, снятые на машине оператора.
pub(crate) struct ClientInfo {
    path: PathBuf,
    sha256: String,
    size: u64,
    machine: u16,
    timestamp: u32,
    file_version: Option<String>,
    product_version: Option<String>,
}

impl ClientInfo {
    /// Читает исполняемый файл клиента и снимает путь, размер, хеш и версию.
    pub(crate) fn capture(path: &Path) -> Result<Self, String> {
        let data = fs::read(path)
            .map_err(|error| format!("Не удалось прочитать клиент {}: {error}", path.display()))?;
        let header = PeHeader::parse(&data)
            .ok_or_else(|| format!("{} не является исполняемым файлом Windows", path.display()))?;
        Ok(Self {
            path: path.to_owned(),
            sha256: sha256(path)?,
            size: data.len() as u64,
            machine: header.machine,
            timestamp: header.timestamp,
            file_version: header.file_version,
            product_version: header.product_version,
        })
    }

    /// Событие журнала: одной строкой, без переносов и кавычек.
    pub(crate) fn event(&self) -> String {
        format!(
            "sha256={} size={} machine={} timestamp={} file_version={} product_version={}",
            self.sha256,
            self.size,
            self.machine_name(),
            self.timestamp,
            self.file_version.as_deref().unwrap_or("unknown"),
            self.product_version.as_deref().unwrap_or("unknown")
        )
    }

    /// Записывает снимок рядом с журналом прогона.
    pub(crate) fn write(&self, directory: &Path) -> Result<PathBuf, String> {
        let path = directory.join("client-info.txt");
        let captured = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let contents = format!(
            "path={}\nsize={}\nsha256={}\npe_machine={}\npe_timestamp={}\n\
             file_version={}\nproduct_version={}\ncaptured_utc_ms={captured}\n",
            self.path.display(),
            self.size,
            self.sha256,
            self.machine_name(),
            self.timestamp,
            self.file_version.as_deref().unwrap_or("unknown"),
            self.product_version.as_deref().unwrap_or("unknown")
        );
        fs::write(&path, contents).map_err(|error| {
            format!(
                "ERR-IG-024: не удалось записать сведения о клиенте {}: {error}",
                path.display()
            )
        })?;
        Ok(path)
    }

    fn machine_name(&self) -> &'static str {
        match self.machine {
            0x8664 => "x86_64",
            0x014c => "i686",
            0x01c4 => "armv7",
            0xaa64 => "aarch64",
            _ => "unknown",
        }
    }
}

/// Заголовок PE и версия из ресурса `RT_VERSION`.
struct PeHeader {
    machine: u16,
    timestamp: u32,
    file_version: Option<String>,
    product_version: Option<String>,
}

impl PeHeader {
    fn parse(data: &[u8]) -> Option<Self> {
        if data.get(0..2)? != b"MZ" {
            return None;
        }
        let pe = read_u32(data, 0x3C)? as usize;
        if data.get(pe..pe.checked_add(4)?)? != b"PE\0\0" {
            return None;
        }
        let machine = read_u16(data, pe + 4)?;
        let sections = read_u16(data, pe + 6)? as usize;
        let timestamp = read_u32(data, pe + 8)?;
        let optional_size = read_u16(data, pe + 20)? as usize;
        let optional = pe + 24;
        let directory = match read_u16(data, optional)? {
            0x010B => optional + 96,
            0x020B => optional + 112,
            _ => return None,
        };
        let resource = read_u32(data, directory + 16)? as usize;
        let (file_version, product_version) =
            resource_version(data, resource, sections, optional, optional_size)
                .map(|(file, product)| (Some(file), Some(product)))
                .unwrap_or((None, None));
        Some(Self {
            machine,
            timestamp,
            file_version,
            product_version,
        })
    }
}

/// Достаёт строки версии из каталога ресурсов PE.
///
/// Каталог ресурсов трёхуровневый: тип (`RT_VERSION` = 16), имя, язык. Нас
/// интересует первая запись любого имени и языка: так поступают и системные
/// средства, которым достаточно сведений о файле.
fn resource_version(
    data: &[u8],
    resource_rva: usize,
    sections: usize,
    optional: usize,
    optional_size: usize,
) -> Option<(String, String)> {
    let table = optional + optional_size;
    let root = rva_to_offset(data, resource_rva, sections, table)?;
    let type_entry = resource_entry(data, root, root, true, |id, _| id == 16)?;
    let name_entry = resource_entry(data, root, type_entry, true, |_, _| true)?;
    let language_entry = resource_entry(data, root, name_entry, false, |_, _| true)?;
    let data_rva = read_u32(data, language_entry)? as usize;
    let size = read_u32(data, language_entry + 4)? as usize;
    let offset = rva_to_offset(data, data_rva, sections, table)?;
    let blob = data.get(offset..offset.checked_add(size)?)?;
    fixed_version(blob)
}

/// Находит `VS_FIXEDFILEINFO` в блоке версии и форматирует обе версии.
fn fixed_version(blob: &[u8]) -> Option<(String, String)> {
    const SIGNATURE: u32 = 0xFEEF_04BD;
    const STRUCT: u32 = 0x0001_0000;
    let last = blob.len().checked_sub(24)?;
    (0..=last).find_map(|start| {
        let signature = read_u32(blob, start)?;
        let structure = read_u32(blob, start + 4)?;
        if signature != SIGNATURE || structure != STRUCT {
            return None;
        }
        let file = format_version(read_u32(blob, start + 8)?, read_u32(blob, start + 12)?)?;
        let product = format_version(read_u32(blob, start + 16)?, read_u32(blob, start + 20)?)?;
        Some((file, product))
    })
}

fn format_version(most: u32, least: u32) -> Option<String> {
    Some(format!(
        "{}.{}.{}.{}",
        most >> 16,
        most & 0xFFFF,
        least >> 16,
        least & 0xFFFF
    ))
}

/// Смещение первой записи каталога ресурсов, попавшей под условие.
///
/// Смещения в каталоге отсчитываются от начала каталога ресурсов, поэтому
/// корень нужен отдельно от текущего каталога. Запись с установленным старшим
/// битом — подкаталог, без него — данные (уровень языка ссылается сразу на
/// них).
fn resource_entry(
    data: &[u8],
    root: usize,
    base: usize,
    directory: bool,
    accept: impl Fn(u32, u32) -> bool,
) -> Option<usize> {
    let named = read_u16(data, base + 12)? as usize;
    let ids = read_u16(data, base + 14)? as usize;
    for index in 0..(named + ids) {
        let entry = base + 16 + index * 8;
        let name = read_u32(data, entry)?;
        let offset = read_u32(data, entry + 4)?;
        if (offset & 0x8000_0000 != 0) != directory {
            continue;
        }
        if accept(name, offset) {
            return Some(root + (offset & 0x7FFF_FFFF) as usize);
        }
    }
    None
}

fn rva_to_offset(data: &[u8], rva: usize, sections: usize, table: usize) -> Option<usize> {
    for index in 0..sections {
        let header = table + index * 40;
        let virtual_address = read_u32(data, header + 12)? as usize;
        let virtual_size = read_u32(data, header + 8)? as usize;
        let raw_size = read_u32(data, header + 16)? as usize;
        let raw = read_u32(data, header + 20)? as usize;
        let span = raw_size.max(virtual_size);
        if rva >= virtual_address && rva < virtual_address.checked_add(span)? {
            return (raw + (rva - virtual_address) < data.len())
                .then_some(raw + (rva - virtual_address));
        }
    }
    None
}

fn read_u16(data: &[u8], offset: usize) -> Option<u16> {
    let bytes = data.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn read_u32(data: &[u8], offset: usize) -> Option<u32> {
    let bytes = data.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

#[cfg(test)]
mod tests {
    use super::{format_version, ClientInfo, PeHeader};

    const SECTION_RVA: usize = 0x1000;
    const SECTION_RAW: usize = 0x200;

    #[test]
    fn reads_versions_from_resource_section() {
        let image = sample_image(Some((1, 2, 3, 4)), Some((5, 6, 7, 8)));
        let header = PeHeader::parse(&image).unwrap();
        assert_eq!(header.machine, 0x8664);
        assert_eq!(header.timestamp, 0x5F00_0000);
        assert_eq!(header.file_version.as_deref(), Some("1.2.3.4"));
        assert_eq!(header.product_version.as_deref(), Some("5.6.7.8"));
    }

    #[test]
    fn reports_unknown_version_without_resource() {
        let image = sample_image(None, None);
        let header = PeHeader::parse(&image).unwrap();
        assert_eq!(header.file_version, None);
        assert_eq!(header.product_version, None);
        let info = ClientInfo {
            path: "/tmp/l2.exe".into(),
            sha256: "0".repeat(64),
            size: image.len() as u64,
            machine: header.machine,
            timestamp: header.timestamp,
            file_version: header.file_version,
            product_version: header.product_version,
        };
        assert!(info.event().contains("file_version=unknown"));
    }

    #[test]
    fn rejects_foreign_files() {
        assert!(PeHeader::parse(b"not a windows executable").is_none());
        assert!(PeHeader::parse(b"MZ").is_none());
    }

    #[test]
    fn formats_four_part_version() {
        assert_eq!(format_version(0x0001_0002, 0x0003_0004).unwrap(), "1.2.3.4");
    }

    /// Минимальный PE32+ с одним разделом ресурсов и, при желании, версией.
    fn sample_image(
        file: Option<(u16, u16, u16, u16)>,
        product: Option<(u16, u16, u16, u16)>,
    ) -> Vec<u8> {
        let version = match (file, product) {
            (Some(file), Some(product)) => version_blob(file, product),
            _ => Vec::new(),
        };
        let resource = resource_directory(&version);
        let mut image = vec![0u8; SECTION_RAW];
        image[0..2].copy_from_slice(b"MZ");
        image[0x3C..0x40].copy_from_slice(&0x40u32.to_le_bytes());

        let pe = 0x40;
        image[pe..pe + 4].copy_from_slice(b"PE\0\0");
        image[pe + 4..pe + 6].copy_from_slice(&0x8664u16.to_le_bytes());
        image[pe + 6..pe + 8].copy_from_slice(&1u16.to_le_bytes());
        image[pe + 8..pe + 12].copy_from_slice(&0x5F00_0000u32.to_le_bytes());
        let optional_size = 240u16;
        image[pe + 20..pe + 22].copy_from_slice(&optional_size.to_le_bytes());

        let optional = pe + 24;
        image[optional..optional + 2].copy_from_slice(&0x020Bu16.to_le_bytes());
        let directory = optional + 112;
        image[directory + 16..directory + 20].copy_from_slice(&(SECTION_RVA as u32).to_le_bytes());
        image[directory + 20..directory + 24]
            .copy_from_slice(&(resource.len() as u32).to_le_bytes());

        let table = optional + optional_size as usize;
        image[table + 8..table + 12].copy_from_slice(&(resource.len() as u32).to_le_bytes());
        image[table + 12..table + 16].copy_from_slice(&(SECTION_RVA as u32).to_le_bytes());
        image[table + 16..table + 20].copy_from_slice(&(resource.len() as u32).to_le_bytes());
        image[table + 20..table + 24].copy_from_slice(&(SECTION_RAW as u32).to_le_bytes());

        image.resize(SECTION_RAW + resource.len().max(version.len()) + 16, 0);
        image[SECTION_RAW..SECTION_RAW + resource.len()].copy_from_slice(&resource);
        image
    }

    /// Каталог: тип 16 → имя 1 → язык 0x409 → данные версии.
    fn resource_directory(version: &[u8]) -> Vec<u8> {
        let mut directory = vec![0u8; 0x80];
        write_directory(&mut directory, 0x00, 1, 16, 0x20, true);
        write_directory(&mut directory, 0x20, 1, 1, 0x40, true);
        // Уровень языка ссылается сразу на запись данных: старший бит снят.
        write_directory(&mut directory, 0x40, 1, 0x409, 0x60, false);
        // Запись данных: RVA, размер, кодовая страница, резерв.
        let data_rva = (SECTION_RVA + 0x80) as u32;
        directory[0x60..0x64].copy_from_slice(&data_rva.to_le_bytes());
        directory[0x64..0x68].copy_from_slice(&(version.len() as u32).to_le_bytes());
        directory.extend_from_slice(version);
        directory
    }

    fn write_directory(
        directory: &mut [u8],
        base: usize,
        count: u16,
        name: u32,
        target: u32,
        subdirectory: bool,
    ) {
        directory[base + 12..base + 14].copy_from_slice(&0u16.to_le_bytes());
        directory[base + 14..base + 16].copy_from_slice(&count.to_le_bytes());
        directory[base + 16..base + 20].copy_from_slice(&name.to_le_bytes());
        let flag = if subdirectory { 0x8000_0000 } else { 0 };
        directory[base + 20..base + 24].copy_from_slice(&(target | flag).to_le_bytes());
    }

    /// Блок версии: заголовок `VS_VERSIONINFO` и `VS_FIXEDFILEINFO`.
    fn version_blob(file: (u16, u16, u16, u16), product: (u16, u16, u16, u16)) -> Vec<u8> {
        let mut blob = Vec::new();
        blob.extend_from_slice(&64u16.to_le_bytes()); // wLength
        blob.extend_from_slice(&52u16.to_le_bytes()); // wValueLength
        blob.extend_from_slice(&0u16.to_le_bytes()); // wType
        for unit in "VS_VERSION_INFO".encode_utf16() {
            blob.extend_from_slice(&unit.to_le_bytes());
        }
        blob.extend_from_slice(&0u16.to_le_bytes());
        blob.resize(40, 0);
        // VS_FIXEDFILEINFO: сигнатура, версия структуры, затем 4 версии и
        // служебные поля — всего 13 значений по 4 байта.
        blob.extend_from_slice(&0xFEEF_04BDu32.to_le_bytes());
        blob.extend_from_slice(&0x0001_0000u32.to_le_bytes());
        let (major, minor, build, revision) = file;
        let (pmajor, pminor, pbuild, prevision) = product;
        let values = [
            (u32::from(major) << 16) | u32::from(minor),
            (u32::from(build) << 16) | u32::from(revision),
            (u32::from(pmajor) << 16) | u32::from(pminor),
            (u32::from(pbuild) << 16) | u32::from(prevision),
        ];
        for value in values {
            blob.extend_from_slice(&value.to_le_bytes());
        }
        blob.resize(40 + 52, 0);
        blob
    }
}
