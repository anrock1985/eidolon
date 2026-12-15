//! Офлайн-эксперимент HPA*. В обычную программу и пользовательскую базу не входит.
//! На границе выбираем слой около заданной высоты. Внутри квадрата поиск
//! сохраняет все доступные слои. Любой пропущенный проход страхует штатный A*.
use super::*;
use std::time::Instant;

const SIDE: i32 = 64;
type Graph = HashMap<Node, Vec<(Node, i32)>>;
type Area = (i32, i32);

fn area(node: Node) -> Area {
    (node.geo_x / SIDE, node.geo_y / SIDE)
}
fn estimate(a: Node, b: Node) -> i32 {
    octile_distance(a.geo_x, a.geo_y, b.geo_x, b.geo_y)
}

fn build(nav: &mut Navigator, corner: Area, count: i32, z: i32) -> Result<Graph, String> {
    let mut graph = Graph::new();
    for x in corner.0..corner.0 + count {
        for y in corner.1..corner.1 + count {
            for (dx, dy) in [(1, 0), (0, 1)] {
                if x + dx >= corner.0 + count || y + dy >= corner.1 + count {
                    continue;
                }
                let mut strip = Vec::new();
                for offset in 0..=SIDE {
                    let gx = x * SIDE + dx * (SIDE - 1) + dy * offset;
                    let gy = y * SIDE + dy * (SIDE - 1) + dx * offset;
                    if offset < SIDE {
                        if let Some(a) = nav.node_at([world_x(gx), world_y(gy), z])? {
                            if let Some(b) = nav.step(a, dx, dy, &mut false)? {
                                if nav.step(b, -dx, -dy, &mut false)? == Some(a) {
                                    strip.push((a, b));
                                    continue;
                                }
                            }
                        }
                    }
                    // На широком участке оставляем несколько вариантов пересечения.
                    for part in strip.chunks(16) {
                        let (a, b) = part[part.len() / 2];
                        graph.entry(a).or_default().push((b, 10));
                        graph.entry(b).or_default().push((a, 10));
                    }
                    strip.clear();
                }
            }
        }
    }
    let mut ports: Vec<_> = graph.keys().copied().collect();
    ports.sort_unstable();
    for source in ports {
        let costs = local_costs(nav, source, &graph)?;
        graph.get_mut(&source).unwrap().extend(costs);
    }
    Ok(graph)
}

// Один обход Дейкстры от каждого входа. Односторонние переходы внутри
// области не симметризуем. Сохраняем стоимость, без списка клеток пути.
fn local_costs(
    nav: &mut Navigator,
    source: Node,
    graph: &Graph,
) -> Result<Vec<(Node, i32)>, String> {
    let mut costs = HashMap::from([(source, 0)]);
    let mut queue = BinaryHeap::from([Reverse((0, source))]);
    let mut links = Vec::new();
    while let Some(Reverse((cost, node))) = queue.pop() {
        if cost != costs[&node] {
            continue;
        }
        if node != source && graph.contains_key(&node) {
            links.push((node, cost));
        }
        for (dx, dy) in DIRECTIONS {
            let Some(next) = nav.step(node, dx, dy, &mut false)? else {
                continue;
            };
            if area(next) != area(source) {
                continue;
            }
            let candidate =
                cost + estimate(node, next) + (FLAG_ALL & !next.nswe).count_ones() as i32;
            if candidate < *costs.get(&next).unwrap_or(&i32::MAX) {
                costs.insert(next, candidate);
                queue.push(Reverse((candidate, next)));
            }
        }
    }
    Ok(links)
}

