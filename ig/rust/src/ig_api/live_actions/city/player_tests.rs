use super::super::tests::{hall_movement, hall_snapshot, Snapshots};
use super::super::GLUDIN;
use super::*;
use crate::ig_api::live_actions::tests::flat_navigation;
use crate::ig_api::live_state::world_snapshot;
use crate::ig_api::protocol::write_frame;
use crate::navigation::CityBounds;
use std::io::Cursor;

fn player_snapshot(position: Position, revision: u32) -> Vec<u8> {
    let mut snapshot = hall_snapshot([152, 152, 0], revision);
    // В конце снимка один объект и два байта числа следующих записей.
    let actor = snapshot.len() - 2 - (4 + 1 + 6 + 12 + 28);
    snapshot[actor + 4] = 1;
    for (offset, value) in position.into_iter().enumerate() {
        let start = actor + 11 + offset * 4;
        snapshot[start..start + 4].copy_from_slice(&value.to_le_bytes());
    }
    snapshot
}

fn scene(position: Position) -> WorldSnapshot {
    world_snapshot(&player_snapshot(position, 1), 1).unwrap()
}

#[test]
fn extended_world_keeps_companions_as_obstacles_and_rechecks_reused_ids() {
    use crate::ig_api::live_actions::obstacles;
    use crate::ig_api::live_state::{decode_world, WorldFormat};

    let legacy = hall_snapshot([152, 152, 0], 6);
    let mut survey = Survey::new(GLUDIN, vec![]);
    let mut run = flat_navigation();
    run.steering.summon_kind = true;
    let format = WorldFormat::negotiated(true, 0x1fff);
    assert!(decode_world(&legacy, 1, format).is_err());
    for kind in [1, 2, 3, 4, 0, 5] {
        let mut bytes = legacy.clone();
        // За собственным Actor идут ID цели, число объектов, один Actor и число предметов.
        bytes.insert(bytes.len() - 6 - 51 - 2, 0);
        bytes.insert(bytes.len() - 2, kind);
        bytes.extend(17u32.to_le_bytes());
        assert!(world_snapshot(&bytes, 1).is_err());
        let result = decode_world(&bytes, 1, format);
        if kind == 5 {
            assert!(result.is_err());
            continue;
        }
        let world = result.unwrap();
        assert_eq!(world.doors_revision, Some(17));
        assert_eq!(world.actors.len(), usize::from(kind == 0));
        assert_eq!(obstacles(&world, 0).count(), 1);
        survey.observe(&world);
        assert_eq!(survey.seen.contains(&2), kind == 0);
        assert_eq!(
            survey.players.excluded.get(&2).map(|entry| entry.0),
            (kind != 0).then_some(kind)
        );
        let mut event = 1u32.to_le_bytes().to_vec();
        event.extend(6u32.to_le_bytes());
        event.extend(2u16.to_le_bytes());
        event.extend(3u16.to_le_bytes());
        event.extend(&bytes[bytes.len() - 6 - 52..bytes.len() - 6]);
        run.observe(&event, &mut Evidence::Idle).unwrap();
        event.pop();
        assert!(run.observe(&event, &mut Evidence::Idle).is_err());
        if kind == 3 {
            run.city = Some(survey);
            event.truncate(10);
            event.extend(8u16.to_le_bytes());
            event.extend(2u32.to_le_bytes());
            run.observe(&event, &mut Evidence::Idle).unwrap();
            survey = run.city.take().unwrap();
            assert!(survey
                .players
                .events
                .last()
                .unwrap()
                .contains("summon_kind=None"));
            // Событие не заменяет сверку отсутствия ID на следующем снимке.
            assert!(survey.players.excluded.contains_key(&2));
            bytes.truncate(bytes.len() - 6 - 52 - 2);
            bytes.extend([0; 4]);
            bytes.extend(18u32.to_le_bytes());
            survey.observe(&decode_world(&bytes, 1, format).unwrap());
            assert!(survey.players.excluded.is_empty());
            assert!(survey
                .players
                .events
                .last()
                .unwrap()
                .contains("present=false"));
        }
    }
}

