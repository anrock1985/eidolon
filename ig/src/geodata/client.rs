//! Извлечение геометрии Interlude. Пакеты мешей читаются по очереди,
//! один раз на группу акторов региона. Карты и текстуры только для чтения.
use super::geometry::{subtract, Grid, Point, Terrain, Triangle, CALIBRATION};
use super::package::{Export, Package, Props, Reader};
use super::{Region, RegionError, RegionResult, Result};
use std::collections::BTreeMap;
use std::path::Path;

fn terrain(root: &Path, map: &Package, id: Region, origin: Point) -> RegionResult<Terrain> {
    let region = format!("{}_{}", id.0, id.1);
    let mut selected = None;
    for e in map
        .exports
        .iter()
        .filter(|e| map.object(e.class) == "TerrainInfo")
    {
        let (p, _) = map.props(e)?;
        let reference = p.reference("TerrainMap")?;
        let matches = map.object(reference) == region;
        if matches || selected.is_none() {
            selected = Some((p, reference));
        }
        if matches {
            break;
        }
    }
    let (props, reference) = selected.ok_or("В карте нет TerrainInfo")?;
    let scale = props.point("TerrainScale", [128.0, 128.0, 64.0])?;
    if (scale[0] - 128.0).abs() > 0.01 || (scale[1] - 128.0).abs() > 0.01 {
        return Err("Неизвестный шаг сетки рельефа".into());
    }
    let location = subtract(props.point("Location", [0.; 3])?, origin);
    // QuadVisibilityBitmap скрывает рельеф при отрисовке. Под зданиями
    // сохраняем его как отдельный слой, как в контрольных картах L2J.
    let name = if reference == 0 {
        &region
    } else {
        map.object(reference)
    };
    let mut paths = Vec::new();
    if reference < 0 {
        paths.push(
            root.join("Textures")
                .join(format!("{}.utx", map.library(reference)?)),
        );
    }
    paths.push(root.join(format!("Textures/T_{region}.utx")));
    paths.dedup();
    let mut found_package = false;
    for path in &paths {
        if !path.try_exists().map_err(super::error)? {
            continue;
        }
        found_package = true;
        let package = Package::load(path)?;
        for e in &package.exports {
            if package.object(e.class) != "Texture"
                || !package.name(e.name).eq_ignore_ascii_case(name)
            {
                continue;
            }
            let (p, _) = package.props(e)?;
            if p.get("Format").map(|mut r| r.byte()).transpose()? != Some(10) {
                continue;
            }
            for axis in ["USize", "VSize"] {
                if let Some(mut value) = p.get(axis) {
                    if value.int()? != 256 {
                        return Err("Ожидалась текстура G16 размером 256×256".into());
                    }
                }
            }
            const SIZE: usize = 256 * 256 * 2;
            let data = package.bytes(e);
            let start = data
                .len()
                .checked_sub(SIZE + 13)
                .ok_or("Короткая текстура G16")?;
            let mut reader = Reader(&data[start..]);
            if reader.ci()? != SIZE as i32 {
                return Err("Нет данных G16".into());
            }
            let samples = reader
                .take(SIZE)?
                .as_chunks::<2>()
                .0
                .iter()
                .map(|p| u16::from_le_bytes([p[0], p[1]]))
                .collect();
            return Ok(Terrain {
                origin: location,
                scale,
                samples,
            });
        }
    }
    if !found_package {
        return Err(RegionError::Missing(format!(
            "Нет пакета высот {}",
            paths[0].display()
        )));
    }
    Err(format!("Нет карты высот {name} в найденном пакете Textures").into())
}

