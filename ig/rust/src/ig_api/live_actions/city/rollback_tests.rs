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
fn stale_world_does_not_authorize_a_blind_retreat() {
    let mut run = session(TARGET);
    let mut replies = Vec::new();
    for seq in 6..6 + POSITION_POLLS as u32 {
        snapshot(&mut replies, seq, [650, 520, 0]);
    }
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
    assert_eq!(result, Err(TIMEOUT.into()));
    assert!(events.last().unwrap().contains("no_fresh_position"));
    assert!(stream.1.is_empty());
    assert_eq!(run.city.unwrap().interrupted.unwrap().id, TARGET.id);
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
    assert_eq!(rollback.next_depth(TARGET), Some(2));
    let moved = ActorSummary {
        position: ORIGIN,
        ..TARGET
    };
    assert_eq!(rollback.next_depth(moved), Some(4));
    assert_eq!(rollback.start_attempt(moved.id, moved.position), 2);
    assert_eq!(rollback.actor_attempts(TARGET.id), 2);
    assert_eq!(rollback.start_attempt(0, ORIGIN), 1);
    assert_eq!(rollback.start_attempt(0, TARGET.position), 1);
    assert_eq!(rollback.next_depth(TARGET), None);
}