#[test]
fn stationary_player_stays_eligible_until_approached() {
    let mut survey = Survey::new(GLUDIN, vec![]);
    let world = scene([-83000, 151000, -3120]);
    survey.observe_players(&world);
    survey.observe_players(&world);
    assert!(survey.visited.is_empty());
    assert!(survey.pending_actor(&world.actors[0], world.own.id));
    assert!(survey.players.events.is_empty());
}

#[test]
fn disappearance_before_motion_check_excludes_returning_player() {
    let mut survey = Survey::new(GLUDIN, vec![]);
    let mut world = scene([-82000, 151000, -3120]);
    let first = world.actors[0];
    survey.observe_players(&world);
    world.actors.clear();
    survey.observe_players(&world);
    world.actors.extend([
        first,
        ActorSummary {
            id: 3,
            kind: 2,
            ..first
        },
        ActorSummary {
            id: 4,
            dead: true,
            ..first
        },
        ActorSummary {
            id: world.own.id,
            ..first
        },
    ]);
    survey.observe_players(&world);
    assert!(survey.visited.is_empty());
    assert_eq!(survey.players.stop_reason(2), "disappeared");
    assert!(survey.players.active.is_empty());
    assert!(!survey.pending_actor(&first, world.own.id));
    assert!(survey.seen.is_empty());
    assert_eq!(survey.players.ignored_count(), 1);
}

#[test]
fn reaction_window_is_sixty_seconds_and_ignores_floor_corrections() {
    let start = [152, 152, 0];
    assert!(!stationary_timeout(
        start,
        start,
        Duration::from_millis(59_999)
    ));
    assert!(stationary_timeout(
        start,
        [152, 152, 8],
        Duration::from_secs(60)
    ));
    assert!(!stationary_timeout(
        start,
        [200, 152, 0],
        Duration::from_secs(60)
    ));
}

#[test]
fn disappearing_target_ends_pursuit_without_search_or_retry() {
    let mut run = flat_navigation();
    let origin = [152, 152, 0];
    let waypoint = [376, 152, 0];
    let mut survey = Survey::new(
        CityBounds {
            center: [152, 152],
            radius: 1024,
        },
        vec![],
    );
    survey.observe(&scene([400, 152, 0]));
    let world = scene([440, 152, 0]);
    survey.observe(&world);
    run.city = Some(survey);

    let mut frames = Vec::new();
    hall_movement(
        &mut frames,
        6,
        origin,
        waypoint,
        10,
        &[(900, [240, 152, 0])],
    );
    let mut snapshot = hall_snapshot(origin, 6);
    let mut previous = Vec::new();
    write_frame(&mut previous, 0x53, 7, &snapshot).unwrap();
    assert!(frames.ends_with(&previous));
    frames.truncate(frames.len() - previous.len());
    // Удаляем единственную запись Actor, обнуляем счётчики объектов и предметов.
    snapshot.truncate(snapshot.len() - 51 - 4);
    snapshot.extend([0; 4]);
    write_frame(&mut frames, 0x53, 7, &snapshot).unwrap();
    let mut stream = Snapshots(Cursor::new(frames), vec![]);
    let candidate = Candidate {
        actor: world.actors[0],
        preview: Some(vec![waypoint]),
    };
    let outcome = chase(&mut run, &mut stream, origin, candidate, &mut |_| Ok(()));
    assert_eq!(outcome, Err(NavFailure::Lost));
    assert_eq!(stream.1.len(), 1);
    let survey = run.city.as_mut().unwrap();
    survey.observe(&world);
    assert!(survey.chase_target(&world, 2).is_none());
    assert!(survey.seen.is_empty());
    assert!(survey.visited.is_empty());
    assert_eq!(survey.players.stop_reason(2), "disappeared");
    assert_eq!(survey.players.events.len(), 1);
}