struct Placement {
    translation: Point,
    pivot: Point,
    axes: [Point; 3],
}
impl Placement {
    fn new(map: &Package, p: &Props<'_>, origin: Point, volume: bool) -> Result<Self> {
        let mut translation = subtract(p.point("Location", [0.; 3])?, origin);
        translation[2] += CALIBRATION;
        let pivot = p.point("PrePivot", [0.; 3])?;
        let mut angles = [(0., 1.); 3];
        if let Some(mut rot) = p.get("Rotation") {
            for a in &mut angles {
                *a = (rot.int()? as f64 * std::f64::consts::PI / 32768.).sin_cos();
            }
        }
        let [(sp, cp), (sy, cy), (sr, cr)] = angles;
        let mut axes = [
            [cp * cy, cp * sy, sp],
            [sr * sp * cy - cr * sy, sr * sp * sy + cr * cy, -sr * cp],
            [-cr * sp * cy - sr * sy, cy * sr - cr * sp * sy, cr * cp],
        ];
        let brush_scale = |key| -> Result<Point> {
            let Some(mut r) = p.get(key) else {
                return Ok([1.; 3]);
            };
            if r.0.len() == 12 {
                return r.point();
            }
            map.list(&mut r)?.point("Scale", [1.; 3])
        };
        let (pre, post) = if volume {
            (brush_scale("MainScale")?, brush_scale("PostScale")?)
        } else {
            let uniform = p.get("DrawScale").map_or(Ok(1.), |mut r| r.float())?;
            (p.point("DrawScale3D", [1.; 3])?, [uniform; 3])
        };
        for (i, axis) in axes.iter_mut().enumerate() {
            for (j, val) in axis.iter_mut().enumerate() {
                *val *= pre[i] * post[j];
            }
        }
        Ok(Self {
            translation,
            pivot,
            axes,
        })
    }
    fn apply(&self, point: Point) -> Point {
        let [x, y, z] = subtract(point, self.pivot);
        std::array::from_fn(|i| {
            self.translation[i] + x * self.axes[0][i] + y * self.axes[1][i] + z * self.axes[2][i]
        })
    }
}
fn mesh(package: &Package, e: &Export, actors: &[Placement], grid: &mut Grid) -> Result<()> {
    let (props, mut data) = package.props(e)?;
    let mut enabled = Vec::new();
    if let Some(mut r) = props.get("Materials") {
        for _ in 0..r.count(65536)? {
            enabled.push(package.list(&mut r)?.enabled("EnableCollision"));
        }
    }
    data.take(41)?;
    let mut sections = Vec::new();
    for i in 0..data.count(4096)? {
        data.take(4)?;
        let offset = data.word()? as usize;
        data.take(4)?;
        // Число граней до обработки может превышать число треугольников
        // в индексном буфере. Длина секции задаётся последним полем.
        data.word()?;
        let size = data.word()? as usize * 3;
        if enabled.get(i) != Some(&false) {
            sections.push(offset..offset + size);
        }
    }
    if sections.is_empty() {
        return Ok(());
    }
    data.take(25)?;
    let n = data.count(2_000_000)?;
    let mut points = Vec::with_capacity(n);
    for _ in 0..n {
        points.push(data.point()?);
        data.take(12)?;
    }
    data.take(4)?;
    for _ in 0..2 {
        let n = data.count(2_000_000)?;
        data.take(n * 4 + 4)?;
    }
    for _ in 0..data.count(16)? {
        let n = data.count(2_000_000)?;
        data.take(n * 8 + 8)?;
    }
    let n = data.count(6_000_000)?;
    let indices = data.take(n * 2)?;
    let mut transformed = Vec::with_capacity(points.len());
    for actor in actors {
        transformed.clear();
        transformed.extend(points.iter().map(|&v| actor.apply(v)));
        for section in &sections {
            let mut r = Reader(
                indices
                    .get(section.start * 2..section.end * 2)
                    .ok_or("Секция вне индексов меша")?,
            );
            while !r.0.is_empty() {
                let mut tri = [[0.; 3]; 3];
                for v in &mut tri {
                    *v = *transformed
                        .get(r.word()? as usize)
                        .ok_or("Нет вершины меша")?;
                }
                grid.add(tri, false)?;
            }
        }
    }
    Ok(())
}

