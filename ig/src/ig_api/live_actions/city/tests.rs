use super::*;
use crate::ig_api::protocol::write_frame;
use std::io::{self, Cursor};

#[test]
fn coverage_requires_two_views_preserves_controls_and_reopens_late_sectors() {
    let mut coverage = coverage::Coverage::default();
    let mut events = Vec::new();
    let mut record = |event: &str| {
        events.push(event.to_owned());
        Ok(())
    };
    let mut sectors: Vec<_> = (0..8).map(|i| [-82000 + i * 120, 151000, -3120]).collect();
    let upper = [-82000, 151000, -3023];
    sectors.push(upper);
    let start = [-82500, 151000, -3120];
    let end = [-82180, 151000, -3120];
    coverage.start(start, &mut record).unwrap();
    for position in [start, [-82300, 151000, -3120]] {
        coverage.scan(position, &mut sectors, &mut record).unwrap();
        assert_eq!(coverage.estimated(), 0);
    }
    coverage.scan(end, &mut sectors, &mut record).unwrap();
    assert_eq!(coverage.estimated(), 7);
    assert_eq!(sectors.len(), 2);
    assert!(sectors.contains(&upper));

    let mut world = scene();
    world.actors = vec![actor(42, 2, -82000), actor(43, 3, -82000)];
    coverage.observe(&world, end);
    coverage.scan(end, &mut sectors, &mut record).unwrap();
    assert!(sectors.contains(&[-82000, 151000, -3120]));
    let remaining = sectors.len();
    world.revision += 1;
    world.actors.clear();
    coverage.observe(&world, end);
    world.revision += 1;
    world.actors.push(actor(42, 2, -82000));
    coverage.observe(&world, end);
    coverage.scan(start, &mut sectors, &mut record).unwrap();
    assert_eq!(sectors.len(), remaining);
    assert!(events.iter().any(|e| e.contains("kind=drop change=first")));
    assert!(events.iter().any(|e| e.contains("kind=npc change=removed")));
    assert!(events
        .iter()
        .any(|e| e.contains("kind=npc change=returned")));
    assert!(coverage.stats().contains("late=1"));
}

#[test]
fn coverage_prefers_a_group_and_avoids_an_unnecessary_reversal() {
    let mut nav = super::super::tests::flat_navigation().navigator.unwrap();
    let mut coverage = coverage::Coverage::default();
    let mut motion = Motion::default();
    let from = [4000, 4000, 0];
    coverage.start(from, &mut |_| Ok(())).unwrap();
    let mut points = vec![[3000, 4000, 0], [5120, 4000, 0]];
    motion.observe(1, [3800, 4000, 0]);
    motion.observe(1, from);
    let choice = coverage
        .choose(from, &points, &motion, &mut nav)
        .unwrap()
        .unwrap();
    assert_eq!(choice.0, 1);
    points.extend([[2800, 4000, 0], [2600, 4000, 0]]);
    let choice = coverage
        .choose(from, &points, &motion, &mut nav)
        .unwrap()
        .unwrap();
    assert_eq!(choice.0, 0);
}

#[test]
fn sector_57_of_0_2_68_rejects_the_lower_level_behind_the_guild() {
    let origin = [-81762, 152074, -3124];
    let goal = [-78760, 149800, -3168];
    let path = [
        [-81720, 151896, -3112],
        [-81720, 151624, -3112],
        [-82056, 151480, -3112],
        [-83080, 151448, -3112],
        [-84104, 150680, -3112],
        [-84504, 150296, -3112],
        [-84664, 150280, -3112],
        [-84696, 150264, -3112],
        [-84680, 150248, -3200],
        [-83656, 150232, -3360],
        [-82632, 150232, -3360],
        [-81608, 150232, -3360],
        [-80584, 150232, -3360],
        [-79560, 150232, -3360],
        [-79112, 149944, -3352],
        [-79032, 149944, -3288],
        [-78792, 149832, -3168],
    ];
    assert!(!Navigator::excessive_detour(origin, goal, &path));
    assert!(Navigator::sector_detour(origin, goal, &path));
    assert!(!Navigator::sector_detour(origin, goal, &[goal]));
    let level = [[2000, 0, 0], [4000, 0, 0]];
    let lower = [[2000, 0, -256], [4000, 0, 0]];
    assert!(
        Navigator::sector_cost([0; 3], level[1], &lower)
            > Navigator::sector_cost([0; 3], level[1], &level) + 1000.0
    );
}

#[test]
fn sacks_sector_rejects_long_detour_to_another_floor_only() {
    let nav = super::super::tests::flat_navigation().navigator.unwrap();
    let from = [-83890, 153739, -3178];
    let goal = [-83864, 154264, -3360];
    let route = [[-83896, 154136, -3168], [-84536, 154216, -3256], goal];
    assert!(nav.costly_layer_detour(from, goal, &route));
    assert!(!nav.costly_layer_detour(from, goal, &[goal]));
    let same_floor = [goal[0], goal[1], from[2]];
    assert!(!nav.costly_layer_detour(from, same_floor, &[route[0], route[1], same_floor]));
}

fn actor(id: u32, kind: u8, x: i32) -> ActorSummary {
    ActorSummary {
        id,
        kind,
        position: [x, 151000, -3120],
        dead: false,
        attackable: false,
    }
}

fn scene() -> WorldSnapshot {
    let own = actor(1, 1, -82000);
    WorldSnapshot {
        run_dir: None,
        excluded: None,
        doors_revision: None,
        generation: 1,
        revision: 1,
        own,
        own_name: String::new(),
        target_id: 0,
        actors: vec![
            own,
            actor(2, 1, -82100),
            actor(3, 2, -82200),
            actor(4, 3, -82000),
            actor(5, 1, -77000),
            ActorSummary {
                dead: true,
                ..actor(6, 2, -82000)
            },
        ],
    }
}

#[test]
fn reversal_uses_horizontal_reports_and_preserves_the_previous_step() {
    let mut survey = Survey::new(GLUDIN, Vec::new());
    let mut events = Vec::new();
    let mut track = |step, x, y, z| {
        survey.step = step;
        survey
            .track_motion(
                [x, y, z],
                actor(2, 2, -82000),
                [100, 0, 0],
                None,
                &mut |line| {
                    events.push(line.to_owned());
                    Ok(())
                },
            )
            .unwrap();
    };
    track(1, 0, 0, 0);
    track(1, 100, 0, 0);
    track(1, 99, 0, 120);
    track(1, 100, 100, 0);
    track(3, 100, 52, 0);
    track(3, 100, 52, 0);
    track(3, 100, 100, 0);
    assert_eq!(events.len(), 2);
    assert!(events[0].contains("city_reversal previous_step=1 target_id=2"));
    assert!(events[0].contains("pivot=[100, 100, 0]"));
    assert!(events[1].contains("city_reversal previous_step=3"));
}

#[test]
fn local_search_limit_preserves_the_fallback_and_the_other_candidate() {
    let mut nav = super::super::tests::flat_navigation().navigator.unwrap();
    let position = [2040, 2040, 0];
    let bounds = CityBounds {
        center: [2040, 2040],
        radius: 1600,
    };
    let sectors = nav.city_sectors(position, bounds).unwrap();
    let mut survey = Survey::new(bounds, sectors);
    let mut world = scene();
    world.actors = vec![
        ActorSummary {
            position: [3160, 2040, 0],
            ..actor(2, 2, 0)
        },
        ActorSummary {
            position: [2040, 3192, 0],
            ..actor(3, 2, 0)
        },
    ];
    assert_eq!(
        survey.next(&world, position, &mut nav).unwrap().unwrap().id,
        2
    );
    assert!(survey
        .selection
        .as_ref()
        .unwrap()
        .contains("city_choice_fallback"));
    assert!(!survey.attempts.contains_key(&3));
    survey.visited.insert(2);
    assert_eq!(
        survey.next(&world, position, &mut nav).unwrap().unwrap().id,
        3
    );
}

#[test]
fn city_choice_reuses_static_edges_but_rechecks_obstacles_and_visits() {
    let mut nav = super::super::tests::flat_navigation().navigator.unwrap();
    let position = [552, 552, 0];
    let bounds = CityBounds {
        center: [552, 552],
        radius: 480,
    };
    let sectors = nav.city_sectors(position, bounds).unwrap();
    let mut survey = Survey::new(bounds, sectors);
    let mut world = scene();
    world.actors = vec![
        ActorSummary {
            position: [648, 552, 0],
            ..actor(2, 2, 0)
        },
        ActorSummary {
            position: [552, 664, 0],
            ..actor(3, 2, 0)
        },
    ];
    let initial = nav.analysis_stats();
    let first = survey.next(&world, position, &mut nav).unwrap().unwrap();
    assert_eq!(first.id, 2);
    assert_ne!(nav.analysis_stats(), initial);
    assert!(!survey.attempts.contains_key(&3));
    survey.attempts.clear();
    nav.block_exit(position, [648, 552, 0]).unwrap();
    let second = survey.next(&world, position, &mut nav).unwrap().unwrap();
    assert_eq!(second.id, 3);
    survey.visited.insert(3);
    nav.reset_obstacles();
    assert_eq!(
        survey.next(&world, position, &mut nav).unwrap().unwrap().id,
        2
    );
}

#[test]
fn prefers_a_comparable_open_goal_without_losing_the_deferred_visit() {
    let mut nav = super::super::tests::flat_navigation().navigator.unwrap();
    let position = [552, 552, 0];
    let bounds = CityBounds {
        center: [552, 552],
        radius: 4096,
    };
    let mut survey = Survey::new(bounds, vec![[312, 552, 0], [832, 552, 0]]);
    survey.motion.observe(1, [400, 552, 0]);
    survey.motion.observe(1, position);
    let mut world = scene();
    world.actors = vec![
        ActorSummary {
            position: [452, 552, 0],
            ..actor(2, 2, 0)
        },
        ActorSummary {
            position: [677, 552, 0],
            ..actor(3, 2, 0)
        },
    ];
    assert_eq!(
        survey.next(&world, position, &mut nav).unwrap().unwrap().id,
        3
    );
    assert_eq!(survey.deferred, Some([452, 552, 0]));
    assert!(!survey.attempts.contains_key(&2));
    survey.visited.insert(3);
    assert_eq!(
        survey.next(&world, position, &mut nav).unwrap().unwrap().id,
        2
    );
    survey.visited.insert(2);
    assert_eq!(
        survey
            .next(&world, position, &mut nav)
            .unwrap()
            .unwrap()
            .position,
        [832, 552, 0]
    );
    assert_eq!(survey.sectors, [[312, 552, 0]]);
    for (behind, ahead) in [(80, 90), (100, 126), (800, 993)] {
        let candidates = [
            (2, [552 - behind, 552, 0], 2),
            (3, [552 + ahead, 552, 0], 3),
        ];
        assert_eq!(
            survey
                .motion
                .choose(position, VISIT_RADIUS, candidates.into_iter(), &mut nav)
                .unwrap(),
            Some((2, None))
        );
    }
}

#[test]
fn gludin_088_two_npcs_on_the_same_reverse_leg_yield_to_another_route() {
    let trap = [-84808, 151976, -3129];
    let here = [-84749, 152373, -3129];
    let first = [-84792, 152312, -3112];
    let mut survey = Survey::new(GLUDIN, vec![[-84400, 152500, -3129]]);
    survey.rollback.recent_exit = Some(trap);
    for (id, goal) in [
        (270987895, [-84816, 151056, -3127]),
        (270964578, [-84745, 151732, -3128]),
    ] {
        let anchor = survey.rollback.recent_exit.take().unwrap();
        assert!(Motion::returns_to_trap(anchor, here, first, goal));
        survey.attempts.insert(id, 1);
        survey.defer_reverse_leg(id, anchor);
        assert!(!survey.pending_actor(&actor(id, 2, goal[0]), 1));
    }
    survey.sectors.clear();
    assert!(survey.pending_actor(&actor(270964578, 2, -84745), 1));
}