#[test]
fn exit_ends_chase_even_if_player_returns_and_npc_is_unaffected() {
    let mut survey = Survey::new(GLUDIN, vec![]);
    let mut world = scene([-82000 + 4096, 151000, -3120]);
    survey.observe(&world);
    assert!(survey.chase_target(&world, 2).is_some());
    world.actors[0].position[0] += 1;
    survey.observe(&world);
    assert!(survey.chase_target(&world, 2).is_none());
    world.actors[0].position[0] -= 200;
    survey.observe(&world);
    assert!(!survey.pending_actor(&world.actors[0], world.own.id));
    assert!(survey.seen.is_empty());
    assert!(survey.visited.is_empty());
    assert_eq!(survey.players.ignored_count(), 1);
    assert!(survey.players.events[0].contains("reason=outside"));
    world.actors[0].kind = 2;
    survey.observe(&world);
    assert!(survey.pending_actor(&world.actors[0], world.own.id));
    assert!(survey.chase_target(&world, 2).is_none());
}

#[test]
fn invitation_precedes_follow_and_is_not_repeated_after_catching_up() {
    let mut run = flat_navigation();
    let origin = [152, 152, 0];
    let nearby = [200, 152, 0];
    let goal = [440, 152, 0];
    let finish = [376, 152, 0];
    let mut survey = Survey::new(
        CityBounds {
            center: [152, 152],
            radius: 1024,
        },
        vec![],
    );
    let first = scene(nearby);
    survey.observe(&first);
    run.city = Some(survey);
    let candidate = || Candidate {
        actor: first.actors[0],
        preview: Some(vec![]),
    };
    let mut frames = Vec::new();
    write_frame(&mut frames, 0x53, 6, &player_snapshot(nearby, 6)).unwrap();
    let mut ack = 1u32.to_le_bytes().to_vec();
    ack.extend(7u32.to_le_bytes());
    ack.extend([0; 6]);
    write_frame(&mut frames, 0x31, 7, &ack).unwrap();
    write_frame(&mut frames, 0x53, 8, &player_snapshot(goal, 8)).unwrap();
    hall_movement(&mut frames, 9, origin, finish, 10, &[(900, finish)]);
    let snapshot = player_snapshot(goal, 9);
    let offset = frames.len() - snapshot.len();
    frames[offset..].copy_from_slice(&snapshot);
    for (seq, point) in [(11, goal), (12, goal), (13, [1200, 152, 0])] {
        write_frame(&mut frames, 0x53, seq, &player_snapshot(point, seq)).unwrap();
    }
    let mut stream = Snapshots(Cursor::new(frames), vec![]);
    let mut events = Vec::new();
    let mut log = |line: &str| {
        events.push(line.to_owned());
        Ok(())
    };
    challenge(&mut run, &mut stream, origin, candidate(), 1, &mut log).unwrap();
    challenge(&mut run, &mut stream, finish, candidate(), 2, &mut log).unwrap();
    assert_eq!(stream.1.len(), 2);
    assert_eq!(&stream.1[0][..6], &[4, 0, 0, 0, 0, 0]);
    let starts: Vec<_> = events
        .iter()
        .filter(|e| e.contains("city_follow_started"))
        .collect();
    assert_eq!(starts.len(), 1);
    assert!(starts[0].contains("limit_ms=60000"));
    assert!(run.city.as_ref().unwrap().players.follow_deadline.is_none());
    assert!(events.iter().any(|e| e.contains("city_chase_caught")));
    assert!(events.last().unwrap().contains("reason=outside"));
    assert_eq!(run.city.unwrap().visited.len(), 1);
}

