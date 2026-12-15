use super::tests::flat_navigation;
use super::*;

#[test]
fn district_search_survives_exhaustion_of_the_precomputed_reserves() {
    let mut nav = flat_navigation().navigator.unwrap();
    let start = [520, 520, 0];
    let bounds = crate::navigation::CityBounds {
        center: [520, 520],
        radius: 500,
    };
    let primary = nav
        .city_sectors(start, bounds)
        .unwrap()
        .into_iter()
        .find(|&p| nav.same_sector(start, p))
        .unwrap();
    let mut tried = vec![primary];
    while let Some(backup) = nav.take_sector_backup(*tried.last().unwrap()) {
        tried.push(backup);
    }
    assert!(tried.len() >= 4);
    let alternate = nav
        .sector_alternative(start, primary, &tried)
        .unwrap()
        .unwrap();
    assert!(nav.same_sector(primary, alternate));
    assert!(!nav.same_sector(primary, [660, 520, 0]));
    assert!(tried
        .iter()
        .all(|&p| distance_squared(p, alternate) >= 96 * 96));
    assert!(matches!(
        nav.route(start, alternate, 0).unwrap(),
        crate::navigation::Route::Found(_)
    ));
}

#[test]
#[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
fn gate_routes_of_0_2_77_survive_rejected_smoothing() {
    let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    nav.city_sectors(
        [-85032, 152833, -3170],
        crate::navigation::CityBounds {
            center: [-82000, 151000],
            radius: 4096,
        },
    )
    .unwrap();
    let before = nav.smoothing_retries;
    for (from, to) in [
        ([-85032, 152833, -3170], [-80024, 150424, -3360]),
        ([-84611, 152614, -3178], [-80024, 151064, -3360]),
    ] {
        let route = nav
            .route_with_passages(from, to, crate::navigation::SECTOR_RADIUS, &mut |_| Ok(()))
            .unwrap();
        assert!(
            matches!(route, crate::navigation::Route::Found(ref points) if !points.is_empty()),
            "Маршрут от {from:?} дал {route:?}, повторов {}",
            nav.smoothing_retries
        );
    }
    assert!(nav.smoothing_retries > before);
}

#[test]
#[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
fn gate_start_of_0_2_77_preserves_the_reported_level() {
    let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    let start = [-84616, 152600, -3168];
    let first = [-84615, 152599, -3178];
    let second = [-84604, 152588, -3178];
    let failed = [-84600, 152584, -3264];
    nav.city_sectors(
        start,
        crate::navigation::CityBounds {
            center: [-82000, 151000],
            radius: 4096,
        },
    )
    .unwrap();
    assert!(nav.level_step(first, &[]).unwrap().is_none());
    nav.penalize_approach(first, failed).unwrap();
    assert!(nav.observe_floor(first, second).unwrap());
    let step = nav.level_step(second, &[]).unwrap().unwrap();
    assert_eq!(step[2], second[2]);
    assert!(nav.can_walk(second, step).unwrap() && nav.can_walk(step, second).unwrap());
}

fn last_report(
    command: u32,
    leg: &RouteLeg,
    destination: Position,
    position: Position,
) -> MovementObservation {
    let mut observation = MovementObservation::for_leg(1, command, leg);
    observation.destination = Some(destination);
    let client = observation.client.as_mut().unwrap();
    client.observed_tick = Some(100);
    client.report = Some((500, position));
    observation
}