#[test]
fn stationary_npc_keeps_its_blocker_until_the_approach_changes() {
    let mut survey = Survey::new(GLUDIN, vec![]);
    let mut world = scene();
    let mut nav = Navigator::new(std::env::temp_dir());
    let from = [-83000, 151000, -3120];
    survey.inaccessible.insert(3, 17220009);
    survey
        .failed_approaches
        .insert(3, (from, world.actors[2].position, "outside_return_area"));
    survey
        .reassess_blocked_npcs(&world, from, &mut nav)
        .unwrap();
    assert_eq!(survey.inaccessible.get(&3), Some(&17220009));
    world.actors[2].position[0] += 100;
    survey
        .reassess_blocked_npcs(&world, from, &mut nav)
        .unwrap();
    assert!(survey.inaccessible.is_empty());
    assert!(survey.failed_approaches.is_empty());
}

#[test]
fn gludin_084_after_exit_accepts_a_detour_but_recognizes_the_reverse_leg() {
    let trap = [-84808, 151976, -3129];
    let here = [-84749, 152373, -3129];
    let first = [-84792, 152312, -3112];
    let npc = [-84816, 151056, -3127];
    assert!(Motion::returns_to_trap(trap, here, first, npc));
    assert!(!Motion::returns_to_trap(
        trap,
        here,
        [-84600, 152373, -3129],
        npc
    ));
    assert!(!Motion::returns_to_trap(
        trap,
        here,
        first,
        [-84749, 152700, -3129]
    ));
}

#[test]
fn unchanged_npc_needs_a_new_approach_after_route_failure() {
    let mut survey = Survey::new(GLUDIN, vec![]);
    let npc = actor(3, 2, -82200);
    let from = [-82000, 151000, -3120];
    survey
        .failed_approaches
        .insert(npc.id, (from, npc.position, "outside_return_area"));
    assert!(!survey.new_approach(&npc, from));
    assert!(survey.new_approach(&npc, [-82000, 151320, -3120]));
    assert!(survey.new_approach(&actor(3, 2, -82300), from));
    survey.attempts.insert(npc.id, 1);
    survey.failed_approaches.insert(
        npc.id,
        ([-83000, 151000, -3120], npc.position, "no_passable_route"),
    );
    assert!(survey.closer_npc(&npc, from, 1));
    survey.attempts.insert(npc.id, 2);
    assert!(!survey.closer_npc(&npc, from, 1));
    survey.after_transfer();
    assert!(survey.new_approach(&npc, from));
}

#[test]
fn planning_rechecks_on_motion_door_or_actor_change_and_keeps_real_paths() {
    let mut state = planning::Planning::default();
    let mut world = scene();
    let from = world.own.position;
    let primary = [1480, 1000, 0];
    let now = Instant::now();
    state.observe(from, &world, now);
    for i in 0..3 {
        assert!(state.allow_search(primary, primary, false, false));
        state.reject([1480 + i * 96, 1000, 0], 0);
    }
    world.actors.reverse();
    assert!(!state.obstacles_changed(&world));
    state.observe(from, &world, now);
    assert!(!state.allow_search(primary, primary, false, false));
    assert!(state.allow_search(primary, primary, true, false));
    assert!(state.allow_search(primary, primary, false, true));
    assert!(!state.allow_search(primary, [1600, 1000, 0], true, false));
    assert!(state.allow_search(primary, [1800, 1000, 0], true, false));
    assert!(!state.allow_search(primary, [1900, 1000, 0], true, false));
    let mut choices = vec![primary];
    state.filter(&mut choices);
    assert!(choices.is_empty());
    world.doors_revision = Some(8);
    state.observe(from, &world, now);
    assert!(state.allow_search(primary, primary, false, false));
    world.actors.push(actor(999, 2, 900));
    assert!(state.obstacles_changed(&world));
    state.observe(from, &world, now);
    assert!(state.allow_search(primary, primary, false, false));
    state.observe([1400, 1000, 0], &world, now);
    assert!(!state.slow());
}

#[test]
fn three_failures_or_two_seconds_trigger_one_open_step() {
    let mut nav = super::super::tests::flat_navigation().navigator.unwrap();
    let from = [1000, 1000, 0];
    let goal = [1750, 1000, 0];
    nav.city_sectors(
        from,
        CityBounds {
            center: [1000, 1000],
            radius: 896,
        },
    )
    .unwrap();
    let survey = Survey::new(GLUDIN, vec![goal]);
    for timed in [true, false] {
        let mut state = planning::Planning::default();
        let mut events = Vec::new();
        let mut log = |s: &str| {
            events.push(s.to_string());
            Ok(())
        };
        let start = if timed {
            Instant::now() - Duration::from_secs(3)
        } else {
            Instant::now()
        };
        state.observe(from, &scene(), start);
        if !timed {
            for _ in 0..3 {
                assert!(state
                    .check(from, goal, &survey, &mut nav, &mut log)
                    .unwrap()
                    .is_none());
                state.reject(goal, 0);
            }
        }
        let (step, exit) = state
            .check(from, goal, &survey, &mut nav, &mut log)
            .unwrap()
            .unwrap();
        assert!(exit.is_none() && nav.open_departure(step).unwrap());
        assert!(distance_squared(step, goal) < distance_squared(from, goal));
        assert!(state
            .check(from, goal, &survey, &mut nav, &mut log)
            .unwrap()
            .is_none());
        assert_eq!(
            events
                .iter()
                .filter(|s| s.contains("city_planning_slow"))
                .count(),
            usize::from(timed)
        );
    }
}

#[test]
fn asymmetric_clearance_applies_only_until_the_street_opens() {
    let mut nav = super::super::tests::flat_navigation().navigator.unwrap();
    let from = [1000, 1000, 0];
    let goal = [1480, 1000, 0];
    nav.city_sectors(
        from,
        CityBounds {
            center: [1000, 1000],
            radius: 896,
        },
    )
    .unwrap();
    let mut events = Vec::new();
    let mut log = |s: &str| {
        events.push(s.to_string());
        Ok(())
    };
    nav.update_actors([[1016, 1040, 0]].into_iter());
    assert!(nav
        .survey_path_safe(from, goal, &[goal], false, &mut log)
        .unwrap());
    nav.update_actors([[1016, 1040, 0], [1240, 1040, 0]].into_iter());
    assert!(!nav
        .survey_path_safe(from, goal, &[goal], false, &mut log)
        .unwrap());
    assert!(events.iter().any(|e| e.contains("event=route_bottleneck")
        && e.contains("reason=side_clearance")
        && e.split_whitespace()
            .find_map(|field| field.strip_prefix("distance="))
            .and_then(|value| value.parse::<u32>().ok())
            .is_some_and(|distance| (208..=272).contains(&distance))));
}

#[test]
#[ignore = "Нужна геодата Gludin"]
fn gludin_085_compare_district_approaches() {
    // Пересечение пропусков в четырёх частичных обходах 0.2.85. Оцениваем выбор
    // площадки, без присвоения посещения по одной лишь геометрии.
    let districts = [
        [-78296, 149256, -2472],
        [-78808, 148584, -2304],
        [-79048, 148168, -1864],
        [-79384, 147864, -1592],
        [-79384, 148504, -2384],
        [-79464, 154184, -3168],
        [-80024, 148504, -2168],
        [-80072, 147768, -1424],
        [-80088, 147384, -1080],
        [-80664, 148504, -2200],
        [-80680, 147256, -656],
        [-80680, 147896, -1488],
        [-81192, 147272, -600],
        [-81288, 147880, -1664],
        [-81912, 147224, -1048],
        [-81928, 147928, -2128],
        [-82584, 147224, -1640],
        [-83224, 147224, -2024],
        [-83784, 147320, -2376],
        [-83864, 152376, -3112],
        [-80120, 154632, -3168],
        [-83752, 154696, -3168],
        [-84408, 154216, -3168],
        [-84504, 152376, -3112],
        [-84824, 153960, -3168],
        [-84904, 148120, -3224],
    ];
    let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    let from = [-84632, 150840, -3120];
    let sectors = nav.city_sectors(from, GLUDIN).unwrap();
    let mut baseline = Vec::new();
    for pass in 0..2 {
        let mut times = Vec::new();
        let mut results = Vec::new();
        let mut alternatives = 0;
        let mut candidate_us = 0;
        for primary in districts {
            let started = Instant::now();
            nav.begin_sector(primary);
            let mut candidates = vec![primary];
            candidates.extend(
                nav.sector_candidates(from, primary, &[primary], 5, true)
                    .unwrap(),
            );
            candidate_us += started.elapsed().as_micros();
            alternatives += candidates.len() - 1;
            let choice = nav
                .rated_sector(from, primary, &candidates, &sectors, true, &mut |_| Ok(()))
                .unwrap();
            times.push(started.elapsed().as_micros());
            if let Some((point, _)) = choice.selected {
                assert!(candidates.contains(&point) && GLUDIN.contains(point));
            }
            results.push((choice.selected, choice.reason.to_owned()));
        }
        times.sort_unstable();
        let selected = results.iter().filter(|r| r.0.is_some()).count();
        let percentile = |p: usize| times[(times.len() * p).div_ceil(100) - 1];
        println!("pass={pass} alternatives={alternatives} selected={selected} candidate_us={candidate_us} p50_us={} p95_us={} max_us={}",percentile(50),percentile(95),percentile(100));
        if pass == 0 {
            for (district, result) in districts.iter().zip(&results) {
                println!("{district:?} {result:?}");
            }
        }
        if pass == 0 {
            baseline = results;
        } else {
            assert_eq!(results, baseline);
        }
    }
}

#[test]
fn open_sector_allows_a_real_path_and_keeps_clearance() {
    let mut nav = super::super::tests::flat_navigation().navigator.unwrap();
    let position = [1000, 1000, 0];
    let goal = [1480, 1000, 0];
    let bounds = CityBounds {
        center: [1000, 1000],
        radius: 896,
    };
    let sectors = nav.city_sectors(position, bounds).unwrap();
    let mut log = |_: &str| Ok(());
    assert_eq!(
        nav.rated_sector(position, goal, &[goal], &sectors, false, &mut log)
            .unwrap()
            .selected,
        Some((goal, true))
    );
    assert!(nav
        .survey_path_safe(position, goal, &[goal], false, &mut log)
        .unwrap());
    nav.update_actors([[1240, 1032, 0]].into_iter());
    assert!(!nav
        .survey_path_safe(position, goal, &[goal], false, &mut log)
        .unwrap());
}

#[test]
fn discovers_both_kinds_and_retries_only_unvisited_ids() {
    let mut nav = Navigator::new(std::env::temp_dir());
    let mut world = scene();
    let position = world.own.position;
    let mut survey = Survey::new(GLUDIN, vec![position]);
    survey.observe(&world);
    assert_eq!(survey.seen, HashSet::from([2, 3]));
    world.actors[2].position[0] = -84000;
    assert_eq!(
        survey.next(&world, position, &mut nav).unwrap().unwrap().id,
        3
    );
    world.actors[1].position = position;
    assert_eq!(
        survey.next(&world, position, &mut nav).unwrap().unwrap().id,
        2
    );
    survey.visited.insert(2);
    assert_eq!(
        survey.next(&world, position, &mut nav).unwrap().unwrap().id,
        0
    );
    survey.interrupted = Some(actor(0, 0, -82000));
    assert!(!survey.yield_sector(&world));
    world.actors.push(actor(7, 2, -82020));
    assert!(survey.yield_sector(&world));
    survey.interrupted = None;
    survey.observe(&world);
    assert_eq!(
        survey.next(&world, position, &mut nav).unwrap().unwrap().id,
        7
    );
    survey.visited.insert(7);
    assert_eq!(
        survey.next(&world, position, &mut nav).unwrap().unwrap().id,
        3
    );
    assert!(survey.next(&world, position, &mut nav).unwrap().is_none());
}