#[test]
fn follow_limit_blocks_new_movement_and_allows_only_one_goodbye_to_a_visible_player() {
    let origin = [152, 152, 0];
    let nearby = [200, 152, 0];
    let moving = [440, 152, 0];
    for (last, visible) in [(moving, true), ([1200, 152, 0], false)] {
        let mut run = flat_navigation();
        let mut survey = Survey::new(
            CityBounds {
                center: [152, 152],
                radius: 1024,
            },
            vec![],
        );
        let first = scene(nearby);
        survey.observe(&first);
        run.city = Some(survey);
        let candidate = || Candidate {
            actor: first.actors[0],
            preview: Some(vec![]),
        };
        let mut frames = Vec::new();
        let chat_ack = |frames: &mut Vec<u8>, seq: u32| {
            let mut ack = 1u32.to_le_bytes().to_vec();
            ack.extend(seq.to_le_bytes());
            ack.extend([0; 6]);
            write_frame(frames, 0x31, seq, &ack).unwrap();
        };
        write_frame(&mut frames, 0x53, 6, &player_snapshot(nearby, 6)).unwrap();
        chat_ack(&mut frames, 7);
        write_frame(&mut frames, 0x53, 8, &player_snapshot(moving, 8)).unwrap();
        write_frame(&mut frames, 0x53, 9, &player_snapshot(last, 9)).unwrap();
        if visible {
            chat_ack(&mut frames, 10);
        }
        let mut stream = Snapshots(Cursor::new(frames), vec![]);
        let mut events = Vec::new();
        let mut log = |line: &str| {
            events.push(line.to_owned());
            Ok(())
        };
        let outcome = meet_player(
            &mut run,
            &mut stream,
            origin,
            candidate(),
            1,
            Duration::ZERO,
            &mut log,
        );
        assert_eq!(outcome, Err(NavFailure::TargetTimeout));
        finish_encounter(&mut run, &mut stream, 2, outcome, &mut log).unwrap();
        challenge(&mut run, &mut stream, origin, candidate(), 2, &mut log).unwrap();
        assert!(run.city.as_ref().unwrap().players.follow_deadline.is_none());
        assert_eq!(stream.1.len(), if visible { 2 } else { 1 });
        if visible {
            let mut expected = vec![4, 0, 0, 0, 0, 0];
            super::super::super::put_string(&mut expected, "Все, я устал xD").unwrap();
            expected.extend([0, 0]);
            assert_eq!(stream.1[1], expected);
            assert!(events.last().unwrap().contains("city_farewell_ack"));
        }
    }
}

#[test]
fn follow_deadline_includes_the_sixtieth_second() {
    let mut survey = Survey::new(GLUDIN, vec![]);
    let start = Instant::now();
    survey.players.follow_deadline = Some(start + FOLLOW_TIME);
    assert!(!survey.follow_expired(start + Duration::from_millis(59_999)));
    assert!(survey.follow_expired(start + Duration::from_secs(60)));
}

#[test]
fn rejected_or_missing_ack_does_not_repeat_the_invitation() {
    let origin = [152, 152, 0];
    let nearby = [200, 152, 0];
    for rejected in [false, true] {
        let mut run = flat_navigation();
        let mut survey = Survey::new(
            CityBounds {
                center: [152, 152],
                radius: 1024,
            },
            vec![],
        );
        let world = scene(nearby);
        survey.observe(&world);
        run.city = Some(survey);
        let candidate = || Candidate {
            actor: world.actors[0],
            preview: Some(vec![]),
        };
        let mut frames = Vec::new();
        write_frame(&mut frames, 0x53, 6, &player_snapshot(nearby, 6)).unwrap();
        if rejected {
            let mut ack = 1u32.to_le_bytes().to_vec();
            ack.extend(7u32.to_le_bytes());
            ack.extend(1u32.to_le_bytes());
            ack.extend([0; 2]);
            write_frame(&mut frames, 0x31, 7, &ack).unwrap();
        }
        let mut stream = Snapshots(Cursor::new(frames), vec![]);
        let mut events = Vec::new();
        let mut log = |line: &str| {
            events.push(line.to_owned());
            Ok(())
        };
        let first = challenge(&mut run, &mut stream, origin, candidate(), 1, &mut log);
        assert_eq!(first.is_ok(), rejected);
        challenge(&mut run, &mut stream, origin, candidate(), 2, &mut log).unwrap();
        assert_eq!(stream.1.len(), 1);
        let reason = if rejected {
            "city_invitation_rejected"
        } else {
            "city_invitation_unconfirmed"
        };
        assert!(events.last().unwrap().contains(reason));
    }
}