fn replay_ends(run: &mut ActionRun, use_map: bool) {
    // Без внешней карты переносим запись к центру плоского участка,
    // сохраняя все относительные расстояния и перепады высот.
    let cases = [
        (
            2446,
            [-78214, 151694, -2932],
            [-78200, 151544, -2976],
            [-78200, 151560, -3000],
            [-78200, 151566, -3001],
            Some([-78200, 151368, -2872]),
        ),
        (
            3133,
            [-80772, 150973, -3044],
            [-80645, 151181, -3044],
            [-80648, 151176, -3040],
            [-80651, 151170, -3044],
            None,
        ),
        (
            1894,
            [-81780, 153452, -3174],
            [-81832, 153512, -3160],
            [-81816, 153496, -3168],
            [-81811, 153491, -3174],
            None,
        ),
        (
            3030,
            [-79415, 153358, -3160],
            [-79753, 153566, -3161],
            [-79752, 153560, -3160],
            [-79746, 153556, -3161],
            None,
        ),
        (
            3210,
            [-82030, 153447, -3174],
            [-82158, 153402, -3174],
            [-82152, 153400, -3168],
            [-82145, 153400, -3174],
            None,
        ),
        (
            4524,
            [-78215, 151633, -2958],
            [-78168, 151656, -2904],
            [-78168, 151656, -2928],
            [-78174, 151652, -2937],
            Some([-78184, 151544, -2936]),
        ),
    ];
    for (command, origin, waypoint, end, reported, next) in cases {
        let map = |p: Position| {
            if use_map {
                p
            } else {
                [
                    520 + p[0] - reported[0],
                    520 + p[1] - reported[1],
                    p[2] - reported[2],
                ]
            }
        };
        let leg = RouteLeg {
            origin: map(origin),
            waypoint: map(waypoint),
            next: next.map(map),
            source: WalkMode::Route,
        };
        let position = map(reported);
        let observation = last_report(command, &leg, map(end), position);
        let (source, position) = observation.fresh_sample(None).unwrap();
        assert!(observation.near_endpoint(), "команда {command}");
        let sample = LegSample {
            position,
            source,
            near_endpoint: observation.near_endpoint(),
            stalled: false,
            turn_distance: LEG_TOLERANCE,
        };
        let nav = run.navigator.as_mut().unwrap();
        nav.clear_dialog_goal();
        let (id, goal, radius) = if command == 1894 {
            let npc = map([-81857, 153545, -3171]);
            assert!(nav.begin_dialog_probe(leg.waypoint, npc).unwrap());
            (270931110, npc, 80)
        } else if next.is_some() {
            (
                0,
                map([-78056, 151096, -2688]),
                crate::navigation::SECTOR_RADIUS,
            )
        } else {
            (0, leg.waypoint, RECOVERY_RADIUS)
        };
        let actor = ActorSummary {
            id,
            kind: if id == 0 { 0 } else { 2 },
            position: goal,
            attackable: false,
            dead: false,
        };
        let outcome = run
            .evaluate_position(&leg, actor, actor, radius, sample)
            .unwrap();
        if next.is_some() {
            let actual = match outcome {
                Some(LegOutcome::Turn(p)) => p,
                Some(LegOutcome::Replan {
                    position,
                    reason: ReplanReason::TurnClearance,
                    ..
                }) => position,
                _ => panic!("команда {command} требует поворота или пересчёта"),
            };
            assert_eq!(actual, position);
        } else {
            let Some(LegOutcome::Arrived(actual, CLIENT_REPORT, target)) = outcome else {
                panic!("команда {command} требует подтверждения по отчёту клиента");
            };
            assert_eq!(actual, position);
            assert_eq!(target, goal);
        }
    }
}

#[test]
fn six_last_reports_of_0_2_76_resolve_without_waiting() {
    replay_ends(&mut flat_navigation(), false);
}

#[test]
#[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
fn six_last_reports_of_0_2_76_on_gludin_map() {
    let mut run = flat_navigation();
    run.navigator = Some(Navigator::new(
        std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap(),
    ));
    replay_ends(&mut run, true);
}

#[test]
#[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
fn kasman_from_step_48_can_be_contacted_without_a_detour() {
    let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    let origin = [-80389, 153405, -3178];
    let npc = [-80448, 153408, -3176];
    assert!(nav.dialog_position(origin, npc).unwrap());
    let failed = [-80408, 153464, -3168];
    let back = [-80309, 153539, -3178];
    nav.block_exit(origin, failed).unwrap();
    nav.block_exit(origin, back).unwrap();
    nav.update_actors(std::iter::once(npc));
    let (point, _) = nav.escape_step(origin, &[failed, back]).unwrap().unwrap();
    assert!(nav.can_walk(origin, point).unwrap());
    for tried in [failed, back] {
        assert!(!crate::navigation::same_heading(origin, tried, point));
    }
}

#[test]
fn intermediate_destinations_of_0_2_76_keep_the_leg_active() {
    let short = RouteLeg {
        origin: [-84494, 149897, -3127],
        waypoint: [-84456, 149880, -3112],
        next: None,
        source: WalkMode::Route,
    };
    let first = last_report(
        645,
        &short,
        [-84488, 149880, -3120],
        [-84490, 149886, -3127],
    );
    assert!(!first.near_endpoint());

    let back = RouteLeg {
        origin: [-82030, 153447, -3174],
        waypoint: [-82158, 153402, -3174],
        ..short
    };
    let mut observation = last_report(
        3210,
        &back,
        [-82104, 153400, -3168],
        [-82098, 153403, -3174],
    );
    assert!(!observation.near_endpoint());
    let prior = observation;
    observation.destination = Some([-82152, 153400, -3168]);
    assert_eq!(observation.fresh_sample(Some(prior)), None);
    observation.client.as_mut().unwrap().report = Some((516, [-82145, 153400, -3174]));
    assert!(observation.fresh_sample(Some(prior)).is_some());
    assert!(observation.near_endpoint());
}