#[test]
#[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
fn gludin_turn_and_sector_recovery_of_0_2_45() {
    use super::super::{LegOutcome, LegSample, ReplanReason, RouteLeg, CLIENT_REPORT};

    let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    let points = nav.city_sectors([-82312, 150280, -3120], GLUDIN).unwrap();
    let primary = *points
        .iter()
        .min_by_key(|&&point| distance_squared(point, [-85144, 151704, -3104]))
        .unwrap();
    let backup = nav.take_sector_backup(primary).unwrap();
    assert!(GLUDIN.contains(backup));
    assert!(nav.take_sector_backup(primary).is_none());
    assert!(matches!(
        nav.route(primary, backup, SECTOR_RADIUS).unwrap(),
        Route::Found(_)
    ));
    for (from, to) in [
        ([-84837, 151988, -3129], [-84728, 152088, -3280]),
        ([-84833, 152022, -3129], [-84840, 151960, -3112]),
        ([-84828, 152018, -3129], [-84824, 151960, -3112]),
    ] {
        assert!(nav.block_exit(from, to).unwrap());
    }
    let leg = RouteLeg {
        origin: [-84828, 152018, -3129],
        waypoint: [-84856, 152024, -3112],
        next: Some([-84840, 151960, -3112]),
        source: WalkMode::Route,
    };
    let report = LegSample {
        position: [-84833, 152021, -3129],
        source: CLIENT_REPORT,

        near_endpoint: false,
        stalled: false,
        turn_distance: 24,
    };
    let sector = ActorSummary {
        position: [-85144, 151704, -3104],
        ..actor(0, 0, 0)
    };
    let mut run = super::super::tests::flat_navigation();
    run.navigator = Some(nav);
    assert!(matches!(
        run.evaluate_position(&leg, sector, sector, SECTOR_RADIUS, report)
            .unwrap(),
        Some(LegOutcome::Replan {
            reason: ReplanReason::TurnClearance,
            ..
        })
    ));
}

#[test]
fn sector_time_excludes_search_but_keeps_a_hard_limit() {
    let start = Instant::now();
    let at = |seconds| start + Duration::from_secs(seconds);
    let mut budget = TargetBudget::new([0; 3], [1000, 0, 0], start, true);
    budget.account_search(Duration::from_secs(24));
    assert_eq!(budget.expired(at(61)), None);
    budget.observe([100, 0, 0], false, at(65));
    budget.observe([0; 3], false, at(100));
    assert_eq!(budget.expired(at(125)), Some("sector_no_progress"));
    let mut event = String::new();
    let result = budget.check(0, [0; 3], at(125), &mut |line| {
        event = line.to_owned();
        Ok(())
    });
    assert_eq!(result.unwrap_err(), SECTOR_TIMEOUT);
    assert!(event.contains("city_sector_timeout reason=sector_no_progress"));
    assert!(event.contains("search_ms=24000"));
    budget.account_search(Duration::from_secs(80));
    assert_eq!(budget.expired(at(180)), Some("sector_limit"));
}

#[test]
fn target_time_is_not_renewed_by_reversals_or_replans() {
    let start = Instant::now();
    let at = |seconds| start + Duration::from_secs(seconds);
    let mut budget = TargetBudget::new([0, 0, 0], [1000, 0, 0], start, false);
    budget.observe([64, 0, 0], false, at(10));
    budget.observe([0, 0, 0], false, at(20));
    budget.observe([64, 0, 0], false, at(30));
    assert_eq!(budget.expired(at(39)), None);
    assert_eq!(budget.expired(at(40)), Some("no_progress"));
    let mut moving = TargetBudget::new([0, 0, 0], [1000, 0, 0], start, false);
    moving.observe([0, 200, 0], true, at(25));
    moving.observe([600, 0, 0], false, at(50));
    assert_eq!(moving.expired(at(59)), None);
    assert_eq!(moving.expired(at(60)), Some("target_timeout"));
}

#[test]
fn confirmed_tail_is_private_and_rechecks_occupancy() {
    let mut run = super::super::tests::flat_navigation();
    let nav = run.navigator.as_mut().unwrap();
    let start = [152, 152, 0];
    let turn = [312, 152, 0];
    let end = [312, 312, 0];
    nav.remember_route(vec![start, turn, end]);
    let lookup = |nav: &mut Navigator| {
        let mut hit = false;
        nav.route_with_passages(turn, end, 30, &mut |event| {
            hit |= event.starts_with("event=route_cache_hit");
            Ok(())
        })
        .unwrap();
        hit
    };
    assert!(lookup(nav));
    assert!(!lookup(
        super::super::tests::flat_navigation()
            .navigator
            .as_mut()
            .unwrap()
    ));
    nav.update_actors(std::iter::once([312, 232, 0]));
    assert!(!lookup(nav));
    nav.update_actors(std::iter::empty());
    assert!(lookup(nav));
}

#[test]
fn umos_short_turn_uses_client_origin_without_server_destination() {
    use super::super::{LegOutcome, LegSample, ReplanReason, RouteLeg, CLIENT_REPORT};
    let mut run = super::super::tests::flat_navigation();
    run.city = Some(Survey::new(GLUDIN, vec![]));
    let leg = RouteLeg {
        origin: [-80382, 153400, -3178],
        waypoint: [-80376, 153416, -3168],
        next: Some([-80408, 153448, -3168]),
        source: WalkMode::Route,
    };
    let mut npc = actor(2, 2, -80448);
    npc.position = [-80448, 153208, -3176];
    let report = LegSample {
        position: leg.origin,
        source: CLIENT_REPORT,
        near_endpoint: false,
        stalled: false,
        turn_distance: 24,
    };
    assert!(
        matches!(run.evaluate_position(&leg,npc,npc,80,report).unwrap(),Some(LegOutcome::Replan{position,reason:ReplanReason::TurnClearance,..}) if position==leg.origin)
    );
}
#[test]
fn rounded_micro_step_does_not_wait_for_another_report() {
    use super::super::{LegOutcome, LegSample, ReplanReason, RouteLeg, CLIENT_REPORT};
    let mut run = super::super::tests::flat_navigation();
    run.city = Some(Survey::new(GLUDIN, vec![]));
    let leg = RouteLeg {
        origin: [152, 152, 0],
        waypoint: [142, 161, 0],
        next: Some([142, 256, 0]),
        source: WalkMode::Route,
    };
    let goal = actor(2, 2, -79800);
    let sample = LegSample {
        position: leg.origin,
        source: CLIENT_REPORT,

        near_endpoint: false,
        stalled: false,
        turn_distance: 24,
    };
    assert!(matches!(
        run.evaluate_position(&leg, goal, goal, 80, sample).unwrap(),
        Some(LegOutcome::Replan {
            reason: ReplanReason::TurnClearance,
            ..
        })
    ));
}

#[test]
fn short_turn_of_0_2_53_uses_fresh_correction_before_reports_stop() {
    use super::super::{LegOutcome, LegSample, ReplanReason, RouteLeg, CLIENT_REPORT};
    let mut run = super::super::tests::flat_navigation();
    run.city = Some(Survey::new(GLUDIN, vec![]));
    let leg = RouteLeg {
        origin: [-84837, 151826, -3129],
        waypoint: [-84856, 151848, -3112],
        next: Some([-84824, 151928, -3112]),
        source: WalkMode::Route,
    };
    let goal = actor(2, 2, -85019);
    let sample = LegSample {
        position: leg.origin,
        source: CLIENT_REPORT,

        near_endpoint: false,
        stalled: false,
        turn_distance: 24,
    };
    assert!(matches!(
        run.evaluate_position(&leg, goal, goal, 80, sample).unwrap(),
        Some(LegOutcome::Replan {
            reason: ReplanReason::NoProgress,
            ..
        })
    ));
    assert_eq!(ReplanReason::PassageRejected.budget(), 10);
    assert_eq!(ReplanReason::ActorBlocking.budget(), 5);
}

#[test]
fn only_repeated_directed_failures_survive_city_target_changes() {
    let mut run = super::super::tests::flat_navigation();
    let nav = run.navigator.as_mut().unwrap();
    let from = [152, 152, 0];
    let to = [168, 152, 0];
    nav.city_sectors(
        from,
        CityBounds {
            center: [152, 152],
            radius: 96,
        },
    )
    .unwrap();
    assert!(nav.block_exit(from, to).unwrap());
    nav.reset_obstacles();
    assert!(nav.can_walk(from, to).unwrap());
    assert!(nav.block_exit(from, to).unwrap());
    nav.reset_obstacles();
    assert!(!nav.can_walk(from, to).unwrap());
    assert!(nav.can_walk(to, from).unwrap());
    let other = [[136, 152, 0], [152, 168, 0], [152, 136, 0]];
    for _ in 0..2 {
        for point in other {
            nav.block_exit(from, point).unwrap();
        }
        nav.reset_obstacles();
    }
    assert!(other
        .iter()
        .any(|&point| nav.can_walk(from, point).unwrap()));
}

#[test]
fn leg_timeout_requires_a_fresh_position_and_city_mode() {
    use super::super::{LegOutcome, ReplanReason, RouteLeg, CLIENT_REPORT};

    let mut run = super::super::tests::flat_navigation();
    let leg = RouteLeg {
        origin: [-82000, 151000, -3120],
        waypoint: [-82400, 151000, -3120],
        next: None,
        source: WalkMode::Route,
    };
    let target = actor(2, 2, -82460);
    let position = [-82300, 151000, -3120];
    let fresh = Some((CLIENT_REPORT, position));
    assert!(run
        .expired_leg(&leg, target, fresh, Some(position))
        .is_err());
    run.city = Some(Survey::new(GLUDIN, vec![]));
    for sample in [None, Some((CLIENT_REPORT, leg.origin))] {
        assert!(matches!(
            run.expired_leg(&leg, target, sample, Some(position)),
            Err(error) if error.starts_with(crate::navigation::LEG_TIMEOUT_PREFIX)
        ));
    }
    assert!(matches!(
        run.expired_leg(&leg, target, fresh, Some(position)),
        Ok(LegOutcome::Replan {
            position: observed,
            reason: ReplanReason::LegTimeout,
            ..
        }) if observed == position
    ));
}

#[test]
#[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
fn gludin_door_replans_from_the_last_report_of_0_2_43() {
    use super::super::{LegOutcome, LegSample, RouteLeg, CLIENT_REPORT};

    let mut run = super::super::tests::flat_navigation();
    let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    let sectors = nav.city_sectors([-83512, 151032, -3120], GLUDIN).unwrap();
    run.city = Some(Survey::new(GLUDIN, sectors));
    nav.update_actors([[-82211, 149504, -3125]].into_iter());
    let target = ActorSummary {
        position: [-81864, 149502, -3125],
        ..actor(2, 2, -81864)
    };
    let position = [-81990, 149549, -3124];
    let next = [-81912, 149528, -3112];
    let leg = RouteLeg {
        origin: [-81946, 149696, -3129],
        waypoint: [-81992, 149544, -3112],
        next: Some(next),
        source: WalkMode::Route,
    };
    assert!(nav.can_walk(position, next).unwrap());
    assert!(!nav.can_turn(position, leg.waypoint, next).unwrap());
    run.navigator = Some(nav);
    let report = LegSample {
        position,
        source: CLIENT_REPORT,

        near_endpoint: false,
        stalled: false,
        turn_distance: 24,
    };
    let decision = run
        .evaluate_position(&leg, target, target, VISIT_RADIUS, report)
        .unwrap();
    let Some(LegOutcome::Replan {
        position: observed,
        reason,
        ..
    }) = decision
    else {
        panic!("Нужно пересчитать путь по первому отчёту у двери");
    };
    assert_eq!(reason.label(), "turn_clearance");
    assert_eq!(observed, position);
    let path = run
        .plan_route(observed, target, VISIT_RADIUS, 2, None, &mut |_| Ok(()))
        .unwrap();
    assert_eq!(path, [next]);
    assert!(distance_squared(next, target.position) <= u128::from(VISIT_RADIUS).pow(2));
}