#[test]
fn no_chat_if_player_disappears_or_becomes_an_npc_before_invitation() {
    for changed in [
        hall_snapshot([152, 152, 0], 6),
        player_snapshot([1500, 152, 0], 6),
    ] {
        let mut run = flat_navigation();
        let world = scene([180, 152, 0]);
        let mut survey = Survey::new(
            CityBounds {
                center: [152, 152],
                radius: 1024,
            },
            vec![],
        );
        survey.observe(&world);
        run.city = Some(survey);
        let mut frames = Vec::new();
        write_frame(&mut frames, 0x53, 6, &changed).unwrap();
        let mut stream = Snapshots(Cursor::new(frames), vec![]);
        let candidate = Candidate {
            actor: world.actors[0],
            preview: Some(vec![]),
        };
        challenge(
            &mut run,
            &mut stream,
            [152, 152, 0],
            candidate,
            1,
            &mut |_| Ok(()),
        )
        .unwrap();
        assert!(stream.1.is_empty());
        assert!(run.city.unwrap().visited.is_empty());
    }
}

#[test]
fn distant_player_change_inside_city_resumes_chase_from_latest_report() {
    let mut run = flat_navigation();
    let origin = [152, 152, 0];
    let waypoint = [376, 152, 0];
    let reported = [240, 152, 0];
    let far = [1800, 152, 0];
    let bounds = CityBounds {
        center: [152, 152],
        radius: 2048,
    };
    let mut survey = Survey::new(bounds, vec![]);
    let initial = scene([440, 152, 0]);
    survey.observe(&initial);
    run.city = Some(survey);
    let mut frames = Vec::new();
    hall_movement(&mut frames, 6, origin, waypoint, 10, &[(900, reported)]);
    let snapshot = player_snapshot(far, 6);
    let offset = frames.len() - snapshot.len();
    frames[offset..].copy_from_slice(&snapshot);
    write_frame(&mut frames, 0x53, 8, &player_snapshot(far, 8)).unwrap();
    let finish = [1736, 152, 0];
    hall_movement(&mut frames, 9, reported, finish, 920, &[(5000, finish)]);
    let snapshot = player_snapshot(far, 9);
    let offset = frames.len() - snapshot.len();
    frames[offset..].copy_from_slice(&snapshot);
    write_frame(&mut frames, 0x53, 11, &player_snapshot(far, 11)).unwrap();
    let mut stream = Snapshots(Cursor::new(frames), vec![]);
    let candidate = Candidate {
        actor: initial.actors[0],
        preview: Some(vec![waypoint]),
    };
    let mut events = Vec::new();
    let outcome = chase(&mut run, &mut stream, origin, candidate, &mut |event| {
        events.push(event.to_owned());
        Ok(())
    });
    assert_eq!(outcome, Ok(false), "{events:?}");
    assert!(events.iter().any(|e| e.contains("city_chase_replan")));
    assert_eq!(stream.1.len(), 2);
}

#[test]
fn chase_uses_movement_only_and_rechecks_player_after_arrival() {
    let origin = [152, 152, 0];
    let goal = [440, 152, 0];
    let waypoint = [376, 152, 0];
    let beyond = [1200, 152, 0];
    for (during, latest) in [(goal, goal), (goal, beyond), (beyond, goal)] {
        let mut run = flat_navigation();
        let bounds = CityBounds {
            center: [152, 152],
            radius: 1024,
        };
        let mut survey = Survey::new(bounds, vec![]);
        survey.observe(&scene([400, 152, 0]));
        let world = scene(goal);
        survey.observe(&world);
        run.city = Some(survey);
        let mut frames = Vec::new();
        hall_movement(&mut frames, 6, origin, waypoint, 10, &[(900, waypoint)]);
        let snapshot = player_snapshot(during, 6);
        let offset = frames.len() - snapshot.len();
        frames[offset..].copy_from_slice(&snapshot);
        write_frame(&mut frames, 0x53, 8, &player_snapshot(latest, 8)).unwrap();
        let mut stream = Snapshots(Cursor::new(frames), vec![]);
        let candidate = Candidate {
            actor: world.actors[0],
            preview: Some(vec![waypoint]),
        };
        let outcome = chase(&mut run, &mut stream, origin, candidate, &mut |_| Ok(()));
        assert_eq!(
            outcome,
            if during == beyond || latest == beyond {
                Err(NavFailure::Lost)
            } else {
                Ok(false)
            }
        );
        assert_eq!(stream.1.len(), 1);
        assert!(stream.1[0].ends_with(
            &waypoint
                .into_iter()
                .flat_map(i32::to_le_bytes)
                .collect::<Vec<_>>()
        ));
    }
}