fn abstract_path(
    graph: &Graph,
    start: Node,
    goal: Node,
    first: &[(Node, i32)],
    last: &HashMap<Node, i32>,
) -> Option<Vec<Node>> {
    let mut costs = HashMap::from([(start, 0)]);
    let mut parent = HashMap::new();
    let mut queue = BinaryHeap::from([Reverse((estimate(start, goal), 0, start))]);
    while let Some(Reverse((_, cost, node))) = queue.pop() {
        if cost != costs[&node] {
            continue;
        }
        if node == goal {
            let mut path = vec![goal];
            let mut current = goal;
            while current != start {
                current = parent[&current];
                path.push(current);
            }
            path.reverse();
            return Some(path);
        }
        let edges = graph.get(&node).into_iter().flatten().copied();
        let initial = first.iter().copied().filter(|_| node == start);
        let finish = last.get(&node).map(|&distance| (goal, distance));
        for (next, weight) in edges.chain(initial).chain(finish) {
            let candidate = cost + weight;
            if candidate < *costs.get(&next).unwrap_or(&i32::MAX) {
                parent.insert(next, node);
                costs.insert(next, candidate);
                queue.push(Reverse((candidate + estimate(next, goal), candidate, next)));
            }
        }
    }
    None
}

fn hierarchical(
    nav: &mut Navigator,
    graph: &Graph,
    start: Node,
    goal: Node,
) -> Result<Option<Vec<Position>>, String> {
    let from = world_position(start);
    let to = world_position(goal);
    if nav.can_walk(from, to)? {
        return Ok(Some(vec![to]));
    }
    if area(start) == area(goal) {
        return Ok(None);
    }
    // Для подключения концов используем только видимые входы в их квадратах.
    let mut first = Vec::new();
    let mut last = HashMap::new();
    for &port in graph.keys() {
        if area(port) == area(start) && nav.can_walk(from, world_position(port))? {
            first.push((port, estimate(start, port)));
        }
        if area(port) == area(goal) && nav.can_walk(world_position(port), to)? {
            last.insert(port, estimate(port, goal));
        }
    }
    let Some(path) = abstract_path(graph, start, goal, &first, &last) else {
        return Ok(None);
    };
    let mut points = vec![from];
    for pair in path.windows(2) {
        let a = world_position(pair[0]);
        let b = world_position(pair[1]);
        if nav.can_walk(a, b)? {
            points.push(b);
        } else {
            let Route::Found(leg) = nav.route(a, b, 0)? else {
                return Ok(None);
            };
            points.extend(leg);
        }
    }
    let mut result = Vec::new();
    let mut anchor = 0;
    while anchor + 1 < points.len() {
        let mut next = points.len() - 1;
        while next > anchor && !nav.can_walk(points[anchor], points[next])? {
            next -= 1;
        }
        if next == anchor {
            return Ok(None);
        }
        result.push(points[next]);
        anchor = next;
    }
    Ok(Some(result))
}

fn sqlite_bytes(graph: &Graph) -> rusqlite::Result<usize> {
    let db = rusqlite::Connection::open_in_memory()?;
    let before: usize = db.query_row("PRAGMA page_count", [], |row| row.get(0))?;
    db.execute_batch(
        "CREATE TABLE ports(id INTEGER PRIMARY KEY,x INTEGER,y INTEGER,z INTEGER);
    CREATE TABLE edges(src INTEGER,dst INTEGER,cost INTEGER,PRIMARY KEY(src,dst)) WITHOUT ROWID;",
    )?;
    let mut ports: Vec<_> = graph.keys().copied().collect();
    ports.sort_unstable();
    for (id, port) in ports.iter().enumerate() {
        db.execute(
            "INSERT INTO ports VALUES(?1,?2,?3,?4)",
            rusqlite::params![id, port.geo_x, port.geo_y, port.z],
        )?;
        for (target, cost) in &graph[port] {
            db.execute(
                "INSERT INTO edges VALUES(?1,?2,?3)",
                rusqlite::params![id, ports.binary_search(target).unwrap(), cost],
            )?;
        }
    }
    db.query_row(
        "SELECT (page_count-?1)*page_size FROM pragma_page_count,pragma_page_size",
        [before],
        |row| row.get(0),
    )
}