#[test]
fn approaching_player_counts_even_when_pawn_has_not_moved_yet() {
    use super::super::{LegOutcome, LegSample, RouteLeg, CLIENT_REPORT};

    let mut run = super::super::tests::flat_navigation();
    let origin = [152, 152, 0];
    let leg = RouteLeg {
        origin,
        waypoint: [360, 152, 0],
        next: None,
        source: WalkMode::Route,
    };
    let mut target = actor(2, 1, 400);
    target.position = [400, 152, 0];
    let current = ActorSummary {
        position: [200, 152, 0],
        ..target
    };
    let sample = LegSample {
        position: origin,
        source: CLIENT_REPORT,

        near_endpoint: false,
        stalled: false,
        turn_distance: 24,
    };
    run.city = Some(Survey::new(
        CityBounds {
            center: [152, 152],
            radius: 4096,
        },
        vec![],
    ));
    assert!(matches!(
        run.evaluate_position(&leg, target, current, VISIT_RADIUS, sample)
            .unwrap(),
        Some(LegOutcome::Arrived(..))
    ));
    run.city.as_mut().unwrap().deadline = Instant::now();
    assert!(run.next_seq().unwrap_err().starts_with("ERR-IG-025"));
}

pub(super) struct Snapshots(pub(super) Cursor<Vec<u8>>, pub(super) Vec<Vec<u8>>);

impl Read for Snapshots {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        self.0.read(data)
    }
}

