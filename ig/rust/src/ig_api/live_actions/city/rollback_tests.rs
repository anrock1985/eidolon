use super::super::super::{CorrectionHistory, LegOutcome, ReplanReason, RouteLeg};
use super::super::tests::{hall_movement, hall_snapshot, movement_frames, Snapshots};
use super::*;
use crate::ig_api::protocol::write_frame;
use std::io::Cursor;

const ORIGIN: Position = [600, 600, 0];
const TARGET: ActorSummary = ActorSummary {
    id: 2,
    kind: 2,
    position: [680, 600, 0],
    dead: false,
    attackable: false,
};

fn session(target: ActorSummary) -> ActionRun {
    let mut run = super::super::super::tests::flat_navigation();
    let mut survey = Survey::new(
        CityBounds {
            center: [520, 520],
            radius: 800,
        },
        vec![],
    );
    survey.visited.insert(3);
    survey.interrupted = Some(target);
    run.city = Some(survey);
    run.route_position = Some(ORIGIN);
    run.client_tick = Some(100);
    run
}

fn snapshot(replies: &mut Vec<u8>, seq: u32, position: Position) {
    write_frame(replies, 0x53, seq, &hall_snapshot(position, seq)).unwrap();
}

fn client_report(replies: &mut Vec<u8>, tick: u64, point: Position) {
    let mut event = 1u32.to_le_bytes().to_vec();
    event.extend(6u32.to_le_bytes());
    event.extend(10u16.to_le_bytes());
    event.extend(1u32.to_le_bytes());
    event.extend(1u32.to_le_bytes());
    event.extend(tick.to_le_bytes());
    for coordinate in point.into_iter().chain([0]) {
        event.extend(coordinate.to_le_bytes());
    }
    write_frame(replies, 0x40, 0, &event).unwrap();
}

#[test]
#[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
fn gludin_083_keeps_escaping_after_a_short_client_step() {
    let mut run = session(TARGET);
    let trap = [-84808, 151953, -3129];
    let west = [-84840, 151953, -3129];
    let actual = [-84833, 151958, -3129];
    let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    nav.city_sectors([-84808, 151944, -3128], GLUDIN).unwrap();
    nav.failed_transition(trap, [-84712, 152040, -3272])
        .unwrap();
    run.navigator = Some(nav);
    run.city = Some(Survey::new(GLUDIN, vec![]));
    run.route_position = Some(trap);
    run.steering.trail.sample(80, [-84808, 151944, -3128]);
    run.steering.trail.sample(100, trap);
    let goal = ReturnGoal {
        trap,
        origin: trap,
        steps: 5,
    };
    run.city.as_mut().unwrap().rollback.require_exit(goal);
    run.snapshot_position = trap;
    let mut replies = Vec::new();
    hall_movement(&mut replies, 6, trap, west, 1000, &[(1400, actual)]);
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let mut events = Vec::new();
    let mut log = |line: &str| {
        events.push(line.to_owned());
        Ok(())
    };
    leave_trap(&mut run, &mut stream, &mut log).unwrap();
    assert_eq!(run.route_position, Some(actual));
    assert!(run.city.as_ref().unwrap().rollback.pending.is_some());
    let mut here = actual;
    for seq in (8..20).step_by(2) {
        let mut replies = Vec::new();
        if goal.clearance_xy(here) < 128 {
            let mut tried = run.city.as_ref().unwrap().rollback.exits.clone();
            tried.retain(|&p| distance_squared(here, p) > 12 * 12);
            tried.push(trap);
            let nav = run.navigator.as_mut().unwrap();
            let point = nav
                .escape_step(here, &tried)
                .unwrap()
                .map(|p| p.0)
                .or_else(|| nav.recheck_exit(here, &tried).unwrap())
                .unwrap();
            let tick = u64::from(seq) * 1000;
            hall_movement(&mut replies, seq, here, point, tick, &[(tick + 900, point)]);
        }
        let mut stream = Snapshots(Cursor::new(replies), Vec::new());
        leave_trap(&mut run, &mut stream, &mut log).unwrap();
        here = run.route_position.unwrap();
        if run.city.as_ref().unwrap().rollback.pending.is_none() {
            break;
        }
    }
    assert!(goal.clearance_xy(here) >= 128, "{events:?}");
    assert!(events
        .iter()
        .any(|e| e.contains("event=recovery_client_exit")));
    assert!(events.last().unwrap().contains("recovery_completed"));
}

#[test]
#[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
fn guild_and_cliff_of_0_2_78_replan_the_sector_from_the_client_on_gludin_map() {
    let cases = [
        (
            [-84710, 150270, -3129],
            [-84680, 150232, -3200],
            [-84712, 150264, -3128],
            [-82584, 152984, -3360],
            vec![(1187, [-84710, 150270, -3129])],
        ),
        (
            [-81189, 149004, -3096],
            [-81080, 149032, -3032],
            [-81128, 149016, -3088],
            [-78888, 149288, -3016],
            vec![
                (1140, [-81150, 149014, -3087]),
                (1265, [-81134, 149015, -3087]),
            ],
        ),
    ];
    for (origin, waypoint, end, goal, reports) in cases {
        let actual = reports.last().unwrap().1;
        let mut run = session(TARGET);
        run.city = Some(Survey::new(GLUDIN, vec![]));
        run.navigator = Some(Navigator::new(
            std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap(),
        ));
        run.route_position = Some(origin);
        run.snapshot_position = origin;
        let mut replies = Vec::new();
        movement_frames(&mut replies, 6, origin, waypoint, 1000, &reports, Some(end));
        for seq in 8..=64 {
            snapshot(&mut replies, seq, actual);
        }
        let mut stream = Snapshots(Cursor::new(replies), Vec::new());
        let mut events = Vec::new();
        let outcome = run.walk_leg(
            &mut stream,
            &RouteLeg {
                origin,
                waypoint,
                next: Some(goal),
                source: WalkMode::Route,
            },
            ActorSummary {
                id: 0,
                kind: 0,
                position: goal,
                ..TARGET
            },
            SECTOR_RADIUS,
            Some(&mut CorrectionHistory::default()),
            &mut |event| {
                events.push(event.to_owned());
                Ok(())
            },
        );
        assert!(
            matches!(outcome, Ok(LegOutcome::Replan {
                position, reason: ReplanReason::HeightCorrection, ..
            }) if position == actual),
            "{:?} {events:?}",
            outcome.err()
        );
        assert_eq!(run.route_position, Some(actual));
        assert!(events.iter().any(|e| e.contains("route_endpoint_replan")));
    }
}

