use super::*;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

static DIRECTORY_COUNTER: AtomicU32 = AtomicU32::new(0);

const REGION_X: i32 = 17;
const REGION_Y: i32 = 22;
const FLOOR: i32 = 800;
const OPEN: u8 = FLAG_ALL;

struct TestRegion {
    directory: PathBuf,
}

impl TestRegion {
    fn new() -> Self {
        let counter = DIRECTORY_COUNTER.fetch_add(1, Ordering::Relaxed);
        let directory = std::env::temp_dir().join(format!(
            "eidolon-navigation-{}-{counter}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        Self { directory }
    }

    fn write(&self, surface: impl Fn(i32, i32) -> Vec<(i32, u8)>) {
        self.write_region(REGION_X, REGION_Y, surface);
    }

    fn write_region(
        &self,
        region_x: i32,
        region_y: i32,
        surface: impl Fn(i32, i32) -> Vec<(i32, u8)>,
    ) {
        let mut bytes = Vec::new();
        for block_x in 0..BLOCKS_PER_REGION {
            for block_y in 0..BLOCKS_PER_REGION {
                let mut cells = Vec::with_capacity(64);
                for cell_x in 0..8 {
                    for cell_y in 0..8 {
                        let geo_x = (block_x * 8 + cell_x) as i32;
                        let geo_y = (block_y * 8 + cell_y) as i32;
                        cells.push(surface(geo_x, geo_y));
                    }
                }
                write_block(&mut bytes, &cells);
            }
        }
        fs::write(self.file(region_x, region_y), bytes).unwrap();
    }

    fn write_file(&self, region_x: i32, region_y: i32, bytes: &[u8]) {
        fs::write(self.file(region_x, region_y), bytes).unwrap();
    }

    fn file(&self, region_x: i32, region_y: i32) -> PathBuf {
        self.directory.join(format!("{region_x}_{region_y}.l2j"))
    }

    fn navigator(&self) -> Navigator {
        Navigator::new(&self.directory)
    }
}

impl Drop for TestRegion {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}

fn write_block(bytes: &mut Vec<u8>, cells: &[Vec<(i32, u8)>]) {
    let flat = cells
        .iter()
        .all(|cell| cell.len() == 1 && cell[0].1 == OPEN && cell[0].0 == cells[0][0].0);
    if flat {
        bytes.push(0);
        bytes.extend((cells[0][0].0 as i16).to_le_bytes());
        return;
    }
    if cells.iter().all(|cell| cell.len() == 1) {
        bytes.push(1);
        for cell in cells {
            bytes.extend(encode_cell(cell[0].0, cell[0].1).to_le_bytes());
        }
        return;
    }
    bytes.push(2);
    for cell in cells {
        bytes.push(cell.len() as u8);
        for &(height, nswe) in cell {
            bytes.extend(encode_cell(height, nswe).to_le_bytes());
        }
    }
}

fn encode_cell(height: i32, nswe: u8) -> i16 {
    ((((height << 1) as u16) & 0xFFF0) | u16::from(nswe)) as i16
}

fn world_of(geo_x: i32, geo_y: i32, z: i32) -> Position {
    world_at(REGION_X, REGION_Y, geo_x, geo_y, z)
}

fn world_at(region_x: i32, region_y: i32, geo_x: i32, geo_y: i32, z: i32) -> Position {
    [
        WORLD_X_MIN + (region_x - TILE_X_MIN) * REGION_CELLS * CELL_SIZE + geo_x * CELL_SIZE + 8,
        WORLD_Y_MIN + (region_y - TILE_Y_MIN) * REGION_CELLS * CELL_SIZE + geo_y * CELL_SIZE + 8,
        z,
    ]
}

fn flat_region() -> TestRegion {
    let region = TestRegion::new();
    region.write(|_, _| vec![(FLOOR, OPEN)]);
    region
}

fn horizontal_distance(first: Position, second: Position) -> u32 {
    let dx = i64::from(first[0] - second[0]);
    let dy = i64::from(first[1] - second[1]);
    ((dx * dx + dy * dy) as f64).sqrt() as u32
}

fn found(route: Route) -> Vec<Position> {
    match route {
        Route::Found(waypoints) => waypoints,
        other => panic!("ожидался найденный путь, получено {other:?}"),
    }
}

#[test]
fn decodes_cell_height_and_directions() {
    for (height, nswe) in [(-3120, FLAG_N), (0, OPEN), (16376, FLAG_E | FLAG_W)] {
        let surface = decode_cell(encode_cell(height, nswe));
        assert_eq!(surface.height, height, "высота {height}");
        assert_eq!(surface.nswe, nswe, "маска {height}");
    }
}

#[test]
fn flat_ground_gives_short_route() {
    let region = flat_region();
    let from = world_of(100, 100, FLOOR);
    let to = world_of(140, 100, FLOOR);
    let waypoints = found(region.navigator().route(from, to, 30).unwrap());
    assert!(!waypoints.is_empty());
    assert!(horizontal_distance(*waypoints.last().unwrap(), to) <= 30);
    assert!(waypoints.iter().all(|point| point[2] == FLOOR));
    // Прямой участок не должен дробиться на каждый шаг сетки.
    assert!(waypoints.len() <= 2, "точек пути: {}", waypoints.len());
}

#[test]
fn wall_is_bypassed_through_the_only_opening() {
    let region = TestRegion::new();
    let opening_y = 112;
    region.write(|geo_x, geo_y| {
        let wall = geo_x == 120 && geo_y != opening_y;
        if wall {
            return vec![(FLOOR, 0)];
        }
        if geo_x == 119 && geo_y != opening_y {
            return vec![(FLOOR, OPEN & !FLAG_E)];
        }
        if geo_x == 121 && geo_y != opening_y {
            return vec![(FLOOR, OPEN & !FLAG_W)];
        }
        vec![(FLOOR, OPEN)]
    });
    let from = world_of(100, 100, FLOOR);
    let to = world_of(140, 100, FLOOR);
    let waypoints = found(region.navigator().route(from, to, 30).unwrap());
    let opening = world_of(120, opening_y, FLOOR);
    assert!(
        waypoints
            .iter()
            .any(|point| horizontal_distance(*point, opening) <= 48),
        "маршрут не прошёл через проём: {waypoints:?}"
    );
    assert!(horizontal_distance(*waypoints.last().unwrap(), to) <= 30);
}

#[test]
fn closed_wall_has_no_route() {
    let region = TestRegion::new();
    region.write(|geo_x, geo_y| {
        if !(80..=160).contains(&geo_x) || !(80..=160).contains(&geo_y) {
            return vec![(FLOOR, 0)];
        }
        if geo_x == 120 {
            return vec![(FLOOR, 0)];
        }
        if geo_x == 119 {
            return vec![(FLOOR, OPEN & !FLAG_E)];
        }
        if geo_x == 121 {
            return vec![(FLOOR, OPEN & !FLAG_W)];
        }
        vec![(FLOOR, OPEN)]
    });
    let from = world_of(100, 100, FLOOR);
    let to = world_of(140, 100, FLOOR);
    assert_eq!(
        region.navigator().route(from, to, 30).unwrap(),
        Route::Unreachable
    );
}

#[test]
fn missing_region_on_a_detour_is_not_reported_as_unreachable() {
    let region = TestRegion::new();
    // Узкий коридор у восточной границы региона. Стена делит его так, что
    // обойти её можно только через соседний регион, файла которого нет.
    // Предварительная проверка прямоугольника этот выход не видит.
    region.write(|geo_x, geo_y| {
        let corridor = (2030..=2047).contains(&geo_x) && (2000..=2040).contains(&geo_y);
        if corridor && geo_y != 2020 {
            return vec![(FLOOR, OPEN)];
        }
        vec![(FLOOR, 0)]
    });
    let from = world_of(2030, 2010, FLOOR);
    let to = world_of(2030, 2030, FLOOR);
    assert_eq!(
        region.navigator().route(from, to, 30).unwrap(),
        Route::UnknownArea
    );
}

#[test]
fn missing_region_is_not_reported_as_unreachable() {
    let region = TestRegion::new();
    let from = world_of(100, 100, FLOOR);
    let to = world_of(140, 100, FLOOR);
    assert_eq!(
        region.navigator().route(from, to, 30).unwrap(),
        Route::UnknownArea
    );
}

#[test]
fn truncated_region_is_a_diagnosed_error() {
    let region = TestRegion::new();
    region.write_file(REGION_X, REGION_Y, &[0, 0x20, 0x03]);
    let from = world_of(100, 100, FLOOR);
    let to = world_of(140, 100, FLOOR);
    let error = region.navigator().route(from, to, 30).unwrap_err();
    assert!(error.starts_with("ERR-IG-034"), "получено: {error}");
}

#[test]
fn goal_on_another_floor_is_not_reached() {
    let region = TestRegion::new();
    let upper_floor = FLOOR + 600;
    region.write(|geo_x, geo_y| {
        // Проверяемая область ограничена стенами, чтобы поиск завершился
        // быстро. Верхний слой есть только в ячейке цели и ни с чем не
        // соединён.
        let inside = (90..=110).contains(&geo_x) && (90..=110).contains(&geo_y);
        if !inside {
            return vec![(FLOOR, 0)];
        }
        if geo_x == 105 && geo_y == 100 {
            return vec![(upper_floor, OPEN), (FLOOR, OPEN)];
        }
        vec![(FLOOR, OPEN)]
    });
    let from = world_of(100, 100, FLOOR);
    let to = world_of(105, 100, upper_floor);
    assert_eq!(
        region.navigator().route(from, to, 30).unwrap(),
        Route::Unreachable
    );
}

#[test]
fn route_crosses_region_boundary_when_both_files_exist() {
    let region = TestRegion::new();
    let east = REGION_X + 1;
    region.write_region(REGION_X, REGION_Y, |_, _| vec![(FLOOR, OPEN)]);
    region.write_region(east, REGION_Y, |_, _| vec![(FLOOR, OPEN)]);
    let from = world_at(REGION_X, REGION_Y, REGION_CELLS - 20, 100, FLOOR);
    let to = world_at(east, REGION_Y, 20, 100, FLOOR);
    let waypoints = found(region.navigator().route(from, to, 30).unwrap());
    assert!(horizontal_distance(*waypoints.last().unwrap(), to) <= 30);
}

#[test]
fn missing_region_on_the_way_is_unknown_area() {
    let region = flat_region();
    // Соседний регион не поставлен: отсутствие данных не должно выглядеть
    // как доказанный тупик.
    let to = world_at(REGION_X + 1, REGION_Y, 20, 100, FLOOR);
    let from = world_of(REGION_CELLS - 20, 100, FLOOR);
    assert_eq!(
        region.navigator().route(from, to, 30).unwrap(),
        Route::UnknownArea
    );
}

#[test]
fn high_step_without_passage_has_no_route() {
    let region = TestRegion::new();
    let upper_floor = FLOOR + 200;
    region.write(|geo_x, geo_y| {
        if !(80..=160).contains(&geo_x) || !(80..=160).contains(&geo_y) {
            return vec![(FLOOR, 0)];
        }
        if geo_x >= 120 {
            return vec![(upper_floor, OPEN)];
        }
        vec![(FLOOR, OPEN)]
    });
    let from = world_of(100, 100, FLOOR);
    let to = world_of(140, 100, upper_floor);
    assert_eq!(
        region.navigator().route(from, to, 30).unwrap(),
        Route::Unreachable
    );
}

#[test]
fn deep_drop_without_passage_has_no_route() {
    let region = TestRegion::new();
    let lower_floor = FLOOR - 200;
    region.write(|geo_x, geo_y| {
        if !(80..=160).contains(&geo_x) || !(80..=160).contains(&geo_y) {
            return vec![(FLOOR, 0)];
        }
        if geo_x >= 120 {
            return vec![(lower_floor, OPEN)];
        }
        vec![(FLOOR, OPEN)]
    });
    let from = world_of(100, 100, FLOOR);
    let to = world_of(140, 100, lower_floor);
    assert_eq!(
        region.navigator().route(from, to, 30).unwrap(),
        Route::Unreachable
    );
}

// Проверка на публичном наборе H5
// (https://github.com/rocoder/l2j-geodata) по координатам живого прогона
// 0.2.32. Набор не входит в репозиторий: укажите каталог с `17_22.l2j`
// и соседними регионами в `EIDOLON_GEODATA_SAMPLE`.
#[test]
#[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
fn public_geodata_sample_around_last_live_run() {
    let directory = std::env::var("EIDOLON_GEODATA_SAMPLE")
        .expect("укажите EIDOLON_GEODATA_SAMPLE с файлами XX_YY.l2j");
    let mut navigator = Navigator::new(directory);
    let own = [-84984, 149880, -3120];
    match navigator.surface_at(own, Level::Nearest).unwrap() {
        CellState::Surface(surface) => {
            assert_eq!(surface.height, -3120);
            assert_eq!(surface.nswe, OPEN);
        }
        _ => panic!("внешняя геодата не содержит поверхность под персонажем"),
    }
    // Прямой проход к этой цели сервер заменил доступной точкой в 85
    // единицах: маршрут обязан обойти стену, а не пересечь её.
    let target = [-84661, 149989, -3127];
    let waypoints = found(navigator.route(own, target, 30).unwrap());
    assert!(horizontal_distance(*waypoints.last().unwrap(), target) <= 30);
    let direct = f64::from(horizontal_distance(own, target));
    let travelled: f64 = waypoints
        .windows(2)
        .map(|pair| f64::from(horizontal_distance(pair[0], pair[1])))
        .sum();
    assert!(
        travelled > direct * 2.0,
        "маршрут {travelled:.0} не обходит стену при прямой {direct:.0}"
    );
}
