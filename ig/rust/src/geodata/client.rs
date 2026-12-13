//! Извлечение геометрии Interlude. Пакеты мешей читаются по очереди,
//! один раз на группу акторов региона. Карты и текстуры только для чтения.
use super::geometry::{subtract, Grid, Point, Terrain, Triangle, CALIBRATION};
use super::package::{Export, Package, Props, Reader};
use super::{Region, Result};
use std::collections::BTreeMap;
use std::path::Path;

fn terrain(root: &Path, map: &Package, id: Region, origin: Point) -> Result<Terrain> {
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
    let mut visible = Vec::new();
    if let Some(mut bitmap) = props.get("QuadVisibilityBitmap") {
        let n = bitmap.count(65536)?;
        for _ in 0..n {
            visible.push(bitmap.int()? as u32);
        }
    }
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
    for path in paths {
        if !path.try_exists().map_err(super::error)? {
            continue;
        }
        let package = Package::load(&path)?;
        for e in &package.exports {
            if package.object(e.class) != "Texture" || package.name(e.name) != name {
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
                visible,
            });
        }
    }
    Err(format!("Нет карты высот {name} в Textures"))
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
        let size = data.word()? as usize * 3;
        data.take(2)?;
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

fn model(map: &Package, e: &Export, origin: Point, grid: &mut Grid) -> Result<()> {
    let (_, mut r) = map.props(e)?;
    r.take(41)?;
    let n = r.count(4_000_000)?;
    r.take(n * 12)?;
    let mut points = Vec::new();
    for _ in 0..r.count(4_000_000)? {
        let mut point = subtract(r.point()?, origin);
        point[2] += CALIBRATION;
        points.push(point);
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
        if count >= 3 && surface >= 0 && start >= 0 {
            faces.push((start as usize, surface as usize, count as usize));
        }
    }
    let mut flags = Vec::new();
    for _ in 0..r.count(2_000_000)? {
        r.ci()?;
        flags.push(r.int()?);
        for _ in 0..6 {
            r.ci()?;
        }
        r.take(24)?;
    }
    let mut indices = Vec::new();
    for _ in 0..r.count(6_000_000)? {
        indices.push(r.ci()? as usize);
        r.ci()?;
    }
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
fn volume(map: &Package, p: &Props<'_>, origin: Point, grid: &mut Grid) -> Result<()> {
    let id = p.reference("Brush")?;
    if id <= 0 {
        return Ok(());
    }
    let actor = Placement::new(map, p, origin, true)?;
    let polys = map
        .exports
        .iter()
        .enumerate()
        .filter(|(_, e)| map.object(e.class) == "Polys")
        .filter_map(|(i, e)| {
            let distance = (i + 1).abs_diff(id as usize);
            if e.group == id {
                Some((0, e))
            } else if distance <= 4 {
                Some((distance, e))
            } else {
                None
            }
        })
        .min_by_key(|pair| pair.0)
        .ok_or("Не найдена геометрия BlockingVolume")?
        .1;
    let (_, mut r) = map.props(polys)?;
    let n = r.int()?;
    r.take(4)?;
    for _ in 0..n {
        let count = r.count(256)?;
        r.take(48)?;
        polygon_fan(
            (0..count).map(|_| r.point().map(|v| actor.apply(v))),
            |tri| grid.add(tri, true),
        )?;
        r.take(4)?;
        for _ in 0..5 {
            r.ci()?;
        }
        r.take(8)?;
    }
    Ok(())
}

pub(super) fn generate(path: &Path, id: Region) -> Result<(Vec<u8>, String)> {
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
                volume(&map, &p, origin, &mut grid)?;
                volumes += 1;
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
            loaded = Package::load(&root.join("StaticMeshes").join(format!("{library}.usx")))?;
            &loaded
        };
        let mut index = BTreeMap::new();
        for e in &package.exports {
            if package.object(e.class) == "StaticMesh" {
                index.entry(package.name(e.name)).or_insert(e);
            }
        }
        for (name, placements) in objects {
            let e = index
                .get(name)
                .ok_or_else(|| format!("Нет меша {library}.{name}"))?;
            mesh(package, e, &placements, &mut grid)
                .map_err(|e| format!("{library}.{name}: {e}"))?;
        }
    }
    Ok((
        grid.render(&terrain)?,
        format!("actors={actors} volumes={volumes}"),
    ))
}
