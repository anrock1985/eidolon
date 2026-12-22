//! Выбор обзорной площадки. Восстановление и подход к NPC не зависят
//! от требований к ширине улицы и площади вокруг обзорной точки.
use super::*;
use std::collections::VecDeque;

struct Site {
    open: usize,
    exits: usize,
    slope: f64,
    roughness: f64,
}

pub(crate) struct SectorChoice {
    pub(crate) selected: Option<(Position, bool)>,
    pub(crate) reason: &'static str,
}

// Снимок препятствий неизменен только внутри одного сравнения площадок.
type SideCache = HashMap<(Position, i32, i32), (i32, i32)>;

#[derive(Default)]
struct Profile {
    width: i32,
    bottleneck: Option<(Position, u32, &'static str)>,
    narrow: i32,
    ascent: u64,
    descent: u64,
    steep: u64,
}

// Плоскость через опорную клетку. Остатки отделяют ступень от ровного склона.
fn plane(samples: &[(f64, f64, f64)]) -> (f64, f64) {
    let (mut xx, mut xy, mut yy, mut xz, mut yz) = (0., 0., 0., 0., 0.);
    for &(x, y, z) in samples {
        xx += x * x;
        xy += x * y;
        yy += y * y;
        xz += x * z;
        yz += y * z;
    }
    let det = xx * yy - xy * xy;
    if det <= 0. {
        return (90., f64::INFINITY);
    }
    let a = (xz * yy - yz * xy) / det;
    let b = (yz * xx - xz * xy) / det;
    let residual = samples
        .iter()
        .map(|&(x, y, z)| (a * x + b * y - z).abs())
        .fold(0., f64::max);
    (a.hypot(b).atan().to_degrees(), residual)
}

fn separated(exits: &[usize]) -> bool {
    exits
        .iter()
        .any(|a| exits.iter().any(|b| (4..=12).contains(&a.abs_diff(*b))))
}

fn offset(point: Position, x: f64, y: f64) -> Position {
    [
        point[0] + x.round() as i32,
        point[1] + y.round() as i32,
        point[2],
    ]
}

impl Navigator {
    fn side_room(&mut self, p: Position, x: f64, y: f64, limit: i32) -> Result<i32, String> {
        let mut room = 0;
        for length in (16..=limit).step_by(16) {
            let mut side = offset(p, x * f64::from(length), y * f64::from(length));
            let Some(node) = self.node_at(side)? else {
                break;
            };
            side[2] = node.z;
            if p[2].abs_diff(side[2]) > 32
                || self.collision_cost(side) > 0
                || !self.can_walk(p, side)?
                || !self.can_walk(side, p)?
            {
                break;
            }
            room = length;
        }
        Ok(room)
    }

    fn site(&mut self, p: Position) -> Result<Option<Site>, String> {
        let Some(start) = self.node_at(p)? else {
            return Ok(None);
        };
        if start.z.abs_diff(p[2]) > 32 {
            return Ok(None);
        }
        // Занятость каждого центра проверяется один раз перед добавлением в очередь.
        let center = world_position(start);
        if self.collision_cost(center) > 0 || !self.actors_clear(center, center) {
            return Ok(None);
        }
        let mut queue = VecDeque::from([start]);
        let mut seen = HashSet::from([(0, 0)]);
        let mut samples = Vec::new();
        let mut inner = 0;
        while let Some(node) = queue.pop_front() {
            let point = world_position(node);
            let dx = node.geo_x - start.geo_x;
            let dy = node.geo_y - start.geo_y;
            if dx * dx + dy * dy <= 16 {
                inner += 1;
                samples.push((
                    f64::from(dx * CELL_SIZE),
                    f64::from(dy * CELL_SIZE),
                    f64::from(node.z - start.z),
                ));
                if !self.can_walk(p, point)? || !self.can_walk(point, p)? {
                    return Ok(None);
                }
            }
            for &(x, y) in &DIRECTIONS[..4] {
                let key = (dx + x, dy + y);
                if key.0.pow(2) + key.1.pow(2) > 64 || seen.contains(&key) {
                    continue;
                }
                let Some(next) = self.step(node, x, y, &mut false)? else {
                    continue;
                };
                if next.z.abs_diff(node.z) > 16
                    || self.step(next, -x, -y, &mut false)? != Some(node)
                {
                    continue;
                }
                let next_point = world_position(next);
                if self.collision_cost(next_point) > 0
                    || !self.actors_clear(next_point, next_point)
                    || !self.clear_of_doors(point, next_point)
                {
                    continue;
                }
                seen.insert(key);
                queue.push_back(next);
            }
        }
        // Диски радиусом 4 и 8 клеток содержат 49 и 197 центров.
        let open = seen.len() * 100 / 197;
        if inner < 49 || open < 80 {
            return Ok(None);
        }
        let (slope, roughness) = plane(&samples);
        if slope > 25. || roughness > 16. {
            return Ok(None);
        }
        let mut exits = Vec::new();
        'ray: for i in 0..16 {
            let (y, x) = (i as f64 * std::f64::consts::PI / 8.).sin_cos();
            let mut prior = p;
            for step in 1..=12 {
                let d = f64::from(step * CELL_SIZE);
                let mut next = offset(p, x * d, y * d);
                let Some(node) = self.node_at(next)? else {
                    continue 'ray;
                };
                next[2] = node.z;
                if prior[2].abs_diff(next[2]) > 16
                    || !self.can_walk(prior, next)?
                    || !self.can_walk(next, prior)?
                    || self.side_room(next, -y, x, 48)? < 48
                    || self.side_room(next, y, -x, 48)? < 48
                {
                    continue 'ray;
                }
                prior = next;
            }
            exits.push(i);
        }
        Ok(separated(&exits).then_some(Site {
            open,
            exits: exits.len(),
            slope,
            roughness,
        }))
    }