#[test]
fn warehouse_of_0_2_78_escapes_in_another_direction_after_one_report() {
    let mut run = session(TARGET);
    let waypoint = [647, 624, 0];
    let actual = [585, 597, 0];
    let failed = [514, 629, 6];
    let mut nav = super::super::super::tests::flat_navigation()
        .navigator
        .unwrap();
    nav.observe_blockage(actual, waypoint).unwrap();
    nav.block_exit(actual, waypoint).unwrap();
    let (escape, _) = nav
        .escape_step(actual, &[failed, waypoint])
        .unwrap()
        .unwrap();
    assert!(!crate::navigation::same_heading(actual, waypoint, escape));

    let mut replies = Vec::new();
    snapshot(&mut replies, 6, ORIGIN);
    movement_frames(
        &mut replies,
        7,
        ORIGIN,
        waypoint,
        1000,
        &[(1390, actual)],
        Some([578, 597, 6]),
    );
    // Три опроса до конца окна и обновление мира перед другим манёвром.
    for seq in 9..=12 {
        snapshot(&mut replies, seq, actual);
    }
    hall_movement(&mut replies, 13, actual, escape, 2000, &[(2800, escape)]);
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let mut events = Vec::new();
    let outcome = run.recover(
        &mut stream,
        ORIGIN,
        Some(waypoint),
        Some(failed),
        &mut |event| {
            events.push(event.to_owned());
            Ok(())
        },
    );
    assert_eq!(outcome, Ok(escape), "{events:?}");
    assert_eq!(run.route_position, Some(escape));
    assert_eq!(stream.1.len(), 2);
    assert!(events.iter().any(|e| e.contains("route_endpoint_replan")));
    assert!(events
        .iter()
        .any(|e| e.contains("recovery_blocked reason=NoProgress")));
}

