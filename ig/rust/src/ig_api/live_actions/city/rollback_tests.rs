use super::super::tests::{hall_movement, hall_snapshot, Snapshots};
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
fn retreat_keeps_visits_and_lets_the_planner_choose_a_closer_actor() {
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
    let nearby = ActorSummary {
        id: 4,
        position: [200, 320, 0],
        ..TARGET
    };
    world.actors = vec![TARGET, nearby];
    let survey = run.city.as_mut().unwrap();
    assert_eq!(survey.deadline, deadline);
    assert_eq!(survey.visited, HashSet::from([3]));
    assert!(survey.interrupted.is_none());
    let chosen = survey
        .next(&world, safe, run.navigator.as_mut().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(chosen.id, nearby.id);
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