struct Bsp {
    points: Vec<Point>,
    faces: Vec<(usize, usize, usize)>,
    flags: Vec<i32>,
    indices: Vec<usize>,
}

// Для кисти достаточно пройти таблицы до ссылки на Polys без копирования вершин.
fn read_bsp(r: &mut Reader<'_>, origin: Point, collect: bool, surface_tail: usize) -> Result<Bsp> {
    r.take(41)?;
    let n = r.count(4_000_000)?;
    r.take(n * 12)?;
    let mut points = Vec::new();
    let count = r.count(4_000_000)?;
    if !collect {
        r.take(count * 12)?;
    } else {
        for _ in 0..count {
            let mut point = subtract(r.point()?, origin);
            point[2] += CALIBRATION;
            points.push(point);
        }
    }
    let mut faces = Vec::new();
    for _ in 0..r.count(2_000_000)? {
        r.take(25)?;
        let start = r.ci()?;
        let surface = r.ci()?;
        for _ in 0..5 {
            r.ci()?;
        }
        r.take(32)?;
        r.ci()?;
        r.ci()?;
        let count = r.byte()?;
        r.take(20)?;
        if collect && count >= 3 && surface >= 0 && start >= 0 {
            faces.push((start as usize, surface as usize, count as usize));
        }
    }
    let mut flags = Vec::new();
    for _ in 0..r.count(2_000_000)? {
        r.ci()?;
        let flag = r.int()?;
        if collect {
            flags.push(flag);
        }
        for _ in 0..6 {
            r.ci()?;
        }
        r.take(surface_tail)?;
    }
    let mut indices = Vec::new();
    for _ in 0..r.count(6_000_000)? {
        let index = r.ci()?;
        if collect {
            indices.push(index as usize);
        }
        r.ci()?;
    }
    Ok(Bsp {
        points,
        faces,
        flags,
        indices,
    })
}

fn model(map: &Package, e: &Export, origin: Point, grid: &mut Grid) -> Result<()> {
    let (_, mut r) = map.props(e)?;
    let Bsp {
        points,
        faces,
        flags,
        indices,
    } = read_bsp(&mut r, origin, true, map.surface_tail)?;
    for (start, face, count) in faces {
        if flags.get(face).ok_or("Недопустимая поверхность BSP")? & 0x04000000 != 0
        {
            continue;
        }
        let polygon = indices
            .get(start..start + count)
            .ok_or("Нет полигона BSP")?;
        polygon_fan(
            polygon
                .iter()
                .map(|&i| points.get(i).copied().ok_or_else(|| "Нет точки BSP".into())),
            |tri| {
                if tri.iter().all(|v| v[2] >= 16376. + CALIBRATION)
                    || tri.iter().all(|v| v[2] <= -16376. + CALIBRATION)
                {
                    return Ok(());
                }
                if tri.iter().any(|a| {
                    tri.iter()
                        .any(|b| (a[0] - b[0]).abs().max((a[1] - b[1]).abs()) > 16384.)
                }) {
                    return Ok(());
                }
                grid.add(tri, false)
            },
        )?;
    }
    Ok(())
}
fn polygon_fan(
    mut points: impl Iterator<Item = Result<Point>>,
    mut add: impl FnMut(Triangle) -> Result<()>,
) -> Result<()> {
    let first = points.next().ok_or("Пустой полигон")??;
    let mut last = points.next().ok_or("Отсутствует ребро")??;
    for point in points {
        let next = point?;
        add([first, last, next])?;
        last = next;
    }
    Ok(())
}
fn polys_reference(mut model: Reader<'_>, surface_tail: usize) -> Result<i32> {
    read_bsp(&mut model, [0.; 3], false, surface_tail)?;
    // В проверенном профиле Interlude за таблицей индексов идут восемь служебных байтов.
    model.take(8)?;
    model.ci()
}