#[test]
fn retreat_of_0_2_78_defers_even_the_closest_actor_for_one_choice() {
    let mut run = session(TARGET);
    run.city.as_mut().unwrap().attempts.insert(TARGET.id, 1);
    let deadline = run.city.as_ref().unwrap().deadline;
    let safe = [200, 200, 0];
    let corner = [600, 200, 0];
    for point in [safe, corner, ORIGIN] {
        run.steering
            .trail
            .observe(
                run.navigator.as_mut().unwrap(),
                point,
                true,
                point != safe,
                &mut |_| Ok(()),
            )
            .unwrap();
    }
    let mut replies = Vec::new();
    snapshot(&mut replies, 6, ORIGIN);
    for (seq, from, to, tick) in [(7, ORIGIN, corner, 1000), (10, corner, safe, 4000)] {
        snapshot(&mut replies, seq, from);
        hall_movement(&mut replies, seq + 1, from, to, tick, &[(tick + 2500, to)]);
    }
    snapshot(&mut replies, 13, safe);
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let mut events = Vec::new();
    let mut failure = NavFailure::Exhausted("ERR-IG-035: нет пути".into());
    assert!(recover(
        &mut run,
        &mut stream,
        TARGET,
        "walk",
        &mut failure,
        &mut |event| {
            events.push(event.to_owned());
            Ok(())
        }
    )
    .unwrap());
    assert!(events[0].contains("city_attempt_failed") && events[0].contains("ERR-IG-035"));
    assert!(events
        .iter()
        .any(|e| e.contains("route_backtrack_started") && e.contains("requested_steps=5")));
    assert!(events
        .iter()
        .any(|e| e.contains("route_backtrack_completed")
            && e.contains("partial=true reached_steps=2")));
    assert_eq!(run.steering.recovery.next_return_depth(1), 10);
    let completed = events.last().unwrap();
    assert!(completed.contains("city_rollback_completed") && completed.contains("next=survey"));
    assert_eq!(stream.1.len(), 2);
    assert_eq!(run.route_position, Some(safe));
    let mut world = run.snapshot(&mut stream, &mut Evidence::Idle).unwrap();
    let other = ActorSummary {
        id: 4,
        position: [1080, 520, 0],
        ..TARGET
    };
    world.actors = vec![TARGET, other];
    let survey = run.city.as_mut().unwrap();
    assert_eq!(survey.deadline, deadline);
    assert_eq!(survey.visited, HashSet::from([3]));
    assert!(survey.interrupted.is_none());
    let chosen = survey
        .next(&world, safe, run.navigator.as_mut().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(chosen.id, other.id);
    survey.visited.insert(other.id);
    let next = survey
        .next(&world, safe, run.navigator.as_mut().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(next.id, TARGET.id);
}

#[test]
fn after_retreat_a_district_is_an_alternative_but_a_lone_actor_stays_available() {
    let mut run = session(TARGET);
    let mut replies = Vec::new();
    snapshot(&mut replies, 6, ORIGIN);
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let mut world = run.snapshot(&mut stream, &mut Evidence::Idle).unwrap();
    world.actors = vec![TARGET];
    let survey = run.city.as_mut().unwrap();
    let nav = run.navigator.as_mut().unwrap();
    let district = [880, 880, 0];
    survey.sectors.push(district);
    survey.rollback.defer_actor_once = Some(TARGET.id);
    let next = survey.next(&world, ORIGIN, nav).unwrap().unwrap();
    assert_eq!(next.id, 0);
    assert_eq!(next.position, district);
    assert!(survey.rollback.defer_actor_once.is_none());
    survey.rollback.defer_actor_once = Some(TARGET.id);
    assert_eq!(
        survey.next(&world, ORIGIN, nav).unwrap().unwrap().id,
        TARGET.id
    );
}

#[test]
fn delayed_client_report_allows_district_replan_and_excludes_failed_site() {
    let primary = ActorSummary {
        id: 0,
        kind: 0,
        ..TARGET
    };
    let failed = ActorSummary {
        position: [760, 600, 0],
        ..primary
    };
    let mut run = session(primary);
    let mut replies = Vec::new();
    client_report(&mut replies, 100, ORIGIN);
    snapshot(&mut replies, 6, [680, 580, 0]);
    client_report(&mut replies, 101, [610, 610, 0]);
    snapshot(&mut replies, 7, ORIGIN);
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let mut error = NavFailure::from(LEG_EXPIRED);
    assert!(recover(
        &mut run,
        &mut stream,
        failed,
        "walk",
        &mut error,
        &mut |_| Ok(())
    )
    .unwrap());
    assert_eq!(run.route_position, Some([610, 610, 0]));
    assert!(stream.1.is_empty());
    let survey = run.city.unwrap();
    assert_eq!(survey.sectors, vec![primary.position]);
    assert_eq!(
        survey.districts.tried(primary.position),
        Some([failed.position].as_slice())
    );
}

#[test]
fn interrupted_return_requires_a_new_report_before_resuming_survey() {
    let mut run = session(TARGET);
    let mut replies = Vec::new();
    let here = [610, 610, 0];
    client_report(&mut replies, 101, here);
    snapshot(&mut replies, 6, ORIGIN);
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let mut error = NavFailure::from(super::super::super::recovery::TRAIL_INTERRUPTED);
    let mut events = Vec::new();
    assert!(recover(
        &mut run,
        &mut stream,
        TARGET,
        "walk",
        &mut error,
        &mut |event| {
            events.push(event.to_owned());
            Ok(())
        }
    )
    .unwrap());
    assert!(events[0].contains("история возврата прервана"));
    assert!(events.iter().any(|e| e.contains("city_position_restored")));
    assert_eq!(run.route_position, Some(here));
    assert!(stream.1.is_empty());
}

#[test]
#[ignore = "Нужна геодата Gludin"]
fn gludin_084_replay_threshold_and_trail() {
    for (command, origin, waypoint, end, tick, reports) in [
        (
            1784,
            [-80803, 150737, -3041],
            [-80803, 150705, -3032],
            [-80808, 150712, -3040],
            418637468,
            [
                (418637687, [-80795, 150770, -3035]),
                (418638140, [-80806, 150718, -3044]),
            ],
        ),
        (
            1820,
            [-80803, 150738, -3041],
            [-80803, 150706, -3032],
            [-80808, 150712, -3040],
            428814406,
            [
                (428814437, [-80806, 150753, -3035]),
                (428814968, [-80806, 150717, -3044]),
            ],
        ),
        (
            5419,
            [-83441, 148103, -3133],
            [-83680, 148108, -3148],
            [-83672, 148104, -3168],
            422717546,
            [
                (422718656, [-83587, 148103, -3135]),
                (422719062, [-83665, 148103, -3145]),
            ],
        ),
    ] {
        let mut run = session(TARGET);
        run.city = Some(Survey::new(GLUDIN, vec![]));
        let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
        let actual = reports[1].1;
        let supported =
            nav.has_start_layer(actual).unwrap() && nav.can_walk(actual, waypoint).unwrap();
        run.navigator = Some(nav);
        run.route_position = Some(origin);
        run.snapshot_position = origin;
        let mut replies = Vec::new();
        // Нумерацию команды приводим к тестовой сессии поколения 1.
        movement_frames(&mut replies, 6, origin, waypoint, tick, &reports, Some(end));
        let mut stream = Snapshots(Cursor::new(replies), Vec::new());
        let mut events = Vec::new();
        let mut log = |line: &str| {
            events.push(line.to_owned());
            Ok(())
        };
        let result = if command == 5419 {
            run.steering.returning = true;
            run.walk_back(
                &mut stream,
                origin,
                waypoint,
                super::super::super::RECOVERY_RADIUS,
                &mut log,
            )
        } else {
            run.probe_floor(&mut stream, origin, waypoint, &mut log)
        };
        println!("command={command} supported={supported} result={result:?}");
        assert!(supported, "{command}");
        assert_eq!(result, Ok(actual), "{command} {events:?}");
        assert_eq!(run.route_position, Some(actual));
        assert_eq!(stream.1.len(), 1);
    }
}

#[test]
#[ignore = "Нужна геодата Gludin"]
fn gludin_085_floor_probe_after_passing_server_destination() {
    // №1, команда 1946. После этой позиции новых отчётов не было.
    let origin = [-80796, 150915, -3035];
    let waypoint = [-80796, 150947, -3032];
    let end = [-80792, 150952, -3040];
    let actual = [-80786, 150956, -3044];
    let mut run = session(TARGET);
    run.city = Some(Survey::new(GLUDIN, vec![]));
    run.navigator = Some(Navigator::new(
        std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap(),
    ));
    run.route_position = Some(origin);
    run.snapshot_position = origin;
    run.client_tick = Some(440650593);
    let mut replies = Vec::new();
    movement_frames(
        &mut replies,
        6,
        origin,
        waypoint,
        440650734,
        &[(440651062, actual)],
        Some(end),
    );
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let mut events = Vec::new();
    let result = run.probe_floor(&mut stream, origin, waypoint, &mut |line| {
        events.push(line.to_owned());
        Ok(())
    });
    assert_eq!(result, Ok(actual));
    assert_eq!(run.route_position, Some(actual));
    assert_eq!(stream.1.len(), 1);
    assert!(events.iter().any(|e| e.contains("geo_recovery_confirmed")));
    assert!(!events.iter().any(|e| e.contains("city_position_wait")));
}

#[test]
#[ignore = "Нужна геодата Gludin"]
fn gludin_084_short_exit_does_not_block_the_next_step() {
    let origin = [-84810, 151950, -3129];
    let trap = [-84808, 151953, -3129];
    let point = [-84810, 151982, -3129];
    let actual = [-84808, 151969, -3129];
    let mut run = session(TARGET);
    run.city = Some(Survey::new(GLUDIN, vec![]));
    let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    // Синтетическое препятствие оставляет направление из записи №9.
    // Сравниваем два старта при одной и той же геометрии.
    nav.update_actors([[-84842, 151950, -3129]].into_iter());
    for hints in [&[][..], &[point][..]] {
        let candidate = nav.client_exit(origin, &[], hints).unwrap().unwrap();
        assert!(nav.client_exit_valid(origin, candidate).unwrap());
    }
    run.navigator = Some(nav);
    run.route_position = Some(origin);
    run.snapshot_position = origin;
    run.steering.trail.sample(80, trap);
    run.steering.trail.sample(100, origin);
    run.steering.trail.hints.push(point);
    let goal = ReturnGoal {
        trap,
        origin,
        steps: 5,
    };
    run.city.as_mut().unwrap().rollback.require_exit(goal);
    let mut replies = Vec::new();
    movement_frames(
        &mut replies,
        6,
        origin,
        point,
        1000,
        &[(1500, actual)],
        Some([-84808, 151976, -3128]),
    );
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let mut events = Vec::new();
    let result = leave_trap(&mut run, &mut stream, &mut |event| {
        events.push(event.to_owned());
        Ok(())
    });
    assert_eq!(result, Ok(()), "{events:?}");
    let state = &run.city.as_ref().unwrap().rollback;
    assert!(state.pending.is_some());
    assert_eq!(goal.clearance_xy(actual), 16);
    assert_eq!(state.exits, vec![actual], "{events:?}");
}

#[test]
fn calibrated_turn_uses_reported_start_for_the_next_leg() {
    let mut run = session(TARGET);
    run.snapshot_position = ORIGIN;
    let pivot = [805, 598, 0];
    let center = [808, 600, 0];
    let actual = [803, 606, 0];
    let next = [744, 904, 0];
    for _ in 0..4 {
        run.steering.calibration.observe(pivot, center);
    }
    let leg = RouteLeg {
        origin: ORIGIN,
        waypoint: pivot,
        next: Some(next),
        source: WalkMode::Route,
    };
    let mut replies = Vec::new();
    movement_frames(
        &mut replies,
        6,
        ORIGIN,
        center,
        1000,
        &[(2400, actual)],
        Some(center),
    );
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let mut events = Vec::new();
    let result = run.walk_leg(
        &mut stream,
        &leg,
        ActorSummary {
            id: 0,
            kind: 0,
            position: next,
            ..TARGET
        },
        SECTOR_RADIUS,
        Some(&mut CorrectionHistory::default()),
        &mut |line| {
            events.push(line.to_owned());
            Ok(())
        },
    );
    assert!(
        matches!(result, Ok(LegOutcome::Turn(point)) if point == actual),
        "{events:?}"
    );
    assert_eq!(run.route_position, Some(actual));
    assert_eq!(stream.1.len(), 1);
    assert!(events
        .iter()
        .any(|e| e.contains("route_leg_requested") && e.contains("waypoint=[808, 600, 0]")));
    assert!(events.iter().any(|e| e.contains("regional_turn=true")));
}

#[test]
fn gludin_084_manual_control_interrupts_wait_before_polling() {
    let mut run = session(TARGET);
    run.steering
        .manual
        .observe(101, ORIGIN, TARGET.position, Instant::now());
    let mut stream = Snapshots(Cursor::new(Vec::new()), Vec::new());
    let error = await_position(&mut run, &mut stream, &mut |_| Ok(())).unwrap_err();
    assert_eq!(error, super::super::super::manual::PAUSED);
    assert!(stream.1.is_empty());
}

#[test]
fn gludin_084_position_wait_rejects_another_generation() {
    let mut run = session(TARGET);
    run.generation = 2;
    let mut replies = Vec::new();
    client_report(&mut replies, 101, ORIGIN);
    snapshot(&mut replies, 6, ORIGIN);
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let error = await_position(&mut run, &mut stream, &mut |_| Ok(())).unwrap_err();
    assert!(error.starts_with("ERR-IG-022"));
    assert_eq!(run.client_tick, Some(100));
    assert!(stream.1.is_empty());
}

#[test]
fn gludin_084_only_resumes_before_the_fixed_deadline() {
    for delay in [1830, 9999, 10000, 10001] {
        let mut run = session(TARGET);
        let mut replies = Vec::new();
        client_report(&mut replies, 101, ORIGIN);
        snapshot(&mut replies, 6, ORIGIN);
        let mut stream = Snapshots(Cursor::new(replies), Vec::new());
        let start = Instant::now();
        let mut times = [start, start].into_iter();
        let mut events = Vec::new();
        let result = wait_for_position(
            &mut run,
            &mut stream,
            &mut |event| {
                events.push(event.to_owned());
                Ok(())
            },
            || times.next().unwrap_or(start + Duration::from_millis(delay)),
        );
        if delay < 10000 {
            assert_eq!(result, Ok(ORIGIN));
            assert!(events.last().unwrap().contains("city_position_resumed"));
        } else {
            assert!(result.unwrap_err().starts_with("ERR-IG-025"));
            assert!(events.last().unwrap().contains("city_position_timeout"));
        }
        assert!(stream.1.is_empty());
    }
}

#[test]
#[ignore = "Нужна геодата Gludin"]
fn gludin_088_micro_steps_need_a_client_position_on_the_same_layer() {
    let mut run = session(TARGET);
    run.navigator = Some(Navigator::new(
        std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap(),
    ));
    for (here, waypoint) in [
        ([-85607, 150097, -3070], [-85608, 150104, -3056]),
        ([-83589, 148178, -3146], [-83592, 148184, -3136]),
    ] {
        run.route_position = Some(here);
        assert!(
            run.redundant_sector_step(here, waypoint).unwrap(),
            "{here:?}"
        );
        run.route_position = None;
        assert!(!run.redundant_sector_step(here, waypoint).unwrap());
    }
}

#[test]
#[ignore = "Нужна геодата Gludin"]
fn gludin_088_dialog_from_logged_origins() {
    let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    use crate::doors::{Doors, State};
    let root = crate::run_log::create_run_directory(&std::env::temp_dir(), "gludin-088").unwrap();
    let mut record = |_: &str| Ok(());
    nav.bind_doors(Doors::load(&root, &root, 1, 2, &mut record).unwrap());
    std::fs::remove_dir_all(&root).unwrap();
    nav.city_sectors([-85608, 150104, -3088], GLUDIN).unwrap();
    for (door, from, npc) in [
        (17220012, [-79854, 150058, -3044], [-79357, 150232, -3037]),
        (17220009, [-83890, 151797, -3129], [-84596, 152253, -3125]),
        (17220005, [-84998, 152833, -3171], [-84276, 153321, -3161]),
        (17220013, [-78980, 152573, -3170], [-79587, 151436, -3041]),
    ] {
        // Наблюдавшиеся и ещё удерживаемые закрытые двери в попытке №2.
        let closed_ids = match door {
            17220012 => 5..=14,
            17220009 => 1..=14,
            17220005 => 1..=10,
            17220013 => 3..=14,
            _ => unreachable!(),
        };
        let closed_doors = closed_ids
            .filter(|&i| door != 17220013 || !matches!(i, 9 | 10))
            .map(|i| (17220000 + i, State::Closed));
        nav.apply_door_updates(closed_doors, &mut record).unwrap();
        assert_eq!(nav.city_route_failure(npc).unwrap(), "outside_return_area");
        let closed = nav
            .route_with_passages(from, npc, VISIT_RADIUS, &mut record)
            .unwrap();
        assert_eq!(closed, Route::Unreachable, "{door}");
        assert_eq!(nav.blocking_door_id(), Some(door));
        nav.apply_door_updates((1..=14).map(|i| (17220000 + i, State::Open)), &mut record)
            .unwrap();
        assert!(matches!(
            nav.dialog_approach(from, npc, false).unwrap(),
            Route::Found(_)
        ));
        let (_, stand) = nav.dialog_goal().unwrap();
        assert!(nav.dialog_position(stand, npc).unwrap());
        assert_ne!(stand, npc);
    }
}

#[test]
#[ignore = "Нужна геодата Gludin"]
fn gludin_088_stalled_second_exit_keeps_the_side_open() {
    let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    let here = [-84808, 151969, -3129];
    let failed = [-84808, 152001, -3129];
    nav.avoid_obstruction([-84813, 151923, -3129], false);
    let west = [-84840, 151969, -3129];
    assert!(!nav.actors_clear(here, west));
    assert_eq!(nav.client_exit(here, &[failed], &[]).unwrap(), Some(west));
    assert!(!nav.actors_clear(here, west));
    nav.update_actors([west].into_iter());
    assert!(!nav.client_exit_valid(here, west).unwrap());
    nav.update_actors(std::iter::empty());
    let mut run = session(TARGET);
    run.navigator = Some(nav);
    run.city = Some(Survey::new(GLUDIN, vec![]));
    let state = &mut run.city.as_mut().unwrap().rollback;
    state.require_exit(ReturnGoal {
        trap: [-84808, 151953, -3129],
        origin: [-84833, 151958, -3129],
        steps: 5,
    });
    state.exits.extend([here, failed]);
    run.route_position = Some(here);
    run.snapshot_position = here;
    run.client_tick = Some(514915671);
    run.steering.trail.sample(514915328, here);
    run.steering.trail.sample(514915671, here);
    // В журнале на этой позиции наступил отказ. Ответ на новый шаг синтетический.
    let mut replies = Vec::new();
    hall_movement(&mut replies, 6, here, west, 514916000, &[(514916400, west)]);
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    leave_trap(&mut run, &mut stream, &mut |_| Ok(())).unwrap();
    assert_eq!(run.route_position, Some(west));
    assert!(run.city.unwrap().rollback.pending.is_some());
}

#[test]
#[ignore = "Нужна геодата Gludin"]
fn gludin_088_exit_checks_clearance_from_both_anchors() {
    let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    for (here, trap, origin, steps) in [
        (
            [-84810, 151950, -3129],
            [-84808, 151953, -3129],
            [-84833, 151958, -3129],
            5,
        ),
        (
            [-84810, 151949, -3129],
            [-84808, 151953, -3129],
            [-84833, 151958, -3129],
            5,
        ),
        (
            [-84749, 152373, -3129],
            [-84808, 151976, -3129],
            [-84749, 152373, -3129],
            30,
        ),
    ] {
        let goal = ReturnGoal {
            trap,
            origin,
            steps,
        };
        let candidate = if steps == 5 {
            nav.client_exit(here, &[origin], &[]).unwrap()
        } else {
            wider_exit(&mut nav, here, goal, GLUDIN, &[]).unwrap()
        };
        let next = candidate.unwrap_or_else(|| panic!("Нет выхода из {here:?}"));
        assert!(goal.clearance_xy(next) > goal.clearance_xy(here));
        assert!(goal.clearance_xy(next) < goal.minimum_xy());
        if steps == 5 {
            let mut run = session(TARGET);
            run.city = Some(Survey::new(GLUDIN, vec![]));
            run.city.as_mut().unwrap().rollback.require_exit(goal);
            run.navigator = Some(Navigator::new(
                std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap(),
            ));
            run.route_position = Some(here);
            run.snapshot_position = here;
            run.steering.trail.sample(80, origin);
            run.steering.trail.sample(100, here);
            let mut replies = Vec::new();
            hall_movement(&mut replies, 6, here, next, 1000, &[(1600, next)]);
            let mut stream = Snapshots(Cursor::new(replies), Vec::new());
            leave_trap(&mut run, &mut stream, &mut |_| Ok(())).unwrap();
            assert_eq!(run.route_position, Some(next));
            assert!(run.city.unwrap().rollback.pending.is_some());
        }
    }
}

#[test]
#[ignore = "Нужна геодата Gludin"]
fn gludin_088_recovery_uses_the_reported_floor() {
    use super::super::super::{movement::Maneuver, MovementObservation, RECOVERY_RADIUS};

    let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    for (origin, waypoint, server, tick, reports) in [
        (
            [-84618, 148818, -3138],
            [-84720, 148598, -3165],
            [-84712, 148600, -3184],
            510058031,
            &[
                (510059328, [-84688, 148655, -3155]),
                (510059625, [-84709, 148605, -3164]),
            ][..],
        ),
        (
            [-84261, 148817, -3139],
            [-84231, 148721, -3150],
            [-84232, 148728, -3168],
            525814031,
            &[(525814843, [-84234, 148734, -3149])][..],
        ),
    ] {
        let actual = reports.last().unwrap().1;
        let leg = RouteLeg {
            origin,
            waypoint,
            next: None,
            source: WalkMode::Route,
        };
        let mut observation = MovementObservation::for_leg(1, 1, &leg);
        observation.destination = Some(server);
        observation.client.as_mut().unwrap().observed_tick = Some(10);
        observation.client.as_mut().unwrap().report = Some((11, actual));
        assert!(
            observation.recovery_endpoint(&mut nav, waypoint).unwrap(),
            "{actual:?}"
        );
        let mut run = session(TARGET);
        run.city = Some(Survey::new(GLUDIN, vec![]));
        run.navigator = Some(Navigator::new(
            std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap(),
        ));
        run.route_position = Some(origin);
        run.snapshot_position = origin;
        let mut replies = Vec::new();
        movement_frames(
            &mut replies,
            6,
            origin,
            waypoint,
            tick,
            reports,
            Some(server),
        );
        let mut stream = Snapshots(Cursor::new(replies), Vec::new());
        let result = run.maneuver(
            &mut stream,
            origin,
            waypoint,
            Maneuver::Local(RECOVERY_RADIUS),
            &mut |_| Ok(()),
        );
        assert!(matches!(result.unwrap(), LegOutcome::Arrived(point, ..) if point == actual));
        observation.client.as_mut().unwrap().report = Some((10, actual));
        assert!(!observation.recovery_endpoint(&mut nav, waypoint).unwrap());
        observation.client.as_mut().unwrap().report = Some((11, actual));
        observation.destination = Some([server[0], server[1], server[2] - 64]);
        assert!(!observation.recovery_endpoint(&mut nav, waypoint).unwrap());
    }
}

#[test]
fn gludin_088_extension_accounts_for_remaining_distance() {
    let leg = RouteLeg {
        origin: [-84989, 152773, -3168],
        waypoint: [-78408, 152712, -3168],
        next: None,
        source: WalkMode::Route,
    };
    let start = Instant::now();
    let mut progress = super::super::super::Progress::new(&leg, start);
    let now = start + Duration::from_secs(20);
    progress.observe([-81503, 152712, -3168], leg.waypoint, now);
    assert!(progress.advancing_on_long_leg(now));
    assert_eq!(progress.extension(), Duration::from_secs(21));
    assert!(!progress.advancing_on_long_leg(now + Duration::from_secs(2)));
}

#[test]
fn gludin_087_progress_requires_recent_motion_without_resync() {
    let leg = RouteLeg {
        origin: [-82013, 152817, -3178],
        waypoint: [-78552, 152712, -3160],
        next: None,
        source: WalkMode::Route,
    };
    let start = Instant::now();
    let now = start + Duration::from_millis(20567);
    let mut progress = super::super::super::Progress::new(&leg, start);
    assert!(!progress.advancing_on_long_leg(now));
    progress.observe([-79314, 152742, -3178], leg.waypoint, now);
    assert!(progress.advancing_on_long_leg(now));
    assert!(!progress.advancing_on_long_leg(now + Duration::from_secs(2)));
    progress.reset_speed(now);
    assert!(!progress.advancing_on_long_leg(now));
}

#[test]
fn gludin_087_world_revisions_do_not_restore_position() {
    let mut run = session(TARGET);
    let mut replies = Vec::new();
    for seq in 6..9 {
        snapshot(&mut replies, seq, [650, 520, 0]);
    }
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let start = Instant::now();
    let mut calls = 0;
    let mut events = Vec::new();
    let result = wait_for_position(
        &mut run,
        &mut stream,
        &mut |event| {
            events.push(event.to_owned());
            Ok(())
        },
        || {
            calls += 1;
            if calls > 6 {
                start + POSITION_WAIT
            } else {
                start
            }
        },
    );
    assert!(result.unwrap_err().starts_with("ERR-IG-025"));
    assert!(events.last().unwrap().contains("snapshots=3"));
    assert_eq!(run.client_tick, Some(100));
    assert!(stream.1.is_empty());
}

#[test]
fn stale_world_does_not_authorize_a_blind_retreat() {
    let mut run = session(TARGET);
    let mut replies = Vec::new();
    for seq in 6..6 + POSITION_POLLS as u32 {
        snapshot(&mut replies, seq, [650, 520, 0]);
    }
    let actual = [650, 520, 0];
    client_report(&mut replies, 101, actual);
    snapshot(&mut replies, 6 + POSITION_POLLS as u32, ORIGIN);
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let mut error = NavFailure::Fatal(TIMEOUT.into());
    let mut events = Vec::new();
    let result = recover(
        &mut run,
        &mut stream,
        TARGET,
        "walk",
        &mut error,
        &mut |event| {
            events.push(event.to_owned());
            Ok(())
        },
    );
    assert_eq!(result, Ok(true));
    assert!(events.iter().any(|e| e.contains("city_position_wait")));
    assert!(events.iter().any(|e| e.contains("city_position_resumed")));
    assert!(run.city.as_ref().unwrap().interrupted.is_none());
    assert_eq!(run.route_position, Some(actual));
    assert!(stream.1.is_empty());
}

#[test]
fn previous_actor_can_win_the_normal_selection_at_its_new_position() {
    let mut run = session(TARGET);
    let survey = run.city.as_mut().unwrap();
    survey.attempts.insert(TARGET.id, 1);
    survey.rollback.start_attempt(TARGET.id, TARGET.position);
    survey.sectors.push([880, 880, 0]);
    let mut replies = Vec::new();
    snapshot(&mut replies, 6, ORIGIN);
    snapshot(&mut replies, 7, ORIGIN);
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    assert!(recover(
        &mut run,
        &mut stream,
        TARGET,
        "walk",
        &mut NavFailure::TargetTimeout,
        &mut |_| Ok(())
    )
    .unwrap());
    let mut world = run.snapshot(&mut stream, &mut Evidence::Idle).unwrap();
    let survey = run.city.as_mut().unwrap();
    let moved = [710, 620, 0];
    world.actors = vec![ActorSummary {
        position: moved,
        ..TARGET
    }];
    let chosen = survey
        .next(&world, ORIGIN, run.navigator.as_mut().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(chosen.id, TARGET.id);
    assert_eq!(chosen.position, moved);
    assert_eq!(survey.rollback.start_attempt(chosen.id, moved), 2);
    assert_eq!(survey.sectors, vec![[880, 880, 0]]);
}

#[test]
fn cannot_start_recovery_without_recording_the_error_first() {
    let mut run = session(TARGET);
    let mut stream = Snapshots(Cursor::new(vec![]), vec![]);
    let result = recover(
        &mut run,
        &mut stream,
        TARGET,
        "walk",
        &mut NavFailure::TargetTimeout,
        &mut |_| Err("журнал недоступен".into()),
    );
    assert_eq!(result, Err("журнал недоступен".into()));
    assert_eq!(run.next_seq, 6);
    assert!(run.city.unwrap().rollback.goals.is_empty());
}

#[test]
fn temporary_zone_allows_only_the_confirmed_way_back_around_a_corner() {
    let mut run = session(TARGET);
    let safe = [504, 504, 0];
    let corner = [504, 600, 0];
    let trail = &mut run.steering.trail;
    let nav = run.navigator.as_mut().unwrap();
    for (command, origin, waypoint, sent, tick) in
        [(4, safe, corner, 100, 550), (5, corner, ORIGIN, 600, 1100)]
    {
        let leg = RouteLeg {
            origin,
            waypoint,
            next: None,
            source: WalkMode::Route,
        };
        let mut client = super::super::super::MovementObservation::for_leg(1, command, &leg)
            .client
            .unwrap();
        client.observed_tick = Some(sent);
        let prior = if command == 4 {
            client.report = Some((150, safe));
            trail.enqueue(client, None);
            client.report
        } else {
            None
        };
        client.report = Some((tick, waypoint));
        trail.enqueue(client, prior);
        trail.flush(nav, false, &mut |_| Ok(())).unwrap();
    }
    run.client_tick = Some(1100);
    nav.avoid_obstruction([552, 576, 0], true);
    assert!(!nav.can_walk(ORIGIN, safe).unwrap());
    assert!(!nav.can_walk(ORIGIN, corner).unwrap());
    assert!(!nav.can_walk(corner, safe).unwrap());

    let mut replies = Vec::new();
    for (seq, from, to, tick) in [(6, ORIGIN, corner, 1200), (9, corner, safe, 2000)] {
        snapshot(&mut replies, seq, from);
        hall_movement(&mut replies, seq + 1, from, to, tick, &[(tick + 500, to)]);
    }
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let mut events = Vec::new();
    let result = run.return_or_step(&mut stream, ORIGIN, &mut |event| {
        events.push(event.to_owned());
        Ok(())
    });
    assert_eq!(result, Ok(safe), "{events:?}");
    assert_eq!(stream.1.len(), 2);
    assert_eq!(
        events
            .iter()
            .filter(|e| e.contains("event=route_anchor ") && e.contains("traced=true"))
            .count(),
        2
    );
    assert!(!run
        .navigator
        .as_mut()
        .unwrap()
        .can_walk(safe, corner)
        .unwrap());
}

#[test]
fn five_turns_inside_the_same_trap_require_a_more_distant_mark() {
    let mut run = session(TARGET);
    let path = [
        ORIGIN,
        [664, 600, 0],
        [664, 664, 0],
        [600, 712, 0],
        [536, 664, 0],
        [536, 576, 0],
        [472, 600, 0],
        [472, 400, 0],
    ];
    for &point in path.iter().rev() {
        run.steering
            .trail
            .observe(
                run.navigator.as_mut().unwrap(),
                point,
                true,
                false,
                &mut |_| Ok(()),
            )
            .unwrap();
    }
    let mut replies = Vec::new();
    for (index, leg) in path.windows(2).take(6).enumerate() {
        let seq = 6 + index as u32 * 3;
        let tick = u64::from(seq) * 1000;
        snapshot(&mut replies, seq, leg[0]);
        hall_movement(
            &mut replies,
            seq + 1,
            leg[0],
            leg[1],
            tick,
            &[(tick + 500, leg[1])],
        );
    }
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let mut events = Vec::new();
    let result = run.return_or_step(&mut stream, ORIGIN, &mut |event| {
        events.push(event.to_owned());
        Ok(())
    });
    assert_eq!(result, Ok(path[6]), "{events:?}");
    assert_eq!(stream.1.len(), 6);
    assert!(events
        .iter()
        .any(|e| e.contains("partial=false reached_steps=6") && e.contains("clearance_xy=128")));
}

#[test]
fn short_trail_inside_the_problem_area_is_not_a_completed_return() {
    let mut run = session(TARGET);
    let near = [536, 600, 0];
    run.steering
        .trail
        .observe(
            run.navigator.as_mut().unwrap(),
            near,
            true,
            false,
            &mut |_| Ok(()),
        )
        .unwrap();
    let mut replies = Vec::new();
    snapshot(&mut replies, 6, ORIGIN);
    hall_movement(&mut replies, 7, ORIGIN, near, 1000, &[(1500, near)]);
    let nav = run.navigator.as_mut().unwrap();
    nav.avoid_obstruction(ORIGIN, true);
    let exit = nav.recheck_exit(near, &[]).unwrap().unwrap();
    nav.reset_obstacles();
    snapshot(&mut replies, 9, near);
    snapshot(&mut replies, 10, near);
    hall_movement(&mut replies, 11, near, exit, 2000, &[(2600, exit)]);
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let mut events = Vec::new();
    let result = run.return_or_step(&mut stream, ORIGIN, &mut |event| {
        events.push(event.to_owned());
        Ok(())
    });
    assert_eq!(result, Ok(exit), "{events:?}");
    assert_eq!(run.route_position, Some(exit));
    assert!(distance_squared(ORIGIN, exit) > distance_squared(ORIGIN, near));
    assert!(events
        .iter()
        .any(|e| e.contains("recovery_small_step_confirmed")));
    assert!(events
        .iter()
        .any(|e| e.contains("route_backtrack_shortfall")));
    assert!(!events
        .iter()
        .any(|e| e.contains("route_backtrack_completed")));
}

#[test]
fn short_move_after_rollback_keeps_the_original_clearance() {
    let mut run = session(TARGET);
    let trap = [-84808, 151953, -3129];
    let origin = [-84833, 151958, -3129];
    let actual = [-84839, 152017, -3129];
    let goal = ReturnGoal {
        trap,
        origin,
        steps: 5,
    };
    assert_eq!(goal.clearance_xy(actual), 59);
    assert!(goal.clearance_xy(actual) < goal.minimum_xy());
    let trail = &mut run.steering.trail;
    trail.hints.push(origin);
    trail.sample(100, trap);
    assert!(!trail.stable_height(trap));
    trail.sample(200, origin);
    assert!(trail.stable_height(origin));
    trail.disconnect();
    assert!(trail.hints.is_empty());
    assert!(!trail.stable_height(origin));
}

#[test]
fn repeated_returns_without_progress_share_depth_and_stop_growing_at_thirty() {
    let mut run = session(TARGET);
    let mut stream = Snapshots(Cursor::new(vec![]), vec![]);
    // Без отчёта и истории нельзя отправить ни одной команды.
    run.client_tick = None;
    for depth in [5, 10, 15, 20, 25, 30, 30] {
        assert_eq!(run.steering.recovery.next_return_depth(1), depth);
        assert_eq!(
            run.return_or_step(&mut stream, ORIGIN, &mut |_| Ok(())),
            Err(TRAPPED.into())
        );
    }
    let recovery = &mut run.steering.recovery;
    let goal = [1100, 600, 0];
    for position in [[800, 600, 0], [960, 600, 0]] {
        recovery.advance(position, goal, &mut |_| Ok(())).unwrap();
    }
    assert_eq!(recovery.next_return_depth(1), 5);
    assert!(stream.1.is_empty());
}

#[test]
fn exhausted_target_budget_still_requires_a_confirmed_exit() {
    let mut run = session(TARGET);
    for _ in 0..MAX_RETURNS {
        run.city
            .as_mut()
            .unwrap()
            .rollback
            .next_depth(TARGET)
            .unwrap();
    }
    let mut replies = Vec::new();
    snapshot(&mut replies, 6, ORIGIN);
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let mut error = NavFailure::Fatal(TRAPPED.into());
    let mut events = Vec::new();
    assert!(!recover(
        &mut run,
        &mut stream,
        TARGET,
        "walk",
        &mut error,
        &mut |event| {
            events.push(event.to_owned());
            Ok(())
        }
    )
    .unwrap());
    assert!(matches!(error, NavFailure::Exhausted(_)));
    assert_eq!(
        run.city.unwrap().rollback.pending.unwrap().minimum_xy(),
        448
    );
    assert!(events
        .last()
        .unwrap()
        .contains("reason=goal_limit next=escape"));
    assert!(stream.1.is_empty());
}

#[test]
fn moving_actor_does_not_reset_retry_budget_or_override_critical_errors() {
    let mut run = session(TARGET);
    let mut stream = Snapshots(Cursor::new(vec![]), vec![]);
    let mut error = NavFailure::Fatal(super::super::TELEPORTED.into());
    assert!(!recover(
        &mut run,
        &mut stream,
        TARGET,
        "walk",
        &mut error,
        &mut |_| Ok(())
    )
    .unwrap());
    assert_eq!(run.next_seq, 6);
    let mut rollback = run.city.unwrap().rollback;
    assert_eq!(rollback.start_attempt(TARGET.id, TARGET.position), 1);
    assert_eq!(rollback.next_depth(TARGET), Some(5));
    let moved = ActorSummary {
        position: ORIGIN,
        ..TARGET
    };
    assert_eq!(rollback.next_depth(moved), Some(10));
    assert_eq!(rollback.start_attempt(moved.id, moved.position), 2);
    assert_eq!(rollback.actor_attempts(TARGET.id), 2);
    assert_eq!(rollback.start_attempt(0, ORIGIN), 1);
    assert_eq!(rollback.start_attempt(0, TARGET.position), 1);
    for depth in [15, 20, 25, 30] {
        assert_eq!(rollback.next_depth(TARGET), Some(depth));
    }
    assert_eq!(rollback.next_depth(TARGET), None);
}

#[test]
#[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
fn poesia_0_2_79_leaves_room_for_the_last_client_step() {
    let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    let start = [-79421, 153355, -3160];
    let trader = [-79405, 153963, -3160];
    nav.city_sectors(start, GLUDIN).unwrap();
    for (from, retry) in [
        (start, false),
        ([-79400, 153809, -3161], false),
        ([-79402, 153810, -3161], true),
    ] {
        let crate::navigation::Route::Found(path) =
            nav.dialog_approach(from, trader, retry).unwrap()
        else {
            panic!("нет маршрута от {from:?}");
        };
        let stand = *path.last().unwrap();
        assert!(distance_squared(stand, trader) <= 120 * 120, "{stand:?}");
        assert!(nav.can_request_dialog(stand, trader).unwrap());
        let short = [stand[0], stand[1] - 8, -3161];
        assert!(nav.can_request_dialog(short, trader).unwrap());
    }
}

#[test]
#[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
fn cliff_0_2_79_checks_the_reverse_step_after_a_deflection() {
    let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    let here = [-81150, 149031, -3093];
    nav.city_sectors([-81128, 149016, -3089], GLUDIN).unwrap();
    nav.avoid_after_retreat([-81165, 148997, -3086]);
    nav.avoid_after_retreat([-81180, 149027, -3101]);
    assert_eq!(nav.small_exit(here, &[]).unwrap(), None);
    let exit = nav.recheck_exit(here, &[]).unwrap().unwrap();
    assert!(nav.can_walk(here, exit).unwrap());
    assert!(!nav.can_walk(exit, here).unwrap());
    assert!(nav.clear_to_target(exit, here).unwrap());

    let district = ActorSummary {
        id: 0,
        kind: 0,
        position: [-80664, 149256, -3032],
        ..TARGET
    };
    let mut run = session(district);
    run.city = Some(Survey::new(GLUDIN, vec![]));
    run.route_position = Some(here);
    run.snapshot_position = here;
    run.navigator = Some(nav);
    let mut replies = Vec::new();
    for seq in 6..=8 {
        snapshot(&mut replies, seq, here);
    }
    hall_movement(&mut replies, 9, here, exit, 1000, &[(1800, exit)]);
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let mut events = Vec::new();
    let result = recover(
        &mut run,
        &mut stream,
        district,
        "walk",
        &mut NavFailure::Fatal(TRAPPED.into()),
        &mut |event| {
            events.push(event.to_owned());
            Ok(())
        },
    );
    assert_eq!(result, Ok(true), "{events:?}");
    assert_eq!(stream.1.len(), 1);
    assert_eq!(run.route_position, Some(exit));
    assert!(events
        .iter()
        .any(|e| e.contains("recovery_small_step_confirmed")));
    assert!(events
        .last()
        .unwrap()
        .contains("strategy=retreat next=escape"));
    let pending = run.city.as_ref().unwrap().rollback.pending.unwrap();
    assert!(pending.clearance_xy(exit) < pending.minimum_xy());
    assert_eq!(run.city.unwrap().sectors, vec![district.position]);
}

#[test]
fn local_dead_end_with_valid_position_requires_escape_before_new_goal() {
    let mut run = session(TARGET);
    let nav = run.navigator.as_mut().unwrap();
    for point in [[536, 600, 0], [664, 600, 0], [600, 536, 0], [600, 664, 0]] {
        nav.avoid_obstruction(point, true);
    }
    let mut replies = Vec::new();
    for seq in 6..=8 {
        snapshot(&mut replies, seq, ORIGIN);
    }
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let mut events = Vec::new();
    let mut error = NavFailure::Fatal(TRAPPED.into());
    assert!(recover(
        &mut run,
        &mut stream,
        TARGET,
        "walk",
        &mut error,
        &mut |event| {
            events.push(event.to_owned());
            Ok(())
        }
    )
    .unwrap());
    assert!(events[0].contains(TRAPPED));
    assert!(events
        .iter()
        .any(|event| event.contains("reason=no_local_exit")));
    assert!(events
        .last()
        .unwrap()
        .contains("strategy=defer next=escape"));
    assert_eq!(
        run.city.as_ref().unwrap().rollback.pending.map(|g| g.trap),
        Some(ORIGIN)
    );
    assert!(stream.1.is_empty());
    let survey = run.city.unwrap();
    assert_eq!(survey.rollback.defer_actor_once, Some(TARGET.id));
    assert!(!survey.visited.contains(&TARGET.id));
}

#[test]
fn manual_override_releases_interrupted_target_and_keeps_confirmed_visits() {
    let mut run = session(TARGET);
    run.city.as_mut().unwrap().attempts.insert(TARGET.id, 1);
    let actual = [730, 600, 0];
    run.steering.manual.observe(
        101,
        ORIGIN,
        actual,
        Instant::now() - Duration::from_secs(31),
    );
    let mut replies = Vec::new();
    client_report(&mut replies, 102, actual);
    snapshot(&mut replies, 6, ORIGIN);
    let mut stream = Snapshots(Cursor::new(replies), Vec::new());
    let mut events = Vec::new();
    run.wait_for_player(&mut stream, &mut |event| {
        events.push(event.to_string());
        Ok(())
    })
    .unwrap();
    assert!(stream.1.is_empty());
    assert_eq!(run.route_position, Some(actual));
    assert!(!run.steering.manual.active());
    let survey = run.city.unwrap();
    assert!(survey.interrupted.is_none());
    assert_eq!(survey.attempts[&TARGET.id], 0);
    assert!(survey.visited.contains(&3));
    assert!(events.last().unwrap().contains("manual_override_finished"));
}