#[test]
fn endpoint_requires_progress_on_the_same_layer_and_no_superseding_correction() {
    let leg = RouteLeg {
        origin: [520, 520, 0],
        waypoint: [624, 520, 0],
        next: None,
        source: WalkMode::Route,
    };
    let end = [600, 520, 0];
    let sample = last_report(10, &leg, end, [588, 520, 0]);
    assert!(sample.near_endpoint());
    for rejected in [
        [587, 520, 0],
        [594, 525, 0],
        [601, 520, 0],
        [594, 520, 17],
        leg.origin,
    ] {
        assert!(!last_report(10, &leg, end, rejected).near_endpoint());
    }
    let mut corrected = sample;
    corrected.actual = Some(("PositionValidated", leg.origin));
    assert!(!corrected.near_endpoint());
    let mut silent = sample;
    silent.client.as_mut().unwrap().report = None;
    assert!(!silent.near_endpoint());
    let mut stale = sample;
    stale.client.as_mut().unwrap().observed_tick = Some(500);
    assert!(!stale.near_endpoint());
    let mut no_server = sample;
    no_server.destination = None;
    assert!(!no_server.near_endpoint());

    let sideways = RouteLeg {
        origin: [578, 520, 0],
        waypoint: [600, 544, 0],
        ..leg
    };
    assert!(!last_report(10, &sideways, end, [593, 520, 0]).near_endpoint());
    let away = RouteLeg {
        origin: [578, 520, 0],
        waypoint: [580, 520, 0],
        ..leg
    };
    assert!(!last_report(10, &away, end, [595, 520, 0]).near_endpoint());
}

#[test]
fn endpoint_does_not_authorize_an_occupied_stand_or_an_unsafe_retreat() {
    let mut run = flat_navigation();
    let position = [520, 520, 0];
    let leg = RouteLeg {
        origin: [420, 520, 0],
        waypoint: [552, 520, 0],
        next: None,
        source: WalkMode::Route,
    };
    let sample = || LegSample {
        position,
        source: CLIENT_REPORT,
        near_endpoint: true,
        stalled: false,
        turn_distance: LEG_TOLERANCE,
    };
    let actor = ActorSummary {
        id: 2,
        kind: 2,
        position: [590, 520, 0],
        attackable: false,
        dead: false,
    };
    let nav = run.navigator.as_mut().unwrap();
    assert!(nav
        .begin_dialog_probe(leg.waypoint, actor.position)
        .unwrap());
    nav.update_actors([position].into_iter());
    assert!(matches!(
        run.evaluate_position(&leg, actor, actor, 80, sample())
            .unwrap(),
        Some(LegOutcome::Replan {
            reason: ReplanReason::ApproachSide,
            ..
        })
    ));

    let back = RouteLeg {
        waypoint: [535, 520, 0],
        ..leg
    };
    let anchor = ActorSummary {
        id: 0,
        kind: 0,
        position: back.waypoint,
        ..actor
    };
    run.navigator
        .as_mut()
        .unwrap()
        .update_actors([back.waypoint].into_iter());
    let blocked = run
        .evaluate_position(&back, anchor, anchor, RECOVERY_RADIUS, sample())
        .unwrap();
    assert!(matches!(blocked, Some(LegOutcome::Replan { position: p, .. }) if p == position));
    run.navigator
        .as_mut()
        .unwrap()
        .update_actors(std::iter::empty());
    assert!(run
        .evaluate_position(&back, anchor, anchor, 8, sample())
        .unwrap()
        .is_none());

    let farther = ActorSummary {
        position: leg.waypoint,
        ..anchor
    };
    let partial = run
        .evaluate_position(&leg, farther, farther, RECOVERY_RADIUS, sample())
        .unwrap();
    assert!(matches!(
        partial,
        Some(LegOutcome::Replan { position: p, reason: ReplanReason::TurnClearance, .. })
            if p == position
    ));
}