fn volume(map: &Package, p: &Props<'_>, origin: Point, grid: &mut Grid) -> Result<bool> {
    let id = p.reference("Brush")?;
    if id == 0 {
        return Ok(false);
    }
    let export = |index: i32, class: &str| {
        usize::try_from(index)
            .ok()
            .and_then(|i| i.checked_sub(1))
            .and_then(|i| map.exports.get(i))
            .filter(|e| map.object(e.class) == class)
            .ok_or_else(|| format!("Brush={id}: ожидался экспорт {class} с индексом {index}"))
    };
    let actor = Placement::new(map, p, origin, true)?;
    let (_, model) = map.props(export(id, "Model")?)?;
    let mut bounds = model;
    let min = bounds.point()?;
    let max = bounds.point()?;
    let reference = polys_reference(model, map.surface_tail)?;
    let polys = export(reference, "Polys")?;
    let (_, mut r) = map.props(polys)?;
    let n = r.int()?;
    if n <= 0 {
        return Err(format!("Пустая геометрия Brush={id} Polys={reference}"));
    }
    let mut low = [f64::INFINITY; 3];
    let mut high = [f64::NEG_INFINITY; 3];
    r.take(4)?;
    for _ in 0..n {
        let count = r.count(256)?;
        r.take(48)?;
        polygon_fan(
            (0..count).map(|_| {
                let v = r.point()?;
                for axis in 0..3 {
                    low[axis] = low[axis].min(v[axis]);
                    high[axis] = high[axis].max(v[axis]);
                }
                Ok(actor.apply(v))
            }),
            |tri| grid.add(tri, true),
        )?;
        r.take(4)?;
        for _ in 0..5 {
            r.ci()?;
        }
        r.take(8)?;
    }
    // Сравниваем в локальных координатах. При ошибке Grid региона отбрасывается.
    if min != low || max != high {
        return Err(format!(
            "Границы Brush={id} и Polys={reference} различаются"
        ));
    }
    Ok(true)
}

