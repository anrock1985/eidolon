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
fn waypoint_must_be_inside_the_three_dimensional_radius() {
    let region = flat_region();
    let from = world_of(100, 100, FLOOR);
    let to = world_of(120, 100, FLOOR + 48);
    let waypoints = found(region.navigator().route(from, to, 80).unwrap());
    assert!(crate::world::distance_squared(*waypoints.last().unwrap(), to) <= 80 * 80);
}

#[test]
fn approach_from_outside_radius_can_finish_in_the_starting_cell() {
    let region = flat_region();
    let center = world_of(100, 100, FLOOR);
    let mut origin = center;
    origin[0] -= 1;
    let target = world_of(105, 100, FLOOR);
    let route = region.navigator().route(origin, target, 80).unwrap();
    assert_eq!(route, Route::Found(vec![center]));
}

#[test]
fn temporary_block_changes_the_path_only_for_this_approach() {
    let region = flat_region();
    let from = world_of(100, 100, FLOOR);
    let to = world_of(112, 100, FLOOR);
    let mut navigator = region.navigator();
    let direct = found(navigator.route(from, to, 30).unwrap());
    assert_eq!(direct.len(), 1);
    assert!(navigator.block_exit(from, direct[0]).unwrap());
    assert!(!navigator.can_walk(from, direct[0]).unwrap());
    assert!(!navigator.block_exit(from, direct[0]).unwrap());

    let detour = found(navigator.route(from, to, 30).unwrap());
    let mut position = from;
    for point in detour {
        assert!(navigator.can_walk(position, point).unwrap());
        position = point;
    }
    assert!(distance_squared(position, to) <= 30 * 30);
    navigator.reset_obstacles();
    assert_eq!(navigator.route(from, to, 30).unwrap(), Route::Found(direct));
}

#[test]
fn a_wall_inside_the_radius_prevents_arrival_and_corner_cutting() {
    let region = TestRegion::new();
    region.write(|x, y| {
        let flags = if x == 100 && (98..=102).contains(&y) {
            OPEN & !FLAG_E
        } else {
            OPEN
        };
        vec![(FLOOR, flags)]
    });
    let from = world_of(100, 100, FLOOR);
    let target = world_of(101, 100, FLOOR);
    let mut navigator = region.navigator();
    assert!(!navigator.can_walk(from, target).unwrap());
    assert!(!navigator.can_walk(from, world_of(101, 101, FLOOR)).unwrap());
    let path = found(navigator.route(from, target, 30).unwrap());
    assert!(!path.is_empty());
    let last = *path.last().unwrap();
    assert!(navigator.can_walk(last, target).unwrap());
    assert!(distance_squared(last, target) <= 30 * 30);
}

#[test]
fn segment_checks_the_actual_offset_within_the_cell() {
    // У старта y на одну единицу ниже границы клетки. Сначала пересекаем
    // горизонтальную границу, хотя основное направление движения восточное.
    let steps: Vec<_> = line_steps([1, 15, 0], [42, 24, 0]).collect();
    assert_eq!(steps, [(0, 1), (1, 0), (1, 0)]);
    let reverse: Vec<_> = line_steps([42, 24, 0], [1, 15, 0]).collect();
    assert_eq!(reverse, [(-1, 0), (-1, 0), (0, -1)]);
}