    pub(crate) fn open_departure(&mut self, point: Position) -> Result<bool, String> {
        Ok(self.site(point)?.is_some())
    }

    // Временная опора не закрывает район. Сначала ищем место по направлению
    // к цели, затем проверяем боковые варианты и обратную дорогу.
    pub(crate) fn street_step(
        &mut self,
        from: Position,
        goal: Position,
        visited: &[Position],
    ) -> Result<Option<Position>, String> {
        let mut options = self.street_options(from, visited)?;
        options.sort_unstable_by_key(|&(cost, p)| (distance_squared(p, goal).isqrt() + cost, p));
        for (_, p) in options {
            if self.street_rejection(from, p)?.is_none() {
                return Ok(Some(p));
            }
        }
        Ok(None)
    }

    pub(crate) fn street_options(
        &mut self,
        from: Position,
        visited: &[Position],
    ) -> Result<Vec<(u128, Position)>, String> {
        let mut options = Vec::new();
        for radius in [256, 384, 512, 768] {
            for i in 0..16 {
                let angle = f64::from(i) * std::f64::consts::TAU / 16.;
                let mut p = offset(
                    from,
                    angle.cos() * f64::from(radius),
                    angle.sin() * f64::from(radius),
                );
                if self.bounds.is_some_and(|b| !b.contains(p))
                    || visited
                        .iter()
                        .any(|&old| distance_squared(old, p) < 192 * 192)
                {
                    continue;
                }
                let Some(node) = self.node_at(p)? else {
                    continue;
                };
                p[2] = node.z;
                if from[2].abs_diff(p[2]) > 64 || !self.on_city_floor(p)? {
                    continue;
                }
                options.push((radius as u128 * 3 / 4, p));
            }
        }
        Ok(options)
    }