#[test]
fn kasman_and_another_floor() {
    let mut run = flat_navigation();
    let nav = run.navigator.as_mut().unwrap();
    assert!(nav.dialog_position([512, 512, 0], [453, 515, 0]).unwrap());
    assert!(!nav.dialog_position([512, 512, 0], [453, 515, 80]).unwrap());
    for (kind, attackable, selected) in [(1, false, 2), (2, true, 2), (2, false, 0)] {
        let mut candidate = Candidate {
            actor: ActorSummary {
                id: 2,
                kind,
                position: [453, 515, 0],
                attackable,
                dead: false,
            },
            preview: None,
        };
        let mut stream = std::io::Cursor::new(Vec::new());
        assert!(!run
            .probe_before_walk(
                &mut stream,
                [512, 512, 0],
                &mut candidate,
                selected,
                &mut |_| Ok(())
            )
            .unwrap());
        assert!(stream.into_inner().is_empty());
    }
}

#[test]
fn counter_search_finds_a_free_position_and_rechecks_after_actor_moves() {
    let mut run = flat_navigation();
    let nav = run.navigator.as_mut().unwrap();
    let start = [520, 520, 0];
    let npc = [840, 520, 0];
    let mut stands = Vec::new();
    for _ in 0..3 {
        nav.update_actors(stands.iter().copied());
        let Route::Found(path) = nav.dialog_approach(start, npc, false).unwrap() else {
            panic!()
        };
        let mut here = start;
        for point in path {
            assert!(nav.can_walk(here, point).unwrap());
            here = point;
        }
        assert!(nav.can_request_dialog(here, npc).unwrap());
        assert!(!stands.contains(&here));
        stands.push(here);
    }
}

#[test]
fn maze_avoids_failed_headings_and_preserves_a_single_exit() {
    let mut run = flat_navigation();
    let nav = run.navigator.as_mut().unwrap();
    let start = [520, 520, 0];
    let mut tried = vec![[520, 620, 0], [520, 420, 0]];
    for _ in 0..2 {
        let (point, _) = nav.escape_step(start, &tried).unwrap().unwrap();
        assert!(nav.can_walk(start, point).unwrap());
        assert!(tried
            .iter()
            .all(|&p| !crate::navigation::same_heading(start, p, point)));
        tried.push(point);
    }
    assert!(nav.escape_step(start, &tried).unwrap().is_none());
    for point in [[504, 520, 0], [520, 504, 0], [520, 536, 0]] {
        nav.block_exit(start, point).unwrap();
    }
    for _ in 0..3 {
        nav.observe_blockage(start, [536, 520, 0]).unwrap();
    }
    let (point, _) = nav.escape_step(start, &[]).unwrap().unwrap();
    assert!(point[0] > 520);
}

#[test]
fn missing_reports_must_not_turn_into_permission_to_retry() {
    let run = flat_navigation();
    let waypoint = [600, 520, 0];
    let leg = RouteLeg {
        origin: [520, 520, 0],
        waypoint,
        next: None,
        source: WalkMode::Route,
    };
    let actor = ActorSummary {
        id: 0,
        kind: 0,
        position: waypoint,
        attackable: false,
        dead: false,
    };
    let Err(error) = run.expired_leg(&leg, actor, None, Some(leg.origin)) else {
        panic!()
    };
    assert!(matches!(NavFailure::from(error), NavFailure::Fatal(_)));
}

#[test]
fn compare_tail_repair_with_repeated_search() {
    let mut run = flat_navigation();
    let nav = run.navigator.as_mut().unwrap();
    let start = [520, 520, 0];
    let remaining = [[680, 520, 0], [840, 520, 0], [1000, 520, 0], [1800, 520, 0]];
    let mut times = [Duration::ZERO; 2];
    for i in 0..12 {
        nav.update_actors(std::iter::once([680, 512 + i * 2, 0]));
        let now = Instant::now();
        let path = nav.repair_tail(start, &remaining).unwrap().unwrap();
        times[0] += now.elapsed();
        assert_eq!(path.last(), remaining.last());
        let now = Instant::now();
        assert!(matches!(
            nav.route(start, remaining[3], 0).unwrap(),
            Route::Found(_)
        ));
        times[1] += now.elapsed();
    }
    eprintln!(
        "navigation_replay updates=12 repair_us={} full_us={}",
        times[0].as_micros(),
        times[1].as_micros()
    );
}