#[test]
fn directed_portals_preserve_reachability() {
    let node = |x| Node::new(x, 0, Surface::flat(0));
    let [a, b, c, d, e] = [1, 63, 64, 127, 128].map(node);
    let graph = HashMap::from([(b, vec![(c, 10), (d, 1000)]), (c, vec![(d, 630)])]);
    assert_eq!(
        abstract_path(&graph, a, e, &[(b, 620)], &HashMap::from([(d, 10)])),
        Some(vec![a, b, c, d, e])
    );
    assert_eq!(
        abstract_path(&graph, e, a, &[(d, 10)], &HashMap::from([(b, 620)])),
        None
    );
}

#[test]
#[ignore = "Нужна геодата 17_22 в EIDOLON_GEODATA_SAMPLE"]
fn compare_gludin() -> Result<(), String> {
    let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    let corner = (geo_x(-82000) / SIDE - 3, geo_y(151000) / SIDE - 3);
    let mut pairs = Vec::new();
    for i in 0..6 {
        for j in 0..6 {
            let point = |x, y| {
                [
                    world_x(corner.0 * SIDE + x),
                    world_y(corner.1 * SIDE + y),
                    -3120,
                ]
            };
            let Some(a) = nav.node_at(point(48 + i * 16, 48 + j * 48))? else {
                continue;
            };
            let Some(b) = nav.node_at(point(288 - i * 8, 288 - j * 36))? else {
                continue;
            };
            pairs.push((a, b));
        }
    }
    let start = Instant::now();
    let graph = build(&mut nav, corner, 6, -3120)?;
    let build_ms = start.elapsed().as_millis();
    let bytes = graph.capacity() * std::mem::size_of::<(Node, Vec<(Node, i32)>)>()
        + graph
            .values()
            .map(|v| v.capacity() * std::mem::size_of::<(Node, i32)>())
            .sum::<usize>();
    eprintln!(
        "build_ms={build_ms} ports={} graph_capacity_bytes={bytes} sqlite_bytes={}",
        graph.len(),
        sqlite_bytes(&graph).unwrap()
    );
    let mut found = 0;
    let mut refined = 0;
    let mut fallback = 0;
    let mut worst = 1.0f64;
    let mut times = [Vec::new(), Vec::new()];
    for round in 0..4 {
        for &(a, b) in &pairs {
            let (from, to) = (world_position(a), world_position(b));
            let mut lengths = [0.0; 2];
            for method in if round % 2 == 0 { [0, 1] } else { [1, 0] } {
                let started = Instant::now();
                let route = if method == 0 {
                    nav.route(from, to, 0)?
                } else if let Some(points) = hierarchical(&mut nav, &graph, a, b)? {
                    if round == 0 && points.len() > 1 {
                        refined += 1;
                    }
                    Route::Found(points)
                } else {
                    fallback += usize::from(round == 0);
                    nav.route(from, to, 0)?
                };
                times[method].push(started.elapsed().as_micros());
                if let Route::Found(points) = route {
                    let mut previous = from;
                    for point in points {
                        assert!(nav.can_walk(previous, point)?, "{previous:?} -> {point:?}");
                        lengths[method] += (distance_squared(previous, point) as f64).sqrt();
                        previous = point;
                    }
                    assert_eq!(previous, to);
                }
            }
            if lengths[0] > 0.0 {
                assert!(lengths[1] > 0.0);
                found += usize::from(round == 0);
                worst = worst.max(lengths[1] / lengths[0]);
            }
        }
    }
    assert!(found > 0 && refined > 0 && fallback > 0);
    for (label, mut values) in ["astar", "hpa_with_fallback"].into_iter().zip(times) {
        values.sort_unstable();
        let n = values.len();
        eprintln!(
            "{label} n={n} total_us={} median_us={} p95_us={}",
            values.iter().sum::<u128>(),
            values[n / 2],
            values[(95 * n).div_ceil(100) - 1]
        );
    }
    eprintln!("baseline_found={found} refined={refined} fallback={fallback} max_ratio={worst:.3}");
    Ok(())
}