    pub(crate) fn street_rejection(
        &mut self,
        from: Position,
        point: Position,
    ) -> Result<Option<&'static str>, String> {
        if !self.can_walk(from, point)? {
            return Ok(Some("blocked"));
        }
        if !self.can_walk(point, from)? {
            return Ok(Some("no_return"));
        }
        if !self.profile(from, &[point])?.safe(false) {
            return Ok(Some("unsafe_approach"));
        }
        if !self.open_departure(point)? {
            return Ok(Some("closed_site"));
        }
        Ok(None)
    }

    fn profile(&mut self, from: Position, path: &[Position]) -> Result<Profile, String> {
        self.measure_path(from, path, &mut SideCache::new())
    }

    fn measure_path(
        &mut self,
        mut from: Position,
        path: &[Position],
        sides: &mut SideCache,
    ) -> Result<Profile, String> {
        let mut profile = Profile {
            width: 192,
            ..Default::default()
        };
        let mut narrow = 0;
        let mut travelled = 0.;
        let mut leaving = true;
        for &to in path {
            let dx = f64::from(to[0] - from[0]);
            let dy = f64::from(to[1] - from[1]);
            let length = dx.hypot(dy);
            let dz = to[2] - from[2];
            profile.ascent += dz.max(0) as u64;
            profile.descent += (-dz).max(0) as u64;
            if f64::from(dz) > length / 3. {
                profile.steep += dz as u64;
            }
            let steps = (length / 16.).ceil() as usize;
            // Согласованный переход между слоями проверяется механизмом
            // проходов. Интерполяция пола внутри проёма здесь недостоверна.
            if self
                .passage_to(to)
                .is_some_and(|link| passages::Passage::near(from, link.start))
                && self.actors_clear(from, to)
                && self.clear_of_doors(from, to)
            {
                from = to;
                travelled += length;
                narrow = 0;
                leaving = false;
                continue;
            }
            for i in 1..=steps {
                let t = i as f64 / steps as f64;
                let distance = (travelled + length * t).round() as u32;
                let mut p = offset(from, dx * t, dy * t);
                p[2] += (f64::from(dz) * t).round() as i32;
                let Some(node) = self.node_at(p)? else {
                    profile.measure(0, p, distance, "missing_floor");
                    continue;
                };
                if node.z.abs_diff(p[2]) > 40 || self.collision_cost(p) > 0 {
                    let reason = if node.z.abs_diff(p[2]) > 40 {
                        "height"
                    } else {
                        "collision"
                    };
                    profile.measure(0, p, distance, reason);
                    continue;
                }
                p[2] = node.z;
                let key = (p, to[0] - from[0], to[1] - from[1]);
                let (left, right) = if let Some(&known) = sides.get(&key) {
                    known
                } else {
                    let room = (
                        self.side_room(p, -dy / length, dx / length, 96)?,
                        self.side_room(p, dy / length, -dx / length, 96)?,
                    );
                    sides.insert(key, room);
                    room
                };
                let width = 2 * left.min(right);
                // Только начальное стеснение. После выхода на улицу даже
                // короткое новое сужение проходит обычную проверку.
                leaving &= distance <= 128 && width < 96;
                if leaving
                    && left + right >= 80
                    && self.can_walk(from, p)?
                    && self.can_walk(p, from)?
                {
                    continue;
                }
                profile.measure(width, p, distance, "side_clearance");
                narrow = if width < 96 { narrow + 16 } else { 0 };
                profile.narrow = profile.narrow.max(narrow);
            }
            travelled += length;
            from = to;
        }
        if leaving && travelled > 0. {
            profile.measure(0, from, travelled as u32, "no_open_exit");
        }
        Ok(profile)
    }

    pub(crate) fn survey_path_safe(
        &mut self,
        from: Position,
        goal: Position,
        path: &[Position],
        retry: bool,
        log: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<bool, String> {
        Ok(self.survey_path_check(from, goal, path, retry, log)?.0)
    }

    // Возвращаем место сужения только при отказе, который сохраняется
    // даже при более мягкой проверке повторного обхода.
    pub(crate) fn survey_path_check(
        &mut self,
        from: Position,
        goal: Position,
        path: &[Position],
        retry: bool,
        log: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<(bool, Option<Position>), String> {
        let profile = self.profile(from, path)?;
        if let Some((point, distance, reason)) = profile.bottleneck {
            log(&format!("event=route_bottleneck origin={from:?} point={point:?} distance={distance} reason={reason} width={}", profile.width))?;
        }
        log(&format!(
            "event=route_clearance point={goal:?} width={} longest_narrow={}",
            profile.width, profile.narrow
        ))?;
        log(&format!(
            "event=route_terrain_profile ascent={} descent={} steep={}",
            profile.ascent, profile.descent, profile.steep
        ))?;
        let direct = (distance_squared(from, goal) as f64).sqrt();
        let end = path.last().copied().unwrap_or(from);
        let reason = if !profile.safe(retry) {
            "terrain_or_width"
        } else if !retry && Self::sector_cost(from, goal, path) > (direct * 1.65).max(1024.) {
            "detour"
        } else if self.site(end)?.is_none() {
            "arrival"
        } else {
            return Ok((true, None));
        };
        log(&format!(
            "event=city_sector_rejected point={goal:?} end={end:?} reason={reason}"
        ))?;
        let narrow = match profile.bottleneck {
            Some((point, _, "side_clearance")) if profile.width < 64 => Some(point),
            _ => None,
        };
        Ok((false, narrow))
    }

    pub(crate) fn rated_sector(
        &mut self,
        from: Position,
        primary: Position,
        choices: &[Position],
        remaining: &[Position],
        retry: bool,
        log: &mut impl FnMut(&str) -> Result<(), String>,
    ) -> Result<SectorChoice, String> {
        let mut best = None;
        let mut sides = SideCache::new();
        let mut reason = "unsafe_site";
        let started = Instant::now();
        let mut site_us = 0;
        let mut path_us = 0;
        let mut profile_us = 0;
        let mut checked = 0;
        for &p in choices {
            if best.is_some() && started.elapsed() >= std::time::Duration::from_millis(500) {
                break;
            }
            checked += 1;
            let timer = Instant::now();
            let site = self.site(p)?;
            site_us += timer.elapsed().as_micros();
            let Some(site) = site else {
                log(&format!(
                    "event=city_sector_rejected point={p:?} reason=site"
                ))?;
                continue;
            };
            // Ограниченная разведка может не найти дальнюю дорогу. Такую
            // точку оставляем для полной проверки с учётом проходов.
            reason = "unsafe_approach";
            let timer = Instant::now();
            let path = self.bounded_path(from, p, super::super::SECTOR_RADIUS)?;
            path_us += timer.elapsed().as_micros();
            let direct = (distance_squared(from, p) as f64).sqrt().max(1.);
            let (width, efficiency, terrain) = if let Some(path) = path.as_ref() {
                let timer = Instant::now();
                let profile = self.measure_path(from, path, &mut sides)?;
                profile_us += timer.elapsed().as_micros();
                if !profile.safe(retry)
                    || (!retry && Self::sector_cost(from, p, path) > (direct * 1.65).max(1024.))
                {
                    log(&format!(
                        "event=city_sector_rejected point={p:?} reason=profile width={}",
                        profile.width
                    ))?;
                    continue;
                }
                (
                    f64::from(profile.width.min(128)) / 128.,
                    (direct / Self::sector_cost(from, p, path).max(1.)).min(1.),
                    ((profile.ascent + profile.descent) as f64 / 512.).min(1.),
                )
            } else {
                (0.5, 0.5, 0.5)
            };
            let gain = remaining
                .iter()
                .filter(|&&other| distance_squared(p, other) <= 1920 * 1920)
                .count();
            let score = 25. * width
                + 20. * site.open as f64 / 100.
                + 20. * site.exits as f64 / 16.
                + 15. * (1. - (site.slope / 25. + site.roughness / 16. + terrain) / 3.)
                + 10. * efficiency
                + 10. * (gain + 1).min(6) as f64 / 6.;
            log(&format!("event=city_sector_rating primary={primary:?} point={p:?} score={score:.1} open={} exits={} slope={:.1} probe={}",site.open,site.exits,site.slope,path.is_some()))?;
            if score < 55. {
                log(&format!(
                    "event=city_sector_rejected point={p:?} reason=rating"
                ))?;
            } else if best.is_none_or(|(known, old, _)| (path.is_some(), score) > (known, old)) {
                best = Some((path.is_some(), score, p));
            }
        }
        log(&format!("event=city_sector_cost primary={primary:?} checked={checked} site_us={site_us} path_us={path_us} profile_us={profile_us}"))?;
        Ok(SectorChoice {
            selected: best.map(|(known, _, p)| (p, known)),
            reason,
        })
    }
}

impl Profile {
    fn measure(&mut self, width: i32, point: Position, distance: u32, reason: &'static str) {
        if width < self.width {
            self.width = width;
            self.bottleneck = Some((point, distance, reason));
        }
    }

    fn safe(&self, retry: bool) -> bool {
        self.steep < 192 && (self.width >= 96 || (retry && self.width >= 64 && self.narrow <= 64))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinct_exits_and_plane() {
        assert!(!separated(&[15, 0, 1]));
        assert!(separated(&[15, 3]));
        let (slope, error) = plane(&[(16., 0., 4.), (-16., 0., -4.), (0., 16., 0.)]);
        assert!((14.0..14.1).contains(&slope));
        assert!(error < 0.01);
    }

    #[test]
    fn only_short_bottleneck_can_be_reconsidered() {
        let mut p = Profile {
            width: 64,
            narrow: 48,
            ..Default::default()
        };
        assert!(!p.safe(false));
        assert!(p.safe(true));
        p.narrow = 80;
        assert!(!p.safe(true));
        p.width = 128;
        p.steep = 232;
        assert!(!p.safe(true));
    }

    #[test]
    #[ignore = "Нужна геодата Gludin"]
    fn gludin_082_departs_before_repeating_the_survey() {
        let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        let bounds = CityBounds {
            center: [-82000, 151000],
            radius: 4096,
        };
        let goal = [-85032, 151000, -3104];
        nav.city_sectors(goal, bounds).unwrap();
        for from in [
            [-80444, 153283, -3178],
            [-81475, 152211, -3124],
            [-80257, 150760, -3041],
            [-82083, 149420, -3124],
        ] {
            let exit = nav.street_exit(from).unwrap();
            let step = nav.street_step(from, goal, &[]).unwrap();
            println!(
                "from={from:?} exit={exit:?} step={step:?} open={:?}",
                nav.open_departure(from)
            );
            if let Some(link) = exit {
                assert!(matches!(
                    nav.route_to_exit(from, link.end, &mut |_| Ok(())).unwrap(),
                    super::super::super::Route::Found(_)
                ));
            } else {
                assert!(step.is_some(), "{from:?}");
            }
        }
    }

    #[test]
    #[ignore = "Нужна геодата Gludin"]
    fn gludin_081_keeps_open_street_and_rejects_sacks_and_steep_slope() {
        let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        let bounds = CityBounds {
            center: [-82000, 151000],
            radius: 4096,
        };
        let start = [-85032, 151000, -3104];
        let points = nav.city_sectors(start, bounds).unwrap();
        let mut count = 0;
        for &p in &points {
            if nav.site(p).unwrap().is_some() {
                count += 1;
            }
        }
        println!("open={count} total={}", points.len());
        assert!(count > 10);
        let mut replacements = 0;
        for &primary in &points {
            if nav.site(primary).unwrap().is_none() {
                let alternatives = nav
                    .sector_candidates(start, primary, &[primary], 5, false)
                    .unwrap();
                let expanded = nav
                    .sector_candidates(start, primary, &[primary], 5, true)
                    .unwrap();
                if alternatives
                    .iter()
                    .chain(&expanded)
                    .any(|&p| nav.same_sector(primary, p) && nav.site(p).unwrap().is_some())
                {
                    replacements += 1;
                }
            }
        }
        println!("replacements={replacements}");
        assert!(replacements > 0);
        // Фактические планы шагов 88, 67, 132 и 245 из четырёх журналов 0.2.81.
        for (from, goal, path) in [
            (
                [-83966, 154184, -3178],
                [-84504, 154216, -3168],
                &[
                    [-83976, 154200, -3168],
                    [-84072, 154232, -3168],
                    [-84104, 154232, -3168],
                    [-84184, 154136, -3168],
                    [-84200, 154136, -3168],
                    [-84216, 154072, -3168],
                    [-84280, 154072, -3168],
                    [-84280, 154088, -3168],
                    [-84344, 154088, -3168],
                    [-84456, 154184, -3168],
                ][..],
            ),
            (
                [-82682, 154129, -3178],
                [-79384, 151064, -3360],
                &[
                    [-82872, 153960, -3168],
                    [-84120, 154200, -3160],
                    [-84184, 154136, -3168],
                    [-84200, 154136, -3168],
                    [-84216, 154072, -3168],
                    [-84280, 154072, -3168],
                    [-84280, 154088, -3168],
                    [-84328, 154088, -3168],
                    [-84520, 154216, -3168],
                    [-84536, 154216, -3256],
                    [-84536, 154184, -3288],
                    [-84456, 154184, -3360],
                    [-84440, 154152, -3360],
                    [-83416, 154152, -3360],
                    [-82392, 153960, -3360],
                    [-81368, 152936, -3360],
                    [-80344, 151912, -3360],
                    [-79528, 151112, -3360],
                ][..],
            ),
            (
                [-78218, 151949, -3010],
                [-78056, 151096, -2688],
                &[
                    [-78232, 151672, -2936],
                    [-78200, 151560, -2976],
                    [-78200, 151336, -2864],
                    [-78200, 151192, -2824],
                    [-78072, 151112, -2704],
                ][..],
            ),
            (
                [-81112, 151673, -3059],
                [-81944, 154904, -3168],
                &[
                    [-81144, 151672, -3112],
                    [-81176, 151704, -3112],
                    [-81848, 151608, -3112],
                    [-82376, 151576, -3112],
                    [-82792, 151720, -3112],
                    [-82968, 152456, -3120],
                    [-82952, 152632, -3168],
                    [-81928, 152808, -3168],
                    [-81080, 152840, -3168],
                    [-80792, 153016, -3168],
                    [-80824, 153928, -3168],
                    [-81048, 154008, -3168],
                    [-81912, 154600, -3168],
                    [-81928, 154808, -3168],
                ][..],
            ),
        ] {
            assert!(
                !nav.survey_path_safe(from, goal, path, false, &mut |event| {
                    println!("{event}");
                    Ok(())
                })
                .unwrap(),
                "{goal:?}"
            );
        }
        let hill = [-78056, 151096, -2688];
        assert!(nav.site(hill).unwrap().is_none());
    }
}