pub(super) fn generate(
    path: &Path,
    id: Region,
    width: impl Fn() -> usize,
) -> RegionResult<(Vec<u8>, String)> {
    let root = path
        .parent()
        .and_then(Path::parent)
        .ok_or("Нет корня клиента")?;
    let origin = [
        (f64::from(id.0) - 20.) * 32768.,
        (f64::from(id.1) - 18.) * 32768.,
        0.,
    ];
    let map = Package::load(path)?;
    let terrain = terrain(root, &map, id, origin)?;
    let mut grid = Grid::new();
    let mut groups = BTreeMap::<&str, BTreeMap<&str, Vec<Placement>>>::new();
    let mut actors = 0;
    let mut volumes = 0;
    let mut empty_brushes = 0;
    for e in &map.exports {
        match map.object(e.class) {
            "StaticMeshActor" => {
                let (p, _) = map.props(e)?;
                if !["bCollideActors", "bBlockActors", "bBlockPlayers"]
                    .iter()
                    .all(|k| p.enabled(k))
                {
                    continue;
                }
                let id = p.reference("StaticMesh")?;
                if id == 0 {
                    continue;
                }
                let library = if id < 0 { map.library(id)? } else { "" };
                groups
                    .entry(library)
                    .or_default()
                    .entry(map.object(id))
                    .or_default()
                    .push(Placement::new(&map, &p, origin, false)?);
                actors += 1;
            }
            "BlockingVolume" => {
                let (p, _) = map.props(e)?;
                if volume(&map, &p, origin, &mut grid)
                    .map_err(|err| format!("{}: {err}", map.name(e.name)))?
                {
                    volumes += 1;
                } else {
                    empty_brushes += 1;
                }
            }
            _ => {}
        }
    }
    if let Some(main) = map
        .exports
        .iter()
        .filter(|e| map.object(e.class) == "Model")
        .max_by_key(|e| e.size)
    {
        model(&map, main, origin, &mut grid)?;
    }
    for (library, objects) in groups {
        let loaded;
        let package = if library.is_empty() {
            &map
        } else {
            let file = root.join("StaticMeshes").join(format!("{library}.usx"));
            if !file.try_exists().map_err(super::error)? {
                return Err(RegionError::Missing(format!(
                    "Нет пакета моделей {}",
                    file.display()
                )));
            }
            loaded = Package::load(&file)?;
            &loaded
        };
        let mut index = BTreeMap::new();
        for e in &package.exports {
            if package.object(e.class) == "StaticMesh" {
                index.entry(package.name(e.name)).or_insert(e);
            }
        }
        for (name, placements) in objects {
            let e = if let Some(exact) = index.get(name) {
                *exact
            } else {
                let mut candidates = index
                    .iter()
                    .filter(|(key, _)| key.eq_ignore_ascii_case(name));
                let (_, &matched) = candidates
                    .next()
                    .ok_or_else(|| format!("Нет меша {library}.{name}"))?;
                if candidates.next().is_some() {
                    return Err(format!("Неоднозначное имя меша {library}.{name}").into());
                }
                matched
            };
            mesh(package, e, &placements, &mut grid)
                .map_err(|e| format!("{library}.{name}: {e}"))?;
        }
    }
    Ok((
        grid.render(&terrain, width())?,
        format!("actors={actors} volumes={volumes} empty_brushes={empty_brushes}"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_reference_follows_variable_tables() {
        // Один вектор, две точки, один узел BSP и пара индексов.
        let mut bytes = vec![0; 41];
        bytes.push(1);
        bytes.extend([0; 12]);
        bytes.push(2);
        bytes.extend([0; 24]);
        bytes.push(1);
        bytes.extend([0; 25 + 7 + 32 + 2 + 21]);
        bytes.extend([0, 1, 0x40, 1, 0x81]);
        bytes.extend([0; 8]);
        bytes.push(0x6b);
        assert!(polys_reference(Reader(&bytes), 24).is_err());
        bytes.push(7);
        bytes.extend([0; 192]);
        assert_eq!(polys_reference(Reader(&bytes), 24).unwrap(), 491);
    }

    #[test]
    #[ignore = "нужны карты Interlude из каталога Maps"]
    fn interlude_volumes() {
        let dir = std::env::var_os("EIDOLON_MAPS_SAMPLE").expect("Укажите EIDOLON_MAPS_SAMPLE");
        let mut maps = 0;
        let mut volumes = 0;
        let mut empty = 0;
        for file in std::fs::read_dir(dir).unwrap() {
            let path = file.unwrap().path();
            let name = path.file_stem().unwrap().to_string_lossy();
            let Some((x, y)) = name.split_once('_') else {
                continue;
            };
            let (Ok(x), Ok(y)) = (x.parse::<u8>(), y.parse::<u8>()) else {
                continue;
            };
            if !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("unr"))
            {
                continue;
            }
            let origin = [
                (f64::from(x) - 20.) * 32768.,
                (f64::from(y) - 18.) * 32768.,
                0.,
            ];
            let map = Package::load(&path).unwrap();
            let mut grid = Grid::new();
            let main = map
                .exports
                .iter()
                .filter(|e| map.object(e.class) == "Model")
                .max_by_key(|e| e.size)
                .unwrap();
            model(&map, main, origin, &mut grid).unwrap_or_else(|err| panic!("{name} BSP: {err}"));
            maps += 1;
            for e in &map.exports {
                if map.object(e.class) == "BlockingVolume" {
                    let (p, _) = map.props(e).unwrap();
                    if volume(&map, &p, origin, &mut grid)
                        .unwrap_or_else(|err| panic!("{name} {}: {err}", map.name(e.name)))
                    {
                        volumes += 1;
                    } else {
                        empty += 1;
                    }
                }
            }
        }
        eprintln!("maps={maps} volumes={volumes} empty={empty}");
        assert_eq!((maps, volumes, empty), (153, 1869, 1));
    }
}