impl Write for Snapshots {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data[4..6] == 0x30u16.to_le_bytes() {
            self.1.push(data[24..].to_vec());
        } else {
            assert_eq!(data[4..6], 0x52u16.to_le_bytes());
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
#[ignore = "Нужна локальная геодата Gludin"]
fn closed_clan_hall_of_0_2_51_returns_once_and_skips_the_blocked_entrance() {
    replay_clan_hall(false, true);
    replay_clan_hall(true, true);
    replay_clan_hall(false, false);
}

#[test]
fn turn_reserve_of_0_2_59_sends_the_next_leg_from_the_report() {
    let mut run = super::super::tests::flat_navigation();
    let bounds = CityBounds {
        center: [300, 300],
        radius: 1024,
    };
    run.city = Some(Survey::new(bounds, Vec::new()));
    let start = [152, 152, 0];
    let corner = [360, 152, 0];
    let extended = [424, 152, 0];
    let reported = [352, 152, 0];
    let finish = [360, 560, 0];
    let mut replies = Vec::new();
    hall_movement(&mut replies, 6, start, extended, 10, &[(900, reported)]);
    hall_movement(&mut replies, 8, reported, finish, 920, &[(2700, finish)]);
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let sector = ActorSummary {
        position: finish,
        ..actor(0, 0, 0)
    };
    run.navigate(
        &mut stream,
        start,
        Candidate {
            actor: sector,
            preview: Some(vec![corner, finish]),
        },
        SECTOR_RADIUS,
        WalkMode::Route,
        &mut |_| Ok(()),
    )
    .unwrap();
    let segment = |a: Position, b: Position| {
        a.into_iter()
            .chain(b)
            .flat_map(i32::to_le_bytes)
            .collect::<Vec<_>>()
    };
    assert_eq!(stream.1.len(), 2);
    assert!(stream.1[0].ends_with(&segment(start, extended)));
    assert!(stream.1[1].ends_with(&segment(reported, finish)));
    assert_eq!(run.steering.early, 1);
    assert_eq!(run.route_position, Some(finish));
}
#[test]
fn late_dialog_of_0_2_73_does_not_repeat_action() {
    let start = [-84596, 152200, -3125];
    let mut run = super::super::tests::flat_navigation();
    run.navigator = None;
    run.snapshot_position = start;
    run.city = Some(Survey::new(GLUDIN, Vec::new()));
    let mut replies = Vec::new();
    write_frame(&mut replies, 0x53, 6, &hall_snapshot(start, 6)).unwrap();
    let mut ack = 1u32.to_le_bytes().to_vec();
    ack.extend(7u32.to_le_bytes());
    ack.extend([0; 6]);
    write_frame(&mut replies, 0x31, 7, &ack).unwrap();
    // Ответ приходит после обычного двухсекундного окна.
    for seq in 8..38 {
        write_frame(&mut replies, 0x53, seq, &hall_snapshot(start, seq)).unwrap();
    }
    let mut dialog = 1u32.to_le_bytes().to_vec();
    dialog.extend(38u32.to_le_bytes());
    dialog.extend(2u16.to_le_bytes());
    dialog.extend(32u16.to_le_bytes());
    dialog.extend(2u32.to_le_bytes());
    dialog.extend([0; 6]);
    write_frame(&mut replies, 0x40, 0, &dialog).unwrap();
    write_frame(&mut replies, 0x53, 38, &hall_snapshot(start, 38)).unwrap();
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let mut events = Vec::new();
    assert!(run
        .try_dialog(&mut stream, 2, 80, None, &mut |event| {
            events.push(event.to_owned());
            Ok(())
        })
        .unwrap());
    assert_eq!(stream.1.len(), 1);
    assert!(events
        .iter()
        .any(|e| e.starts_with("event=npc_dialog_pending ")));
}

#[test]
fn clipped_sector_of_0_2_73_replans_without_another_report() {
    use super::super::{CorrectionHistory, LegOutcome, RouteLeg};
    let origin = [152, 280, 0];
    let leg = RouteLeg {
        origin,
        waypoint: [559, 281, 17],
        next: None,
        source: WalkMode::Route,
    };
    let actual = [408, 280, 0];
    let mut run = super::super::tests::flat_navigation();
    run.city = Some(Survey::new(
        CityBounds {
            center: [300, 300],
            radius: 1024,
        },
        Vec::new(),
    ));
    let mut replies = Vec::new();
    movement_frames(
        &mut replies,
        6,
        origin,
        leg.waypoint,
        1000,
        &[(1828, [280, 280, 0]), (2656, actual)],
        Some([415, 281, 9]),
    );
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let goal = ActorSummary {
        position: [719, 281, 17],
        ..actor(0, 0, 0)
    };
    let mut events = Vec::new();
    let outcome = run.walk_leg(
        &mut stream,
        &leg,
        goal,
        SECTOR_RADIUS,
        Some(&mut CorrectionHistory::default()),
        &mut |e| {
            events.push(e.to_owned());
            Ok(())
        },
    );
    assert!(
        matches!(
            outcome,
            Ok(LegOutcome::Replan {position,..}) if position == actual
        ),
        "{:?}",
        outcome.err()
    );
    assert_eq!(run.route_position, Some(actual));
    assert_eq!(stream.1.len(), 1);
}

#[test]
fn slope_of_0_2_72_replans_on_the_only_fresh_report() {
    use super::super::{CorrectionHistory, LegOutcome, ReplanReason, RouteLeg};
    let origin = [280, 600, 0];
    let actual = [282, 585, -9];
    let leg = RouteLeg {
        origin,
        waypoint: [283, 211, 167],
        next: None,
        source: WalkMode::Route,
    };
    let mut run = super::super::tests::flat_navigation();
    run.city = Some(Survey::new(
        CityBounds {
            center: [300, 300],
            radius: 1024,
        },
        Vec::new(),
    ));
    let mut replies = Vec::new();
    hall_movement(
        &mut replies,
        6,
        origin,
        leg.waypoint,
        315423968,
        &[(315424296, actual)],
    );
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let goal = ActorSummary {
        position: leg.waypoint,
        ..actor(0, 0, 0)
    };
    let mut events = Vec::new();
    let outcome = run.walk_leg(
        &mut stream,
        &leg,
        goal,
        SECTOR_RADIUS,
        Some(&mut CorrectionHistory::default()),
        &mut |event| {
            events.push(event.to_owned());
            Ok(())
        },
    );
    assert!(
        matches!(
            outcome,
            Ok(LegOutcome::Replan {
                position,
                reason: ReplanReason::NoProgress,
                ..
            }) if position == actual
        ),
        "{:?}",
        outcome.err()
    );
    assert!(events
        .iter()
        .any(|e| e.starts_with("event=route_slope_mismatch ")));
}

#[test]
fn short_stop_after_turn_of_0_2_71_replans_from_the_client_pair() {
    use super::super::{CorrectionHistory, LegOutcome, ReplanReason, RouteLeg};
    // Переносим две команды шага 54 на плоскую карту, сохраняя смещения и время.
    let origin = [280, 280, 0];
    let actual = [291, 297, 0];
    let leg = RouteLeg {
        origin,
        waypoint: [527, 576, 0],
        next: None,
        source: WalkMode::Route,
    };
    let mut run = super::super::tests::flat_navigation();
    run.city = Some(Survey::new(
        CityBounds {
            center: [300, 300],
            radius: 1024,
        },
        Vec::new(),
    ));
    let mut history = CorrectionHistory::default();
    history.observe([292, 298, 13], Some(origin));
    let mut replies = Vec::new();
    hall_movement(
        &mut replies,
        6,
        origin,
        leg.waypoint,
        313895656,
        &[(313895812, actual), (313895828, actual)],
    );
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let goal = ActorSummary {
        position: leg.waypoint,
        ..actor(0, 0, 0)
    };
    let outcome = run.walk_leg(
        &mut stream,
        &leg,
        goal,
        SECTOR_RADIUS,
        Some(&mut history),
        &mut |_| Ok(()),
    );
    assert!(
        matches!(
            outcome,
            Ok(LegOutcome::Replan {
                position,
                reason: ReplanReason::NoProgress,
                ..
            }) if position == actual
        ),
        "после двух отчётов клиент больше не присылал координаты, получено {:?}",
        outcome.err()
    );
}

#[test]
fn teleport_resets_motion_and_preserves_unfinished_work() {
    let mut run = super::super::tests::flat_navigation();
    let start = [-82000, 151000, -3120];
    let point = [-82100, 151120, -3120];
    let goal = [-82300, 151200, -3120];
    let mut survey = Survey::new(GLUDIN, vec![]);
    survey.visited.insert(23);
    survey.interrupted = Some(ActorSummary {
        position: goal,
        ..actor(0, 0, 0)
    });
    survey.reports.push_back((start, Instant::now()));
    run.city = Some(survey);
    run.route_position = Some(start);
    run.client_tick = Some(12);
    let event = |revision: u32, actor: u32, position: Position| {
        let mut payload = 1u32.to_le_bytes().to_vec();
        payload.extend(revision.to_le_bytes());
        payload.extend(2u16.to_le_bytes());
        payload.extend(7u16.to_le_bytes());
        payload.extend(actor.to_le_bytes());
        payload.extend(position.into_iter().flat_map(i32::to_le_bytes));
        payload
    };
    for data in [event(1, 1, point), event(2, 8, point)] {
        run.observe(&data, &mut Evidence::Idle).unwrap();
        assert!(run.steering.teleport.is_none());
    }
    run.observe(&event(5, 1, point), &mut Evidence::Idle)
        .unwrap();
    let received = run.steering.teleport.as_ref().unwrap().received;
    run.observe(&event(5, 1, point), &mut Evidence::Idle)
        .unwrap();
    let transfer = run.steering.teleport.as_mut().unwrap();
    assert_eq!(transfer.received, received);
    assert!((10_000..=15_000).contains(&transfer.pause.as_millis()));
    transfer.received -= Duration::from_secs(16);
    let mut wire = Vec::new();
    write_frame(&mut wire, 0x53, 6, &hall_snapshot(start, 6)).unwrap();
    let mut stream = Snapshots(Cursor::new(wire), Vec::new());
    assert_eq!(run.check_teleport(), Err(TELEPORTED.into()));
    assert_eq!(run.resume_transfer(&mut |_| Ok(())), Ok(point));
    let world = run.snapshot(&mut stream, &mut Evidence::Idle).unwrap();
    assert_eq!(world.own.position, point);
    assert_eq!(run.client_tick, None);
    let survey = run.city.as_ref().unwrap();
    assert!(survey.reports.is_empty());
    assert!(survey.visited.contains(&23));
    assert_eq!(survey.sectors, [goal]);
    assert!(stream.1.is_empty());
    run.observe(&event(7, 1, [0; 3]), &mut Evidence::Idle)
        .unwrap();
    assert!(run.resume_transfer(&mut |_| Ok(())).is_err());
    assert_eq!(run.snapshot_position, point);
}

#[test]
fn street_trace_requires_recent_forward_motion_at_the_same_level() {
    use super::super::{trace_continues, RouteLeg};
    let leg = RouteLeg {
        origin: [-84617, 152590, -3178],
        waypoint: [-83592, 152200, -3360],
        next: Some([-82568, 151176, -3360]),
        source: WalkMode::Route,
    };
    let back = [-84557, 152568, -3178];
    let point = [-84347, 152491, -3178];
    assert!(trace_continues(back, point, &leg, 353474796, 353476000));
    assert!(!trace_continues(point, back, &leg, 0, 1204));
    assert!(!trace_continues(back, point, &leg, 0, 10));
    assert!(!trace_continues(back, point, &leg, 0, 1501));
    assert!(!trace_continues(
        back,
        [-84347, 152491, -3360],
        &leg,
        0,
        1204
    ));
    assert!(!trace_continues(
        back,
        [-84347, 152591, -3178],
        &leg,
        0,
        1204
    ));
}

#[test]
fn long_sector_detour_is_deferred_only_with_a_height_excursion() {
    let start = [-82743, 153262, -3178];
    let goal = [-80120, 149624, -3248];
    let mut route = [
        [-82824, 153928, -3168],
        [-84632, 152616, -3168],
        [-83592, 152200, -3360],
        goal,
    ];
    assert!(risky_sector(start, goal, &route));
    route[2][2] = -3178;
    assert!(!risky_sector(start, goal, &route));
    assert!(!risky_sector(start, goal, &[goal]));
}

#[test]
fn only_client_updates_navigation_between_commands() {
    let mut run = super::super::tests::flat_navigation();
    let start = run.snapshot_position;
    let mut wire = Vec::new();
    let other = [800, 800, 0];
    write_frame(&mut wire, 0x53, 6, &hall_snapshot(other, 6)).unwrap();
    for (generation, id, tick, x) in [
        (1u32, 1u32, 105u64, 240i32),
        (1, 1, 104, 300),
        (2, 1, 106, 320),
        (1, 2, 107, 340),
    ] {
        let mut event = 1u32.to_le_bytes().to_vec();
        event.extend(7u32.to_le_bytes());
        event.extend(10u16.to_le_bytes());
        event.extend(generation.to_le_bytes());
        event.extend(id.to_le_bytes());
        event.extend(tick.to_le_bytes());
        for v in [x, 152, 0, 0] {
            event.extend(v.to_le_bytes());
        }
        write_frame(&mut wire, 0x40, 0, &event).unwrap();
    }
    for seq in 7..=8 {
        write_frame(&mut wire, 0x53, seq, &hall_snapshot(other, seq)).unwrap();
    }
    let mut stream = Snapshots(Cursor::new(wire), Vec::new());
    for expected in [start, [240, 152, 0], [240, 152, 0]] {
        let world = run.snapshot(&mut stream, &mut Evidence::Idle).unwrap();
        assert_eq!(world.own.position, expected);
    }
}

pub(super) fn hall_snapshot(start: Position, seq: u32) -> Vec<u8> {
    let goal = ActorSummary {
        position: [-84596, 152253, -3125],
        ..actor(2, 2, 0)
    };
    let mut snapshot = 1u32.to_le_bytes().to_vec();
    snapshot.extend([0; 8]);
    snapshot.push(3);
    snapshot.extend(1u32.to_le_bytes());
    snapshot.extend(seq.to_le_bytes());
    snapshot.push(1);
    for entry in [
        ActorSummary {
            position: start,
            ..actor(1, 1, 0)
        },
        goal,
    ] {
        snapshot.extend(entry.id.to_le_bytes());
        snapshot.push(entry.kind);
        snapshot.extend([0; 6]);
        for v in entry.position {
            snapshot.extend(v.to_le_bytes());
        }
        snapshot.extend([0; 28]);
        if entry.id == 1 {
            snapshot.extend(0u32.to_le_bytes());
            snapshot.extend(1u16.to_le_bytes());
        }
    }
    snapshot.extend([0; 2]);

    snapshot
}

pub(super) fn hall_movement(
    replies: &mut Vec<u8>,
    seq: u32,
    origin: Position,
    destination: Position,
    tick: u64,
    reports: &[(u64, Position)],
) {
    movement_frames(replies, seq, origin, destination, tick, reports, None);
}

pub(super) fn movement_frames(
    replies: &mut Vec<u8>,
    seq: u32,
    origin: Position,
    destination: Position,
    tick: u64,
    reports: &[(u64, Position)],
    shortened: Option<Position>,
) {
    let mut ack = 1u32.to_le_bytes().to_vec();
    ack.extend(seq.to_le_bytes());
    ack.extend([0; 6]);
    write_frame(replies, 0x31, seq, &ack).unwrap();
    let mut event = |kind: u16, time: u64, fields: Vec<u8>| {
        let mut data = 1u32.to_le_bytes().to_vec();
        data.extend(seq.to_le_bytes());
        data.extend(kind.to_le_bytes());
        if kind == 8 {
            data.extend(seq.to_le_bytes());
        }
        if kind != 2 {
            data.extend(1u32.to_le_bytes());
            data.extend(1u32.to_le_bytes());
            data.extend(time.to_le_bytes());
        }
        data.extend(fields);
        write_frame(replies, 0x40, 0, &data).unwrap();
    };
    event(8, tick, vec![]);
    let mut observed = vec![1];
    for v in destination.into_iter().chain(origin) {
        observed.extend(v.to_le_bytes());
    }
    event(9, tick, observed);
    if let Some(end) = shortened {
        let mut moved = 5u16.to_le_bytes().to_vec();
        moved.extend(1u32.to_le_bytes());
        for value in end.into_iter().chain(origin) {
            moved.extend(value.to_le_bytes());
        }
        event(2, tick, moved);
    }
    for &(time, point) in reports {
        let fields = point
            .into_iter()
            .chain([0])
            .flat_map(i32::to_le_bytes)
            .collect();
        event(10, time, fields);
    }

    write_frame(replies, 0x53, seq + 1, &hall_snapshot(origin, seq)).unwrap();
}

#[test]
#[ignore = "Нужна локальная геодата Gludin"]
fn blocked_exit_of_0_2_52_keeps_the_room_sectors() {
    let start = [-84008, 152024, -3120];
    let outside = [-84008, 151784, -3112];
    let mut run = super::super::tests::flat_navigation();
    run.snapshot_position = start;
    let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    let sectors = nav.city_sectors(start, GLUDIN).unwrap();
    run.city = Some(Survey::new(GLUDIN, sectors.clone()));
    run.navigator = Some(nav);
    let mut replies = Vec::new();
    write_frame(&mut replies, 0x53, 6, &hall_snapshot(start, 1)).unwrap();
    hall_movement(
        &mut replies,
        7,
        start,
        outside,
        1000,
        &[(1100, start), (2800, start)],
    );
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let mut log = Vec::new();
    assert!(
        !leave_initial_room(&mut run, &mut stream, start, &mut |event| {
            log.push(event.to_owned());
            Ok(())
        })
        .unwrap()
    );
    assert!(log
        .iter()
        .any(|line| line.starts_with("event=unstuck_assessment")
            && line.contains("recommended=false")));
    assert!(!log.iter().any(|line| line.contains("unstuck_required")));
    assert_eq!(stream.1.len(), 1);
    assert_eq!(run.city.unwrap().sectors, sectors);
    assert!(run
        .navigator
        .unwrap()
        .initial_exits(start)
        .unwrap()
        .is_empty());
}

#[test]
fn manual_recovery_needs_confirmed_exits_time_and_position() {
    let start = [0, 0, 0];
    let assess =
        |confirmed, ms, last| recovery_reason(confirmed, Duration::from_millis(ms), start, last);
    assert_eq!(assess(true, 119999, Some(start)), "observation_short");
    assert_eq!(assess(true, 120000, Some([48, 0, 0])), "isolated_start");
    assert_eq!(assess(true, 120001, Some([49, 0, 0])), "away_from_start");
    assert_eq!(assess(false, 120001, Some(start)), "exit_not_confirmed");
    assert_eq!(assess(true, 120001, None), "position_unknown");
}

#[test]
#[ignore = "Нужна локальная геодата Gludin"]
fn isolated_start_of_0_2_52_rebuilds_only_after_confirmed_exit() {
    let start = [-84008, 152024, -3120];
    let outside = [-84008, 151784, -3112];
    let mut run = super::super::tests::flat_navigation();
    run.snapshot_position = start;
    let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    let sectors = nav.city_sectors(start, GLUDIN).unwrap();
    assert_eq!(sectors.len(), 4);
    let exits = nav.initial_exits(start).unwrap();
    assert_eq!(exits.len(), 1);
    assert_eq!(exits[0].end, outside);
    run.city = Some(Survey::new(GLUDIN, sectors));
    run.navigator = Some(nav);
    let mut replies = Vec::new();
    write_frame(&mut replies, 0x53, 6, &hall_snapshot(start, 1)).unwrap();
    hall_movement(
        &mut replies,
        7,
        start,
        outside,
        1000,
        &[(2400, [-84008, 151790, -3129])],
    );
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    assert!(
        leave_initial_room(&mut run, &mut stream, start, &mut |event| {
            println!("{event}");
            Ok(())
        })
        .unwrap()
    );
    assert_eq!(stream.1.len(), 1);
    assert_eq!(run.city.unwrap().sectors.len(), 148);
    assert!(run
        .navigator
        .unwrap()
        .initial_exits(outside)
        .unwrap()
        .is_empty());
}

#[test]
#[ignore = "Нужна локальная геодата Gludin"]
fn closed_door_of_0_2_52_tolerates_sideways_drift() {
    replay_door(
        &[
            (225888843, [-84009, 151869, -3129]),
            (225894968, [-84008, 151869, -3129]),
        ],
        false,
        true,
    );
}

fn replay_clan_hall(left_corridor: bool, returned: bool) {
    let first = if left_corridor {
        [-84048, 151811, -3129]
    } else {
        [-84011, 151811, -3129]
    };
    let stopped = [-84008, 151869, -3129];
    replay_door(
        &[
            (224372437, first),
            (224373640, stopped),
            (224379343, stopped),
        ],
        left_corridor,
        returned,
    );
}

fn replay_door(reports: &[(u64, Position)], left_corridor: bool, returned: bool) {
    let start = [-84011, 151778, -3129];
    let stopped = [-84008, 151869, -3129];
    let end = [-84008, 152024, -3112];
    let goal = ActorSummary {
        position: [-84596, 152253, -3125],
        ..actor(2, 2, 0)
    };
    let mut run = super::super::tests::flat_navigation();
    let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    let sectors = nav.city_sectors([-84184, 150824, -3120], GLUDIN).unwrap();
    let Route::Found(points) = nav
        .route_with_passages(start, goal.position, 80, &mut |_| Ok(()))
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(points[0], end);
    assert!(!nav.can_walk(stopped, start).unwrap());
    run.city = Some(Survey::new(GLUDIN, sectors));
    run.navigator = Some(nav);
    let mut replies = Vec::new();
    hall_movement(&mut replies, 6, start, end, reports[0].0 - 100, reports);
    if !left_corridor {
        let actual = if returned {
            [-84010, 151786, -3129]
        } else {
            stopped
        };
        let tick = reports.last().unwrap().0 + 100;
        hall_movement(
            &mut replies,
            8,
            stopped,
            start,
            tick,
            &[(tick + 500, actual)],
        );
    }
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let mut events = Vec::new();
    let result = run.navigate(
        &mut stream,
        start,
        Candidate {
            actor: goal,
            preview: Some(points),
        },
        80,
        WalkMode::Route,
        &mut |event| {
            events.push(event.to_owned());
            Ok(())
        },
    );
    if left_corridor || !returned {
        assert!(result.is_err());
        assert_eq!(stream.1.len(), if left_corridor { 1 } else { 2 });
        assert!(!events
            .iter()
            .any(|line| line.starts_with("event=passage_rejected")
                || line.starts_with("event=passage_return_confirmed")));
        if left_corridor {
            assert!(events
                .iter()
                .any(|line| line.starts_with("event=passage_return_blocked")));
        }
        return;
    }
    assert!(
        matches!(&result, Err(NavFailure::Unreachable(_))),
        "{result:?} {events:?}"
    );
    assert_eq!(stream.1.len(), 2);
    assert_eq!(run.route_position, Some([-84010, 151786, -3129]));
    for name in ["event=passage_return_confirmed", "event=passage_rejected"] {
        assert_eq!(
            events.iter().filter(|line| line.starts_with(name)).count(),
            1
        );
    }
    let nav = run.navigator.as_mut().unwrap();
    nav.reset_obstacles();
    // Новый подход может проверить единственный выход даже до истечения TTL.
    let mut retried = false;
    assert!(matches!(
        nav.route_with_passages(start, goal.position, 80, &mut |line| {
            retried |= line == "event=route_cache_retry";
            Ok(())
        })
        .unwrap(),
        Route::Found(_)
    ));
    assert!(retried);
    assert!(matches!(
        nav.route(start, [-84760, 151665, -3129], 80).unwrap(),
        Route::Found(_)
    ));
}

#[test]
fn disappearing_npc_does_not_cancel_the_single_invitation_to_a_nearby_player() {
    // Один проходимый блок в центре города, остальные выше на 3120 единиц.
    let root = crate::run_log::create_run_directory(&std::env::temp_dir(), "city-visit").unwrap();
    std::fs::create_dir(root.join("geodata")).unwrap();
    let mut region = vec![0; 256 * 256 * 3];
    let block = ((-82000i32).div_euclid(128).rem_euclid(256) * 256 + 151000 / 128 % 256) as usize;
    region[block * 3 + 1..block * 3 + 3].copy_from_slice(&(-3120i16).to_le_bytes());
    std::fs::write(root.join("geodata/17_22.l2j"), region).unwrap();
    let snapshot = |revision: u32, selected: u32| {
        let mut data = 1u32.to_le_bytes().to_vec();
        data.extend([0; 8]);
        data.push(3);
        data.extend(1u32.to_le_bytes());
        data.extend(revision.to_le_bytes());
        data.push(1);
        let other = if revision <= 6 {
            actor(2, 2, -82016)
        } else if revision == 11 {
            actor(3, 1, -77000)
        } else {
            actor(3, 1, -81984)
        };
        for entry in [actor(1, 1, -82000), other] {
            data.extend(entry.id.to_le_bytes());
            data.push(entry.kind);
            data.extend([0; 6]);
            for coordinate in entry.position {
                data.extend(coordinate.to_le_bytes());
            }
            data.extend([0; 28]);
            if entry.id == 1 {
                data.extend(selected.to_le_bytes());
                data.extend(1u16.to_le_bytes());
            }
        }
        data.extend([0; 2]);
        data
    };
    // Пока выбирали игрока, он сам оказался рядом. Повторного выбора,
    // взаимодействия или движения к прежним координатам быть не должно.
    for (id, kind, selected, expected) in [(3, 1, 3, vec![6, 0, 3, 0, 0, 0]), (0, 0, 0, vec![7, 0])]
    {
        let mut replies = Vec::new();
        let mut ack = 1u32.to_le_bytes().to_vec();
        ack.extend(6u32.to_le_bytes());
        ack.extend([0; 6]);
        write_frame(&mut replies, 0x31, 6, &ack).unwrap();
        write_frame(&mut replies, 0x53, 7, &snapshot(7, selected)).unwrap();
        let mut stream = Snapshots(Cursor::new(replies), Vec::new());
        let world = super::super::world_snapshot(&snapshot(1, 2), 1).unwrap();
        let mut run = ActionRun::new(
            &Session { id: 1, pid: 1 },
            super::super::world_snapshot(&snapshot(1, 2), 1).unwrap(),
            Some(root.clone()),
            &mut |_| Ok(()),
        )
        .unwrap();
        run.city = Some(Survey::new(GLUDIN, vec![]));
        let candidate = Candidate {
            actor: actor(id, kind, if id == 0 { -82016 } else { -82300 }),
            preview: Some(vec![[-82016, 151000, -3120]]),
        };
        assert!(!walk_to(
            &mut run,
            &mut stream,
            &world,
            candidate,
            VISIT_RADIUS,
            &mut |_| Ok(())
        )
        .unwrap());
        assert_eq!(stream.1, [expected]);
    }
    let snapshot = |revision| snapshot(revision, 0);
    let mut replies = Vec::new();
    for seq in 6..=15u32 {
        if seq == 10 {
            let mut ack = 1u32.to_le_bytes().to_vec();
            ack.extend(seq.to_le_bytes());
            ack.extend([0; 6]);
            write_frame(&mut replies, 0x31, seq, &ack).unwrap();
            continue;
        }
        write_frame(&mut replies, 0x53, seq, &snapshot(seq)).unwrap();
    }
    let mut events = Vec::new();
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let result = tour(
        &mut stream,
        &Session { id: 1, pid: 1 },
        1,
        super::super::world_snapshot(&snapshot(1), 1).unwrap(),
        Some(root.clone()),
        |event| {
            events.push(event.to_owned());
            Ok(())
        },
    );
    std::fs::remove_dir_all(root).unwrap();
    assert_eq!(result.unwrap(), "city_tour=partial");
    let mut say = vec![4, 0, 0, 0, 0, 0];
    super::super::put_string(&mut say, "Спорим, не убежишь от меня?").unwrap();
    say.extend([0, 0]);
    assert_eq!(stream.1, [say]);
    assert!(events
        .iter()
        .any(|line| line.contains("reason=nearby_actor") && line.contains("city_step=1")));
    assert!(events
        .iter()
        .any(|line| line.contains("city_skipped id=2 reason=target_lost")));
    assert!(events
        .iter()
        .any(|line| line.contains("city_visited id=3 kind=1 result=close_enough")));
    assert!(events
        .iter()
        .any(|e| e.contains("seen=2 visited=1 skipped=1 sectors=1 missed_sectors=0")));
}

#[test]
fn rejects_missing_map_before_sending_a_command() {
    let mut stream = std::io::Cursor::new(Vec::new());
    let error = tour(
        &mut stream,
        &Session { id: 1, pid: 1 },
        1,
        scene(),
        None,
        |_| Ok(()),
    )
    .unwrap_err();
    assert!(error.starts_with("ERR-IG-034"));
    assert!(stream.into_inner().is_empty());
}

#[test]
fn passing_credits_only_visible_points_within_the_spatial_radius_once() {
    let mut nav = super::super::tests::flat_navigation().navigator.unwrap();
    let position = [552, 552, 0];
    let blocked = [600, 552, 0];
    assert!(nav.block_exit(position, blocked).unwrap());
    let mut survey = Survey::new(
        GLUDIN,
        vec![
            [360, 552, 0],
            blocked,
            [552, 616, 0],
            [552, 359, 0],
            [552, 552, 193],
        ],
    );
    let mut events = Vec::new();
    for _ in 0..2 {
        survey
            .cover_nearby(position, &mut nav, &mut |event| {
                events.push(event.to_owned());
                Ok(())
            })
            .unwrap();
    }
    assert_eq!(events.len(), 2);
    assert!(events.iter().all(|line| line.contains("source=passing")));
    assert_eq!(survey.passing_sectors, 2);
    assert_eq!(survey.sectors.len(), 3);
    assert!(survey.sectors.contains(&blocked));
    assert!(survey.sectors.contains(&[552, 359, 0]));
    assert!(survey.sectors.contains(&[552, 552, 193]));
    assert!(survey.visited.is_empty());
}

#[test]
fn retreat_uses_recent_positions_when_the_pivot_is_too_close() {
    let mut run = super::super::tests::flat_navigation();
    let nav = run.navigator.as_mut().unwrap();
    let mut survey = Survey::new(GLUDIN, Vec::new());
    let start = [152, 152, 0];
    let back = [152, 296, 0];
    survey.motion.previous = Some((1, [152, 168, 0]));
    survey
        .reports
        .push_back((back, Instant::now() - Duration::from_secs(10)));
    assert_eq!(survey.retreat_point(start, nav).unwrap(), None);
    survey.reports.push_back((back, Instant::now()));
    assert_eq!(survey.retreat_point(start, nav).unwrap(), Some(back));
    nav.update_actors(std::iter::once(back));
    assert_eq!(survey.retreat_point(start, nav).unwrap(), None);
}

#[test]
fn backtrack_over_two_missing_turns_keeps_batched_reports_and_partial_progress() {
    let mut run = super::super::tests::flat_navigation();
    let start = [200, 200, 128];
    let first = [280, 200, 136];
    let second = [280, 280, 136];
    let last = [360, 280, 136];
    let partial = [320, 280, 136];
    run.city = Some(Survey::new(
        CityBounds {
            center: [280, 280],
            radius: 800,
        },
        vec![start],
    ));
    let mut events = Vec::new();
    let mut log = |line: &str| {
        events.push(line.to_owned());
        Ok(())
    };
    // Имитируем сохранённые отчёты до начала восстановления.
    for (seq, origin, waypoint) in [(6, start, first), (8, first, second), (10, second, last)] {
        let mut replies = Vec::new();
        let tick = u64::from(seq) * 1000;
        hall_movement(
            &mut replies,
            seq,
            origin,
            waypoint,
            tick,
            &[(tick + 10, origin), (tick + 510, waypoint)],
        );
        let mut stream = Snapshots(Cursor::new(replies), Vec::new());
        let leg = super::super::RouteLeg {
            origin,
            waypoint,
            next: None,
            source: WalkMode::Route,
        };
        let mut evidence = run.start_leg(&mut stream, &leg, 0, &mut log).unwrap();
        run.snapshot(&mut stream, &mut evidence).unwrap();
        run.steering
            .trail
            .flush(run.navigator.as_mut().unwrap(), false, &mut log)
            .unwrap();
    }
    assert_eq!(run.route_position, Some(last));
    assert_eq!(run.steering.trail.recent_pair, Some((last, second)));
    let mut replies = Vec::new();
    for (seq, from, to) in [
        (12, last, second),
        (15, partial, second),
        (18, second, first),
        (21, first, start),
    ] {
        write_frame(&mut replies, 0x53, seq, &hall_snapshot(from, seq)).unwrap();
        let tick = u64::from(seq) * 1000;
        if seq == 12 {
            hall_movement(
                &mut replies,
                seq + 1,
                from,
                to,
                tick,
                &[(tick + 250, partial), (tick + 1900, partial)],
            );
        } else {
            hall_movement(&mut replies, seq + 1, from, to, tick, &[(tick + 500, to)]);
        }
    }
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let result = run.recover_threshold(&mut stream, last, &mut log);
    assert_eq!(result, Ok(start), "{events:?}");
    assert_eq!(stream.1.len(), 4);
    assert_eq!(run.city.unwrap().sectors, [start]);
    assert!(events
        .iter()
        .any(|e| e.starts_with("event=route_backtrack_partial ")));
    assert!(events
        .iter()
        .any(|e| e.starts_with("event=route_backtrack_completed ") && e.contains("episode=1")));
    assert!(events
        .iter()
        .filter(|e| e.starts_with("event=route_anchor "))
        .all(|e| e.contains("episode=1")));
    assert!(!events
        .iter()
        .any(|e| e.starts_with("event=recovery_progress ")));
}

#[test]
fn trail_returns_through_a_corner_in_two_confirmed_steps() {
    let safe = [200, 200, 0];
    let corner = [600, 200, 0];
    let origin = [600, 600, 0];
    let mut run = super::super::tests::flat_navigation();
    let mut log = |_: &str| Ok(());
    for point in [safe, corner, origin] {
        run.steering
            .trail
            .observe(
                run.navigator.as_mut().unwrap(),
                point,
                true,
                point != safe,
                &mut log,
            )
            .unwrap();
    }
    let mut replies = Vec::new();
    for (seq, from, to, tick) in [(6, origin, corner, 1000), (9, corner, safe, 4000)] {
        write_frame(&mut replies, 0x53, seq, &hall_snapshot(from, seq)).unwrap();
        hall_movement(&mut replies, seq + 1, from, to, tick, &[(tick + 2500, to)]);
    }
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    assert_eq!(run.backtrack(&mut stream, origin, &mut log), Ok(safe));
    assert_eq!(stream.1.len(), 2);
}

#[test]
fn no_history_uses_a_checked_side_step_and_never_credits_the_sector() {
    let mut run = super::super::tests::flat_navigation();
    let start = [520, 280, 0];
    let goal = [880, 280, 0];
    let step = [456, 280, 0];
    run.city = Some(Survey::new(
        CityBounds {
            center: [520, 280],
            radius: 800,
        },
        vec![goal],
    ));
    run.steering.local_motion.tried = vec![goal, goal];
    run.route_position = Some(start);
    run.client_tick = Some(900);
    let mut replies = Vec::new();
    write_frame(&mut replies, 0x53, 6, &hall_snapshot(start, 6)).unwrap();
    hall_movement(&mut replies, 7, start, step, 1000, &[(1410, step)]);
    let exit = run
        .navigator
        .as_mut()
        .unwrap()
        .escape_step(step, &[start])
        .unwrap()
        .unwrap()
        .0;
    assert!(distance_squared(exit, start) >= 128 * 128, "{exit:?}");
    hall_movement(&mut replies, 9, step, exit, 1600, &[(2400, exit)]);
    write_frame(&mut replies, 0x53, 11, &hall_snapshot(exit, 11)).unwrap();
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let result = run.leave_trap(&mut stream, start, 0, actor(0, 0, 0), &mut |_| Ok(()));
    assert_eq!(result, Ok(exit));
    assert_eq!(stream.1.len(), 2);
    assert_eq!(run.city.unwrap().sectors, [goal]);
}

#[test]
fn exhausted_side_steps_return_to_a_confirmed_position() {
    let origin = [520, 280, 0];
    let safe = [200, 280, 0];
    let mut run = super::super::tests::flat_navigation();
    let mut events = Vec::new();
    let mut log = |line: &str| {
        events.push(line.to_owned());
        Ok(())
    };
    for point in [safe, [400, 280, 0], origin] {
        run.steering
            .trail
            .observe(
                run.navigator.as_mut().unwrap(),
                point,
                true,
                false,
                &mut log,
            )
            .unwrap();
    }
    run.steering.local_motion.tried = vec![origin, origin];
    let mut replies = Vec::new();
    write_frame(&mut replies, 0x53, 6, &hall_snapshot(origin, 1)).unwrap();
    hall_movement(&mut replies, 7, origin, safe, 1000, &[(2000, safe)]);
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let result = run.leave_trap(&mut stream, origin, 0, actor(0, 0, 0), &mut log);
    assert_eq!(result, Ok(safe), "{events:?}");
    assert!(events
        .iter()
        .any(|line| line.starts_with("event=route_backtrack_completed")));
    assert_eq!(run.route_position, Some(safe));
}

#[test]
#[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
fn street_of_0_2_75_returns_at_client_height_before_resuming_the_survey() {
    let start = [-84317, 152536, -3178];
    let landing = [-84317, 152632, -3178];
    let actual = [-84317, 152628, -3178];
    let mut run = super::super::tests::flat_navigation();
    let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    nav.city_sectors([-83912, 152760, -3168], GLUDIN).unwrap();
    run.navigator = Some(nav);
    run.route_position = Some(start);
    run.client_tick = Some(3281);
    let mut survey = Survey::new(GLUDIN, vec![landing]);
    survey.reports.push_back((start, Instant::now()));
    run.city = Some(survey);

    let mut replies = Vec::new();
    hall_movement(&mut replies, 6, start, landing, 3400, &[(3900, actual)]);
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let mut events = Vec::new();
    let result = run.recover_threshold(&mut stream, start, &mut |event| {
        events.push(event.to_owned());
        Ok(())
    });

    assert_eq!(result, Ok(actual), "{events:?}");
    assert_eq!(run.route_position, Some(actual));
    assert_eq!(run.city.unwrap().sectors, [landing]);
    assert_eq!(stream.1.len(), 1);
    assert!(events
        .iter()
        .any(|e| e.starts_with("event=city_origin_restored ")));
}

#[test]
#[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
fn gate_of_0_2_66_keeps_progress_and_finds_a_supported_exit() {
    let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    nav.city_sectors([-84808, 151912, -3128], GLUDIN).unwrap();
    let origin = [-84569, 152478, -3178];
    let previous = [-84581, 152519, -3178];
    let actual = [-84598, 152577, -3178];
    let goal = [-84600, 152584, -3264];
    assert!(super::super::trail::advanced(origin, actual, goal));
    assert!(!super::super::trail::advanced(origin, origin, goal));
    assert!(!super::super::trail::advanced(origin, goal, goal));
    assert!(nav.observe_floor(previous, actual).unwrap());
    assert_eq!(nav.observed_waypoint(previous, goal).unwrap()[2], -3178);
    let exit = nav.lateral_exit(actual, 1, &[], None).unwrap().unwrap();
    assert!(nav.can_walk(actual, exit).unwrap(), "{exit:?}");
    assert!(nav.can_walk(exit, actual).unwrap());
    assert!(exit[1] < 152608);
    nav.forget_floor(actual).unwrap();
    assert_eq!(nav.observed_waypoint(previous, goal).unwrap(), goal);
}

#[test]
fn navigation_replay_stationary_retreat_uses_another_heading() {
    replay_retreat([520, 520, 0], false);
}

#[test]
fn navigation_replay_partial_retreat_uses_actual_position() {
    replay_retreat([560, 520, 0], true);
}

fn replay_retreat(observed: Position, partial: bool) {
    let origin = [520, 520, 0];
    let failed = [520, 584, 0];
    let back = [600, 520, 0];
    let mut run = super::super::tests::flat_navigation();
    run.city = Some(Survey::new(
        CityBounds {
            center: [520, 520],
            radius: 1024,
        },
        vec![],
    ));
    run.route_position = Some(origin);
    let mut replies = Vec::new();
    write_frame(&mut replies, 0x53, 6, &hall_snapshot(origin, 6)).unwrap();
    // Два отчёта клиента подтверждают простой даже внутри одного опроса.
    hall_movement(
        &mut replies,
        7,
        origin,
        back,
        1000,
        &[(1203, observed), (2800, observed)],
    );
    write_frame(&mut replies, 0x53, 9, &hall_snapshot(origin, 9)).unwrap();
    let mut scene = super::super::tests::flat_navigation();
    let nav = scene.navigator.as_mut().unwrap();
    nav.observe_blockage(origin, back).unwrap();
    nav.block_exit(origin, back).unwrap();
    let (step, _) = nav.escape_step(origin, &[failed, back]).unwrap().unwrap();
    assert!(step[0] < origin[0] || step[1] < origin[1]);
    hall_movement(&mut replies, 10, origin, step, 2900, &[(3600, step)]);
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let mut events = Vec::new();
    let result = run.recover(&mut stream, origin, Some(back), Some(failed), &mut |line| {
        events.push(line.to_owned());
        Ok(())
    });
    assert_eq!(
        result,
        Ok(if partial { observed } else { step }),
        "{events:?}"
    );
    assert_eq!(stream.1.len(), if partial { 1 } else { 2 });
    assert!(events
        .iter()
        .any(|e| e.starts_with("event=recovery_blocked")));
}

#[test]
fn fourth_stop_in_navigation_interrupts_the_current_plan() {
    let origin = [280, 280, 0];
    let waypoint = [280, 376, 0];
    let mut run = super::super::tests::flat_navigation();
    let bounds = CityBounds {
        center: [280, 280],
        radius: 1024,
    };
    let goal = [72, 280, 0];
    run.city = Some(Survey::new(bounds, vec![]));
    for _ in 0..3 {
        run.steering.local_motion.failure(origin, waypoint);
    }
    let exit = run
        .navigator
        .as_mut()
        .unwrap()
        .lateral_exit(origin, 1, &[], None)
        .unwrap()
        .unwrap();
    let mut replies = Vec::new();
    hall_movement(
        &mut replies,
        6,
        origin,
        waypoint,
        1000,
        &[(1200, origin), (2800, origin)],
    );
    write_frame(&mut replies, 0x53, 8, &hall_snapshot(origin, 8)).unwrap();
    hall_movement(&mut replies, 9, origin, exit, 2900, &[(3400, exit)]);
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let mut events = Vec::new();
    let result = run.navigate(
        &mut stream,
        origin,
        Candidate {
            actor: ActorSummary {
                position: goal,
                ..actor(0, 0, 0)
            },
            preview: Some(vec![waypoint]),
        },
        SECTOR_RADIUS,
        WalkMode::Route,
        &mut |line| {
            events.push(line.to_owned());
            Ok(())
        },
    );
    assert!(
        events
            .iter()
            .any(|line| line.starts_with("event=route_escape_confirmed")),
        "{result:?} {events:?}"
    );
    assert_eq!(result, Ok(0));
    assert_eq!(stream.1.len(), 2);
    assert_eq!(run.route_position, Some(exit));
}

#[test]
#[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
fn columns_of_0_2_65_offer_an_exit_across_the_motion_axis() {
    let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    nav.city_sectors([-84088, 154200, -3176], GLUDIN).unwrap();
    for y in [151918, 151937, 151969] {
        let origin = [-84808, y, -3129];
        let exit = nav.lateral_exit(origin, 1, &[], None).unwrap().unwrap();
        assert!(exit[0] <= -84840, "{origin:?} -> {exit:?}");
        assert!(exit[1].abs_diff(y) <= 8);
        assert!(nav.has_start_layer(exit).unwrap());
        assert_ne!(
            nav.lateral_exit(origin, 1, &[exit], None).unwrap(),
            Some(exit)
        );
        assert_eq!(
            nav.lateral_exit(origin, 1, &[], Some([-84832, y, -3129]))
                .unwrap(),
            None
        );
        nav.update_actors(std::iter::once([-84832, y, -3129]));
        assert_eq!(nav.lateral_exit(origin, 1, &[], None).unwrap(), None);
        nav.update_actors(std::iter::empty());
        assert_eq!(
            nav.lateral_exit([-84808, y, -3184], 1, &[], None)
                .unwrap()
                .filter(|point| point[0] < -84808),
            None
        );
    }
}

#[test]
#[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
fn columns_of_0_2_65_try_a_new_heading_after_side_steps() {
    let mut run = super::super::tests::flat_navigation();
    let origin = [-84808, 151918, -3129];
    let goal = [-85752, 151752, -3088];
    let target = ActorSummary {
        position: goal,
        ..actor(0, 0, 0)
    };
    let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    let exit = nav.lateral_exit(origin, 1, &[], None).unwrap().unwrap();
    run.navigator = Some(nav);
    run.city = Some(Survey::new(GLUDIN, vec![goal]));
    let mut replies = Vec::new();
    write_frame(&mut replies, 0x53, 6, &hall_snapshot(origin, 6)).unwrap();
    hall_movement(&mut replies, 7, origin, exit, 1000, &[(1400, exit)]);
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let mut events = Vec::new();
    let mut log = |line: &str| {
        events.push(line.to_owned());
        Ok(())
    };
    assert_eq!(
        run.leave_trap(&mut stream, origin, 0, target, &mut log)
            .unwrap(),
        exit
    );
    assert_eq!(run.route_position, Some(exit));
    run.steering.local_motion.tried.push(origin);
    assert_eq!(stream.1.len(), 1);
    let nav = run.navigator.as_mut().unwrap();
    let next = nav.small_exit(exit, &[exit, origin]).unwrap().unwrap();
    assert!(nav.can_walk(next, exit).unwrap());
    assert_ne!(next, origin);
    let mut replies = Vec::new();
    write_frame(&mut replies, 0x53, 9, &hall_snapshot(exit, 9)).unwrap();
    hall_movement(&mut replies, 10, exit, next, 2000, &[(2400, next)]);
    let safe = nav.escape_step(next, &[exit]).unwrap().unwrap().0;
    assert!(
        distance_squared(safe, exit) >= 128 * 128,
        "{exit:?} {next:?} {safe:?}"
    );
    hall_movement(&mut replies, 12, next, safe, 3000, &[(3850, safe)]);
    write_frame(&mut replies, 0x53, 14, &hall_snapshot(safe, 14)).unwrap();
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    assert_eq!(
        run.leave_trap(&mut stream, exit, 1, target, &mut log),
        Ok(safe)
    );
    assert_eq!(stream.1.len(), 2);
    assert_eq!(run.city.unwrap().sectors, [goal]);
    assert!(events
        .iter()
        .any(|line| line.starts_with("event=route_escape_confirmed")));
}

#[test]
fn sacks_of_0_2_64_recognize_the_loop_before_the_short_step_times_out() {
    use super::super::{LegOutcome, LegSample, ReplanReason, RouteLeg, CLIENT_REPORT};

    let mut run = super::super::tests::flat_navigation();
    run.city = Some(Survey::new(GLUDIN, Vec::new()));
    let goal = [-84408, 154216, -3168];
    let sector = ActorSummary {
        position: goal,
        ..actor(0, 0, 0)
    };
    let leg = RouteLeg {
        origin: [-84086, 154193, -3178],
        waypoint: [-84104, 154200, -3168],
        next: Some([-84216, 154120, -3168]),
        source: WalkMode::Route,
    };
    let sample = || LegSample {
        position: leg.origin,
        source: CLIENT_REPORT,

        near_endpoint: false,
        stalled: false,
        turn_distance: 24,
    };
    assert!(run
        .evaluate_position(&leg, sector, sector, SECTOR_RADIUS, sample())
        .unwrap()
        .is_none());
    let nav = run.navigator.as_mut().unwrap();
    nav.avoid_after_retreat([-84146, 154204, -3168]);
    // Уже на третьей попытке Pawn вернулся к тому же препятствию без продвижения.
    assert!(nav.repeated_stall([-84081, 154185, -3178], goal));
    assert!(!nav.repeated_stall([-84200, 154204, -3178], goal));
    assert!(!nav.repeated_stall([-84146, 154204, -3100], goal));
    assert!(matches!(
        run.evaluate_position(&leg, sector, sector, SECTOR_RADIUS, sample())
            .unwrap(),
        Some(LegOutcome::Replan {
            reason: ReplanReason::NoProgress,
            ..
        })
    ));
}

#[test]
#[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
fn sacks_of_0_2_64_keep_both_sides_blocked_for_the_backup() {
    let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    let start = [-84152, 154200, -3160];
    let first = [-84146, 154204, -3168];
    let second = [-84081, 154185, -3178];
    let back = [-83998, 154200, -3178];
    let goal = [-84408, 154216, -3168];
    nav.city_sectors(start, GLUDIN).unwrap();
    nav.avoid_after_retreat(first);
    nav.avoid_after_retreat(second);
    assert!(nav.can_walk(second, back).unwrap());
    let backup = nav.take_sector_backup(goal).unwrap();
    nav.reset_obstacles();
    nav.begin_sector(backup);
    assert!(!nav.actors_clear(back, second));
    assert!(!nav.actors_clear([-84250, 154204, -3168], first));
    let Route::Found(path) = nav
        .route_with_passages(back, backup, SECTOR_RADIUS, &mut |_| Ok(()))
        .unwrap()
    else {
        panic!("нет маршрута к резерву {backup:?}");
    };
    let mut last = back;
    for point in path {
        assert!(nav.actors_clear(last, point));
        last = point;
    }
    assert!(distance_squared(last, backup) <= u128::from(SECTOR_RADIUS).pow(2));
}

#[test]
#[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
fn sacks_of_0_2_63_allow_an_alternative_sector_after_retreat() {
    let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    let start = [-84151, 154221, -3178];
    let center = [-84152, 154200, -3160];
    let goal = [-84408, 154216, -3168];
    let back = [-84098, 154250, -3178];
    nav.city_sectors([-83144, 150664, -3120], GLUDIN).unwrap();
    nav.avoid_after_retreat([-84116, 154221, -3178]);
    nav.avoid_obstruction(center, true);
    let mut survey = Survey::new(GLUDIN, Vec::new());
    for point in [
        back,
        [-84116, 154221, -3178],
        [-84130, 154219, -3178],
        start,
        start,
    ] {
        survey.reports.push_back((point, Instant::now()));
    }
    assert_eq!(survey.retreat_point(start, &mut nav).unwrap(), Some(back));
    nav.block_exit(start, [-84184, 154136, -3168]).unwrap();
    let backup = nav.take_sector_backup(goal).unwrap();
    nav.reset_obstacles();
    nav.begin_sector(goal);
    assert!(nav.actors_clear(back, start));
    nav.begin_sector(backup);
    let route = nav
        .route_with_passages(back, backup, SECTOR_RADIUS, &mut |_| Ok(()))
        .unwrap();
    let Route::Found(path) = route else {
        panic!("резерв {backup:?}, результат {route:?}")
    };
    assert!(!nav.actors_clear(back, start));
    let mut last = back;
    for point in path {
        assert!(nav.actors_clear(last, point));
        last = point;
    }
    assert!(distance_squared(last, backup) <= u128::from(SECTOR_RADIUS).pow(2));
}

#[test]
#[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
fn retreat_from_the_stall_of_0_2_48_checks_the_previous_report() {
    let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    let mut survey = Survey::new(GLUDIN, Vec::new());
    let origin = [-81386, 148993, -3123];
    let back = [-81206, 149027, -3110];
    let stalled = [-81102, 149046, -3098];
    nav.city_sectors(origin, GLUDIN).unwrap();
    assert_eq!(survey.retreat_point(stalled, &mut nav).unwrap(), None);
    for point in [origin, back, stalled, stalled] {
        survey.motion.observe(1, point);
    }
    assert_eq!(survey.retreat_point(stalled, &mut nav).unwrap(), Some(back));
    nav.update_actors(std::iter::once(back));
    assert_eq!(survey.retreat_point(stalled, &mut nav).unwrap(), None);
}

#[test]
#[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
fn gludin_cart_and_buildings_of_0_2_47() {
    use super::super::{LegOutcome, LegSample, ReplanReason, RouteLeg, CLIENT_REPORT};

    let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    let points = nav.city_sectors([-84632, 150840, -3120], GLUDIN).unwrap();
    let old_goal = [-82584, 149784, -3112];
    let point = *points
        .iter()
        .find(|p| (-82904..-82264).contains(&p[0]) && (149464..150104).contains(&p[1]))
        .unwrap();
    assert_ne!(point, old_goal);
    for (x, y) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
        let edge = [point[0] + x * 96, point[1] + y * 96, point[2]];
        assert!(nav.can_walk(point, edge).unwrap());
    }
    nav.update_actors(
        [
            [-82437, 150282, -3129],
            [-82640, 150016, -3120],
            [-82032, 150160, -3127],
        ]
        .into_iter(),
    );
    let mut position = [-81894, 149949, -3129];
    let Route::Found(path) = nav.route(position, point, SECTOR_RADIUS).unwrap() else {
        panic!("Не найден обход фургона");
    };
    let old_turn = [-82536, 149944, -3112];
    assert!(!path.contains(&old_turn));
    for waypoint in path {
        assert!(nav.can_walk(position, waypoint).unwrap());
        position = waypoint;
    }
    assert!(distance_squared(position, point) <= u128::from(SECTOR_RADIUS).pow(2));
    for (npc, reason) in [
        ([-84401, 149606, -3127], "outside_start_area"),
        ([-81266, 152076, -3125], "outside_return_area"),
        ([-79559, 150661, -3043], "outside_return_area"),
    ] {
        assert_eq!(
            nav.route(position, npc, VISIT_RADIUS).unwrap(),
            Route::Unreachable
        );
        assert_eq!(nav.city_route_failure(npc).unwrap(), reason);
    }
    let mut run = super::super::tests::flat_navigation();
    run.navigator = Some(nav);
    let leg = RouteLeg {
        origin: [-82547, 150171, -3129],
        waypoint: old_turn,
        next: Some([-82504, 149816, -3112]),
        source: WalkMode::Route,
    };
    let sector = ActorSummary {
        position: old_goal,
        ..actor(0, 0, 0)
    };
    let actual = [-82536, 149982, -3129];
    let sample = LegSample {
        position: actual,
        source: CLIENT_REPORT,

        near_endpoint: false,
        stalled: false,
        turn_distance: 24,
    };
    assert!(
        matches!(run.evaluate_position(&leg, sector, sector, SECTOR_RADIUS, sample).unwrap(),
        Some(LegOutcome::Replan {reason: ReplanReason::TurnClearance, position, ..}) if position == actual)
    );
    assert!(matches!(
        run.navigator
            .unwrap()
            .route(actual, old_goal, SECTOR_RADIUS)
            .unwrap(),
        Route::Found(_)
    ));
}

#[test]
#[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
fn gludin_survey_checks_reachable_sectors_and_bounds() {
    let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    let mut position = [-85032, 151000, -3104];
    let outside = [-86097, 151000, -3104];
    assert!(nav.city_sectors(outside, GLUDIN).is_err());
    let points = nav.city_sectors(position, GLUDIN).unwrap();
    assert!(points.len() > 50);
    assert!(points.iter().all(|&point| GLUDIN.contains(point)));
    assert_eq!(
        nav.route(position, outside, VISIT_RADIUS).unwrap(),
        Route::Unreachable
    );
    let total = points.len();
    let mut survey = Survey::new(GLUDIN, points);
    let mut world = scene();
    world.actors.clear();
    let mut reached = 0;
    let mut missed = 0;
    let mut length = 0.0;
    let mut reversals = 0;
    survey.motion.anchor = Some(position);
    while let Some(target) = survey.next(&world, position, &mut nav).unwrap() {
        survey.step += 1;
        match nav.route(position, target.position, SECTOR_RADIUS).unwrap() {
            Route::Found(path) => {
                for point in path {
                    assert!(GLUDIN.contains(point));
                    assert!(nav.can_walk(position, point).unwrap());
                    length += (distance_squared(position, point) as f64).sqrt();
                    if survey.motion.observe(survey.step, point).is_some() {
                        reversals += 1;
                    }
                    position = point;
                    survey
                        .cover_nearby(position, &mut nav, &mut |_| Ok(()))
                        .unwrap();
                }
                reached += 1;
            }
            other => {
                println!("Пропуск {position:?} -> {:?}: {other:?}", target.position);
                missed += 1;
            }
        }
    }
    let passing = survey.passing_sectors;
    println!("Целевых посещений {reached}, по пути {passing}, пропущено {missed}, длина {length}, разворотов {reversals}");
    assert_eq!(reached + passing, total);
    assert!(passing > 0);
    assert_eq!(missed, 0);
}

#[test]
fn return_trace_only_applies_to_the_current_report() {
    let mut survey = Survey::new(GLUDIN, Vec::new());
    let current = [-84317, 152536, -3178];
    let former = [-84280, 152540, -3178];
    let target = actor(2, 2, -82000);
    let trace = Some((current, former));

    survey
        .track_motion(current, target, former, trace, &mut |_| Ok(()))
        .unwrap();
    assert_eq!(survey.trace_return(), trace);
    survey
        .track_motion(former, target, current, trace, &mut |_| Ok(()))
        .unwrap();
    assert_eq!(survey.trace_return(), None);

    survey
        .track_motion(current, target, former, trace, &mut |_| Ok(()))
        .unwrap();
    survey.reset_motion();
    assert_eq!(survey.trace_return(), None);
}