#[test]
fn reverse_search_preserves_a_one_way_drop_on_a_layered_cell() {
    let region = TestRegion::new();
    region.write(|x, y| match (x, y) {
        (100, 100) => vec![(FLOOR, FLAG_E), (FLOOR + MAX_DROP, FLAG_E)],
        (101, 100) => vec![(FLOOR, 0)],
        _ => vec![(FLOOR, 0)],
    });
    let mut navigator = region.navigator();
    let high = navigator
        .node_at(world_of(100, 100, FLOOR + MAX_DROP))
        .unwrap()
        .unwrap();
    let low = navigator
        .node_at(world_of(101, 100, FLOOR))
        .unwrap()
        .unwrap();
    assert!(!navigator.sealed_goal(high, low).unwrap());
    assert!(navigator.sealed_goal(low, high).unwrap());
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
fn sealed_room_has_no_route() {
    let region = TestRegion::new();
    // Комната с глухими стенами: снаружи открытое поле, внутрь входа нет.
    // Стена — кольцо высотой выше предела подъёма: войти в него и выйти
    // изнутри нельзя ни по маске, ни по перепаду высоты.
    let wall_height = FLOOR + MAX_CLIMB + 400;
    region.write(|geo_x, geo_y| {
        let inside = (1000..=1006).contains(&geo_x) && (1000..=1006).contains(&geo_y);
        let wall = (999..=1007).contains(&geo_x) && (999..=1007).contains(&geo_y) && !inside;
        if wall {
            vec![(wall_height, OPEN)]
        } else {
            vec![(FLOOR, OPEN)]
        }
    });
    let from = world_of(995, 995, FLOOR);
    let to = world_of(1003, 1003, FLOOR);
    // Поиск ограничен полями вокруг старта и цели: недостижимая цель не
    // должна приводить к перебору всего региона.
    assert_eq!(
        region.navigator().route(from, to, 10).unwrap(),
        Route::Unreachable
    );
}

#[test]
fn detour_beyond_the_first_search_margin_still_finds_route() {
    let region = TestRegion::new();
    // Стена длиннее первого поля поиска: обход находится только на втором
    // проходе, когда поле расширено.
    region.write(|geo_x, geo_y| {
        if geo_x == 1020 && (970..=1030).contains(&geo_y) {
            return vec![(FLOOR, OPEN & !FLAG_E)];
        }
        if geo_x == 1021 && (970..=1030).contains(&geo_y) {
            return vec![(FLOOR, OPEN & !FLAG_W)];
        }
        vec![(FLOOR, OPEN)]
    });
    let from = world_of(1000, 1000, FLOOR);
    let to = world_of(1040, 1000, FLOOR);
    let waypoints = found(region.navigator().route(from, to, 30).unwrap());
    assert!(
        waypoints.len() > 2,
        "обход должен содержать поворотные точки"
    );
    let direct = f64::from(horizontal_distance(from, to));
    // Первая точка маршрута — уже поворот: персонаж стартует из `from`.
    let mut previous = from;
    let travelled: f64 = waypoints
        .iter()
        .map(|point| {
            let distance = f64::from(horizontal_distance(previous, *point));
            previous = *point;
            distance
        })
        .sum();
    assert!(
        travelled > direct * 1.5,
        "маршрут {travelled:.0} не обходит стену при прямой {direct:.0}"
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

#[test]
fn client_height_of_0_2_75_leads_to_a_wide_landing_without_joining_floors() {
    let region = TestRegion::new();
    region.write(|x, y| {
        let lower = (FLOOR - 192, OPEN);
        if y >= 110 {
            if x >= 200 {
                return vec![(FLOOR, OPEN)];
            }
            return vec![(FLOOR, OPEN), lower];
        }
        if x == 150 && y == 105 {
            return vec![(lower.0, 0)];
        }
        vec![lower]
    });
    let mut nav = region.navigator();
    let start = world_of(100, 101, FLOOR - 10);
    let bounds = CityBounds {
        center: [start[0], start[1]],
        radius: 4096,
    };
    let landing = world_of(100, 111, start[2]);
    assert_eq!(nav.threshold_start(start, bounds).unwrap(), Some(landing));
    assert!(!nav.has_start_layer(start).unwrap());
    assert!(!nav.can_walk(start, landing).unwrap());
    assert!(nav.has_start_layer(landing).unwrap());

    nav.update_actors(std::iter::once(world_of(100, 105, FLOOR)));
    assert_eq!(nav.threshold_start(start, bounds).unwrap(), None);
    nav.update_actors(std::iter::empty());
    // Закрытая клетка, обрыв без продолжения нижнего слоя и неверная высота.
    for blocked in [
        world_of(150, 101, FLOOR),
        world_of(210, 101, FLOOR),
        world_of(100, 101, FLOOR + 80),
        world_of(100, 101, FLOOR - 192),
    ] {
        assert_eq!(nav.threshold_start(blocked, bounds).unwrap(), None);
    }
}

#[test]
fn field_ramp_stays_straight_but_a_crest_needs_an_intermediate_command() {
    let region = TestRegion::new();
    region.write(|x, _| {
        let rise = (16 - (116 - x).abs()).max(0) * 8;
        vec![(FLOOR + rise, OPEN)]
    });
    let mut nav = region.navigator();
    let start = world_of(100, 100, FLOOR);
    let summit = world_of(116, 100, FLOOR + 128);
    let end = world_of(132, 100, FLOOR);
    assert_eq!(found(nav.route(start, summit, 0).unwrap()), [summit]);
    assert_eq!(found(nav.route(summit, end, 0).unwrap()), [end]);
    assert!(!nav.can_walk(start, end).unwrap());
    assert!(!nav.can_merge(start, end).unwrap());
    let path = found(nav.route(start, end, 0).unwrap());
    assert!(path.iter().any(|point| point[2] >= FLOOR + 80), "{path:?}");
    assert_eq!(path.last(), Some(&end));
    let mut previous = start;
    for point in path {
        assert!(nav.can_walk(previous, point).unwrap());
        previous = point;
    }
    nav.remember_route(vec![start, end]);
    assert_eq!(nav.reuse_route(start, end, 0).unwrap(), None);
}

#[test]
fn field_diagonal_cannot_combine_two_drops_or_climbs_into_one() {
    let region = TestRegion::new();
    region.write(|x, y| {
        let start_y = if y < 150 { 100 } else { 160 };
        let step = i32::from(x > 100) + i32::from(y > start_y);
        let rise = if y < 150 { -64 } else { 32 };
        vec![(FLOOR + step * rise, OPEN)]
    });
    let mut nav = region.navigator();
    for (y, change) in [(100, -128), (160, 64)] {
        let from = world_of(100, y, FLOOR);
        let to = world_of(101, y + 1, FLOOR + change);
        let node = nav.node_at(from).unwrap().unwrap();
        assert!(nav.step(node, 1, 0, &mut false).unwrap().is_some());
        assert!(nav.step(node, 0, 1, &mut false).unwrap().is_some());
        assert!(nav.step(node, 1, 1, &mut false).unwrap().is_none());
        assert!(!nav.can_walk(from, to).unwrap());
        let path = found(nav.route(from, to, 0).unwrap());
        assert_eq!(path.len(), 2, "{path:?}");
        assert_eq!(path[1], to);
        assert!(nav.can_walk(from, path[0]).unwrap());
        assert!(nav.can_walk(path[0], to).unwrap());
    }
}

#[test]
fn field_route_prefers_room_beside_a_drop_but_keeps_the_only_ledge() {
    let region = TestRegion::new();
    region.write(|x, y| {
        let cliff = (108..=124).contains(&x) && (y == 99 || y == 199 || y == 201);
        let height = if cliff { FLOOR - 256 } else { FLOOR };
        vec![(height, OPEN)]
    });
    let mut nav = region.navigator();
    let start = world_of(100, 100, FLOOR);
    let end = world_of(132, 100, FLOOR);
    let path = found(nav.route(start, end, 0).unwrap());
    assert!(path.iter().any(|p| p[1] > start[1]), "{path:?}");
    assert!(!nav.can_straighten(start, end).unwrap());
    assert!(!nav.can_merge(start, end).unwrap());
    assert!(!nav.can_turn(start, path[0], end).unwrap());
    let ledge = world_of(110, 200, FLOOR);
    let exit = world_of(120, 200, FLOOR);
    assert_eq!(found(nav.route(ledge, exit, 0).unwrap()), [exit]);
}

#[test]
fn field_escape_can_climb_a_reversible_ramp_to_a_clearing() {
    let region = TestRegion::new();
    region.write(|x, y| {
        let height = FLOOR + (x - 100).clamp(0, 8) * 8;
        let mask = match (x, y) {
            (100, 100) => FLAG_E,
            (101..=107, 100) => FLAG_E | FLAG_W,
            (108.., _) => OPEN,
            _ => 0,
        };
        vec![(height, mask)]
    });
    let mut nav = region.navigator();
    let start = world_of(100, 100, FLOOR);
    assert_eq!(
        nav.small_exit(start, &[]).unwrap(),
        Some(world_of(104, 100, FLOOR + 32))
    );
    let (exit, _) = nav
        .escape_step(start, &[])
        .unwrap()
        .expect("выход по пандусу");
    assert_eq!(exit, world_of(108, 100, FLOOR + 64));
    assert!(nav.can_walk(exit, start).unwrap());
}

#[test]
fn field_route_takes_the_ramp_around_a_cliff_in_both_directions() {
    let region = TestRegion::new();
    region.write(|x, y| {
        let drop = if (112..=116).contains(&y) {
            (x - 110).clamp(0, 20) * 8
        } else if x >= 120 {
            160
        } else {
            0
        };
        vec![(FLOOR - drop, OPEN)]
    });
    let mut nav = region.navigator();
    let top = world_of(100, 100, FLOOR);
    let bottom = world_of(140, 100, FLOOR - 160);
    for (from, to) in [(top, bottom), (bottom, top)] {
        assert!(!nav.can_walk(from, to).unwrap());
        let path = found(nav.route(from, to, 0).unwrap());
        assert_eq!(path.last(), Some(&to));
        assert!(path.iter().any(|p| p[1] >= world_of(100, 112, FLOOR)[1]));
        let mut previous = from;
        for point in path {
            assert!(nav.can_walk(previous, point).unwrap());
            previous = point;
        }
    }
}

#[test]
fn field_route_avoids_a_blocked_trunk_and_a_rock_on_a_slope() {
    let region = TestRegion::new();
    region.write(|x, y| {
        let ground = FLOOR + (x - 100).clamp(0, 32) * 8;
        match (x, y) {
            (108, 100) => vec![(ground, 0)],
            (120..=122, 99..=101) => vec![(ground + 160, OPEN)],
            _ => vec![(ground, OPEN)],
        }
    });
    let mut nav = region.navigator();
    let start = world_of(100, 100, FLOOR);
    let end = world_of(132, 100, FLOOR + 256);
    assert!(!nav.can_walk(start, end).unwrap());
    assert!(!nav.can_walk(start, world_of(112, 100, FLOOR + 96)).unwrap());
    assert!(!nav.can_walk(world_of(112, 100, FLOOR + 96), end).unwrap());
    let path = found(nav.route(start, end, 0).unwrap());
    assert_eq!(path.last(), Some(&end));
    let mut previous = start;
    for point in path {
        assert!(nav.can_walk(previous, point).unwrap());
        assert!(nav.can_walk(point, previous).unwrap());
        previous = point;
    }
}

// Проверка на наборе, собранном из клиента LS [x10] инструментом
// l2-geodata-toolkit, по координатам живого прогона 0.2.32. Набор не входит
// в репозиторий: укажите каталог с `17_22.l2j` в `EIDOLON_GEODATA_SAMPLE`.
#[test]
#[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
fn client_geodata_around_last_live_run() {
    let directory = std::env::var("EIDOLON_GEODATA_SAMPLE")
        .expect("укажите EIDOLON_GEODATA_SAMPLE с файлами XX_YY.l2j");
    let mut navigator = Navigator::new(directory);
    let own = [-84984, 149880, -3120];
    match navigator.surface_at(own, Level::Nearest).unwrap() {
        CellState::Surface(surface) => {
            // Генератор из клиента даёт сдвиг до одной клетки. Важна не
            // абсолютная высота, а совпадение поверхности в пределах шага.
            assert!(
                (surface.height - (-3120)).abs() <= 48,
                "высота {} в точке живого прогона вне допуска 48",
                surface.height
            );
            assert_eq!(surface.nswe, OPEN);
        }
        _ => panic!("геодата не содержит поверхность под персонажем"),
    }
    // Открытое поле в 25 клетках: маршрут должен проходить по геодате.
    let field = [-85384, 149496, -3072];
    let waypoints = found(navigator.route(own, field, 30).unwrap());
    assert!(horizontal_distance(*waypoints.last().unwrap(), field) <= 30);
    // Точка того же живого прогона на этом клиенте оказалась на закрытой
    // террасе. Маршрут обязан закончиться отказом, а не пройти сквозь стену.
    let sealed = [-84661, 149989, -3127];
    assert_eq!(
        navigator.route(own, sealed, 30).unwrap(),
        Route::Unreachable
    );
    // В 0.2.36 та же цель выбрана из другой точки. Проекция пути на плоскость
    // допускала финиш на 121 единицу ниже цели при радиусе всего 80.
    let origin = [-84904, 149912, -3120];
    assert_eq!(
        navigator.route(origin, sealed, 80).unwrap(),
        Route::Unreachable
    );
}

#[test]
fn new_selection_clears_previous_dialog_and_blocker() {
    let region = flat_region();
    let mut nav = region.navigator();
    let from = world_of(100, 100, FLOOR);
    let npc = world_of(103, 100, FLOOR);
    assert!(!nav
        .begin_dialog_probe(from, world_of(120, 100, FLOOR))
        .unwrap());
    assert_eq!(nav.dialog_goal(), None);
    assert!(nav.begin_dialog_probe(from, npc).unwrap());
    assert_eq!(nav.dialog_goal(), Some((npc, from)));
    nav.doors().record_blocker(42);
    assert_eq!(nav.doors().blocker(), Some(42));

    nav.begin_selection();
    assert_eq!(nav.dialog_goal(), None);
    assert_eq!(nav.doors().blocker(), None);
}
