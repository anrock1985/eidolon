use super::*;
#[test]
fn deadlines_cover_reselection_and_all_route_stops() {
    assert_eq!(visit_timeout(), Duration::from_secs(155));
    assert_eq!(
        route_timeout(Duration::from_secs(1)),
        Duration::from_secs(468) + CHAT_TIMEOUT
    );
}

#[test]
fn wall_of_0_2_62_replans_before_reports_stop() {
    let mut run = flat_navigation();
    let leg = RouteLeg {
        origin: [120, 152, 0],
        waypoint: [173, 125, 70],
        next: Some([189, 141, 62]),
        source: WalkMode::Route,
    };
    let actor = test_scene(leg.origin, &[[520, 152, 0]]).actors[0];
    let sample = LegSample {
        position: [151, 142, 3],
        source: CLIENT_REPORT,

        near_endpoint: false,
        stalled: false,
        turn_distance: LEG_TOLERANCE,
    };
    assert!(matches!(
        run.evaluate_position(&leg, actor, actor, 80, sample)
            .unwrap(),
        Some(LegOutcome::Replan {
            reason: ReplanReason::HeightCorrection,
            ..
        })
    ));
}

#[test]
fn npc_visit_distinguishes_dialog_proximity_and_unsafe_interaction() {
    use super::super::protocol::write_frame;
    use std::io::{self, Cursor};

    struct Exchange {
        replies: Cursor<Vec<u8>>,
        commands: Vec<Vec<u8>>,
    }

    impl Read for Exchange {
        fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
            self.replies.read(data)
        }
    }

    impl Write for Exchange {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            if data[4..6] == 0x30u16.to_le_bytes() {
                self.commands.push(data[24..].to_vec());
            }
            Ok(data.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let root =
        crate::run_log::create_run_directory(&std::env::temp_dir(), "eidolon-dialog").unwrap();
    std::fs::create_dir(root.join("geodata")).unwrap();
    for (attackable, dialog_id, expected, counter) in [
        (false, 2u32, "dialog_opened", false),
        (false, 99, "close_enough", false),
        (true, 0, "close_enough", false),
        (false, 2, "dialog_opened", true),
        (false, 99, "dialog_required", true),
    ] {
        let mut terrain = vec![0; 256 * 256 * 3];
        if counter {
            // У NPC нет пола на высоте Pawn, но он отвечает с расстояния 128.
            let height = (2 * 256 + 1) * 3 + 1;
            terrain[height..height + 2].copy_from_slice(&256i16.to_le_bytes());
        }
        std::fs::write(root.join("geodata/20_18.l2j"), terrain).unwrap();
        let mut replies = Vec::new();
        let snapshot = |revision: u32, selected: u32| {
            let mut data = 1u32.to_le_bytes().to_vec();
            data.extend([0; 8]);
            data.push(3);
            data.extend(1u32.to_le_bytes());
            data.extend(revision.to_le_bytes());
            data.push(1);
            let npc_x = if counter { 280 } else { 212 };
            let player_x = if counter { 400 } else { 156 };
            for (id, kind, x) in [(1u32, 1, 152i32), (2, 2, npc_x), (3, 1, player_x)] {
                data.extend(id.to_le_bytes());
                data.push(kind);
                data.extend([0; 6]);
                data.extend(x.to_le_bytes());
                data.extend(152i32.to_le_bytes());
                data.extend([0; 31]);
                data.push(u8::from(attackable && id == 2));
                if id == 1 {
                    data.extend(selected.to_le_bytes());
                    data.extend(2u16.to_le_bytes());
                }
            }
            data.extend([0; 2]);
            data
        };
        if !attackable && !counter {
            let selected = if dialog_id == 2 { 0 } else { 2 };
            let mut frames = Vec::new();
            write_frame(&mut frames, 0x53, 6, &snapshot(1, 0)).unwrap();
            let mut ack = 1u32.to_le_bytes().to_vec();
            ack.extend(7u32.to_le_bytes());
            ack.extend([0; 6]);
            write_frame(&mut frames, 0x31, 7, &ack).unwrap();
            for (revision, kind) in [(2u32, 26u16), (3, 32)] {
                let mut event = 1u32.to_le_bytes().to_vec();
                event.extend(revision.to_le_bytes());
                event.extend(2u16.to_le_bytes());
                event.extend(kind.to_le_bytes());
                if kind == 26 {
                    event.extend(1u32.to_le_bytes());
                    event.extend(2u32.to_le_bytes());
                    event.extend([0; 16]);
                } else {
                    event.extend(2u32.to_le_bytes());
                    event.extend([0; 6]);
                }
                write_frame(&mut frames, 0x40, 0, &event).unwrap();
            }
            write_frame(&mut frames, 0x53, 8, &snapshot(3, selected)).unwrap();
            let mut exchange = Exchange {
                replies: Cursor::new(frames),
                commands: Vec::new(),
            };
            let mut run = ActionRun::new(
                &Session { id: 1, pid: 42 },
                world_snapshot(&snapshot(1, 0), 1).unwrap(),
                Some(root.clone()),
                &mut |_| Ok(()),
            )
            .unwrap();
            assert_eq!(
                run.approach(&mut exchange, 30, Some(&[]), |_| Ok(()))
                    .unwrap(),
                2
            );
            assert_eq!(run.interaction_target, Some(2));
            assert_eq!(exchange.commands, [vec![6, 0, 2, 0, 0, 0]]);
            let mut frames = Vec::new();
            write_frame(&mut frames, 0x53, 9, &snapshot(4, 2)).unwrap();
            ack[4..8].copy_from_slice(&10u32.to_le_bytes());
            write_frame(&mut frames, 0x31, 10, &ack).unwrap();
            let mut dialog = 1u32.to_le_bytes().to_vec();
            dialog.extend(5u32.to_le_bytes());
            dialog.extend(2u16.to_le_bytes());
            dialog.extend(32u16.to_le_bytes());
            dialog.extend(2u32.to_le_bytes());
            dialog.extend([0; 6]);
            write_frame(&mut frames, 0x40, 0, &dialog).unwrap();
            write_frame(&mut frames, 0x53, 11, &snapshot(5, selected)).unwrap();
            exchange.replies = Cursor::new(frames);
            let mut candidate = Candidate {
                actor: ActorSummary {
                    id: 2,
                    kind: 2,
                    attackable: false,
                    dead: false,
                    position: [212, 152, 0],
                },
                preview: Some(vec![[196, 152, 0]]),
            };
            assert!(run
                .probe_before_walk(
                    &mut exchange,
                    [201, 152, 0],
                    &mut candidate,
                    2,
                    &mut |_| Ok(())
                )
                .unwrap());
            assert_eq!(exchange.commands[1], [3, 0, 2, 0, 0, 0, 0, 0, 0, 0]);
        }
        let snapshot = |revision| snapshot(revision, 2);
        for seq in 6..=8 {
            write_frame(&mut replies, 0x53, seq, &snapshot(seq)).unwrap();
        }
        if !attackable {
            let mut ack = 1u32.to_le_bytes().to_vec();
            ack.extend(9u32.to_le_bytes());
            ack.extend([0; 6]);
            write_frame(&mut replies, 0x31, 9, &ack).unwrap();
            let mut dialog = 1u32.to_le_bytes().to_vec();
            dialog.extend(9u32.to_le_bytes());
            dialog.extend(2u16.to_le_bytes());
            dialog.extend(32u16.to_le_bytes());
            dialog.extend(dialog_id.to_le_bytes());
            dialog.extend([0; 6]);
            write_frame(&mut replies, 0x40, 0, &dialog).unwrap();
            for seq in 10..=48 {
                write_frame(&mut replies, 0x53, seq, &snapshot(seq)).unwrap();
            }
        }
        let mut exchange = Exchange {
            replies: Cursor::new(replies),
            commands: Vec::new(),
        };
        let mut events = Vec::new();
        if counter && dialog_id != 2 {
            let mut run = ActionRun::new(
                &Session { id: 1, pid: 42 },
                world_snapshot(&snapshot(1), 1).unwrap(),
                Some(root.clone()),
                &mut |_| Ok(()),
            )
            .unwrap();
            let mut record = |event: &str| {
                events.push(event.to_owned());
                Ok(())
            };
            let world = run.snapshot(&mut exchange, &mut Evidence::Idle).unwrap();
            let candidate = run
                .nearest_reachable(&world, 30, Some(&[]), &mut record)
                .unwrap()
                .unwrap();
            assert_eq!(candidate.actor.id, 2);
            assert!(run.dialog_only());
            run.snapshot(&mut exchange, &mut Evidence::Idle).unwrap();
            assert!(!run
                .try_dialog(&mut exchange, 2, 30, None, &mut record)
                .unwrap());
            assert!(events
                .iter()
                .any(|e| e.starts_with("event=npc_dialog_unconfirmed ")));
            assert!(!events.iter().any(|e| e.contains("proximity_confirmed")));
            continue;
        }
        let result = visit_npc(
            &mut exchange,
            &Session { id: 1, pid: 42 },
            world_snapshot(&snapshot(1), 1).unwrap(),
            80,
            Some(root.clone()),
            |event| {
                events.push(event.to_owned());
                Ok(())
            },
        )
        .unwrap();
        assert!(result.ends_with(expected));
        assert_eq!(
            events
                .iter()
                .any(|e| e.starts_with("event=npc_dialog_approach ")),
            counter
        );
        if attackable {
            assert!(exchange.commands.is_empty());
        } else {
            assert_eq!(exchange.commands, [vec![3, 0, 2, 0, 0, 0, 0, 0, 0, 0]]);
        }
    }
    std::fs::remove_dir_all(root).unwrap();
}

pub(super) fn flat_navigation() -> ActionRun {
    let root =
        crate::run_log::create_run_directory(&std::env::temp_dir(), "eidolon-actors").unwrap();
    std::fs::write(root.join("20_18.l2j"), vec![0; 256 * 256 * 3]).unwrap();
    let mut navigator = Navigator::new(&root);
    assert!(navigator.covers([152, 152, 0]).unwrap());
    std::fs::remove_dir_all(&root).unwrap();
    ActionRun {
        steering: Steering::default(),
        traffic: None,
        door_api: None,
        world_lost: false,
        session_id: 1,
        own_id: 1,
        own_name: String::new(),
        generation: 1,
        oldest_revision: 1,
        next_seq: 6,
        deadline: Instant::now() + ACTION_TIMEOUT,
        route_position: None,
        snapshot_position: [152, 152, 0],
        client_tick: None,
        client_report_at: None,
        interaction_target: None,
        city: None,
        navigator: Some(navigator),
    }
}

#[test]
fn corridor_checks_side_clearance_and_live_position() {
    let mut run = flat_navigation();
    let nav = run.navigator.as_mut().unwrap();
    let start = [152, 152, 0];
    let end = [552, 152, 0];
    let shifted = [328, 200, 0];
    assert!(nav.within_corridor(start, end, shifted).unwrap());
    assert!(!nav.within_corridor(start, end, [328, 232, 0]).unwrap());
    assert!(!nav.within_corridor(start, end, [328, 152, 80]).unwrap());
    nav.update_actors(std::iter::once([328, 160, 0]));
    assert!(!nav.within_corridor(start, end, shifted).unwrap());
    nav.update_actors(std::iter::empty());
    nav.record_stall(start).unwrap();
    assert!(nav.begin_leg(start, end, None).unwrap());
    assert!(!nav.within_corridor(start, end, shifted).unwrap());
}

#[test]
fn precise_mode_releases_the_next_clear_stretch() {
    let mut run = flat_navigation();
    let nav = run.navigator.as_mut().unwrap();
    let from = [152, 152, 0];
    let pivot = [360, 152, 0];
    let next = [560, 300, 0];
    nav.record_stall(from).unwrap();
    assert!(nav.begin_leg(from, pivot, Some(next)).unwrap());
    assert!(nav
        .turn_extension(from, pivot, next, None, 96)
        .unwrap()
        .is_none());
    assert!(!nav.begin_leg(pivot, next, None).unwrap());
}

#[test]
fn lookahead_of_0_2_59_respects_actors_and_turn_geometry() {
    let mut run = flat_navigation();
    let origin = [152, 152, 0];
    let pivot = [360, 152, 0];
    let next = [560, 300, 0];
    let mut leg = RouteLeg {
        origin,
        waypoint: pivot,
        next: Some(next),
        source: WalkMode::Route,
    };
    let nav = run.navigator.as_mut().unwrap();
    let reserve = run.steering.reserve(&leg);
    assert!(reserve >= 64);
    let end = nav
        .turn_extension(origin, pivot, next, None, reserve)
        .unwrap()
        .unwrap();
    assert!(end[0] > pivot[0]);
    assert!(nav.can_walk(origin, end).unwrap());
    assert!(nav.can_merge(end, next).unwrap());
    let occupied = [400, 152, 0];
    assert!(nav
        .turn_extension(origin, pivot, next, Some(occupied), reserve)
        .unwrap()
        .is_none());
    nav.update_actors(std::iter::once(occupied));
    assert!(nav
        .turn_extension(origin, pivot, next, None, reserve)
        .unwrap()
        .is_none());
    leg.next = Some(origin);
    assert_eq!(run.steering.reserve(&leg), 0);
    leg.next = None;
    assert_eq!(run.steering.reserve(&leg), 0);
}

#[test]
fn sector_edge_of_0_2_59_does_not_wait_for_another_report() {
    let mut run = flat_navigation();
    let leg = RouteLeg {
        origin: [152, 152, -17],
        waypoint: [295, 335, 0],
        next: None,
        source: WalkMode::Route,
    };
    let sector = ActorSummary {
        id: 0,
        kind: 0,
        position: [487, 335, 0],
        dead: false,
        attackable: false,
    };
    let report = LegSample {
        position: [292, 330, -17],
        source: CLIENT_REPORT,

        near_endpoint: false,
        stalled: false,
        turn_distance: LEG_TOLERANCE,
    };
    assert!(matches!(
        run.evaluate_position(
            &leg,
            sector,
            sector,
            crate::navigation::SECTOR_RADIUS,
            report
        )
        .unwrap(),
        Some(LegOutcome::Replan { .. })
    ));
}

#[test]
fn corrected_height_requires_a_safe_next_layer() {
    let mut run = flat_navigation();
    let mut leg = RouteLeg {
        origin: [120, 152, 0],
        waypoint: [152, 152, -56],
        next: Some([216, 152, -128]),
        source: WalkMode::Route,
    };
    let actor = test_scene(leg.origin, &[[520, 152, 0]]).actors[0];
    let report = || LegSample {
        position: [146, 153, -1],
        source: CLIENT_REPORT,

        near_endpoint: false,
        stalled: false,
        turn_distance: LEG_TOLERANCE,
    };
    assert!(matches!(
        run.evaluate_position(&leg, actor, actor, 80, report())
            .unwrap(),
        Some(LegOutcome::Replan {
            reason: ReplanReason::HeightCorrection,
            ..
        })
    ));
    leg.next = Some([216, 152, 0]);
    assert!(matches!(
        run.evaluate_position(&leg, actor, actor, 80, report())
            .unwrap(),
        Some(LegOutcome::Turn(_))
    ));
}

#[test]
fn adjusted_destination_does_not_cancel_progress_or_an_open_turn() {
    let mut run = flat_navigation();
    let leg = RouteLeg {
        origin: [152, 152, 0],
        waypoint: [552, 152, 0],
        next: Some([552, 552, 0]),
        source: WalkMode::Route,
    };
    let actor = test_scene(leg.origin, &[[552, 616, 0]]).actors[0];
    let report = |position, stalled| LegSample {
        position,
        source: CLIENT_REPORT,

        near_endpoint: false,
        stalled,
        turn_distance: LEG_TOLERANCE,
    };
    let middle = [344, 152, 0];
    assert!(run
        .evaluate_position(&leg, actor, actor, 80, report(middle, false))
        .unwrap()
        .is_none());
    assert!(matches!(
        run.evaluate_position(&leg, actor, actor, 80, report(middle, true))
            .unwrap(),
        Some(LegOutcome::Replan {
            reason: ReplanReason::NoProgress,
            ..
        })
    ));
    let past = [552, 216, 0];
    assert!(matches!(
        run.evaluate_position(&leg, actor, actor, 80, report(past, false)).unwrap(),
        Some(LegOutcome::Turn(point)) if point == past
    ));
}

#[test]
fn report_gaps_share_one_budget_without_replaying_the_last_position() {
    let leg = RouteLeg {
        origin: [0, 0, 0],
        waypoint: [600, 0, 0],
        next: None,
        source: WalkMode::Route,
    };
    let start = Instant::now();
    let mut progress = Progress::new(&leg, start);
    let mut events = Vec::new();
    let mut record = |event: &str| {
        events.push(event.to_owned());
        Ok(())
    };
    let position = [150, 0, 0];
    let first = start + Duration::from_secs(1);
    progress.observe(position, leg.waypoint, first);
    for seconds in [1, 2, 3] {
        let now = first + Duration::from_secs(seconds);
        let pending = progress
            .account_for_gap(now, false, 2, &mut record)
            .unwrap();
        assert_eq!(
            pending,
            if seconds == 1 {
                Duration::ZERO
            } else {
                now - first
            }
        );
        assert_eq!(progress.started, start);
        assert_eq!(progress.last_report_at, first);
    }
    let resumed = first + Duration::from_secs(3);
    progress
        .account_for_gap(resumed, true, 2, &mut record)
        .unwrap();
    progress.observe(position, leg.waypoint, resumed);
    assert_eq!(progress.last_progress, resumed);
    let later = resumed + Duration::from_secs(4);
    assert_eq!(
        progress
            .account_for_gap(later, false, 2, &mut record)
            .unwrap(),
        Duration::from_secs(2)
    );
    progress
        .account_for_gap(later, true, 2, &mut record)
        .unwrap();
    progress.observe(position, leg.waypoint, later);
    assert_eq!(progress.started, start + MAX_REPORT_PAUSE);
    assert!(later.duration_since(progress.last_progress) >= LEG_STALL);
    assert_eq!(
        progress
            .account_for_gap(later + MAX_REPORT_PAUSE, false, 2, &mut record)
            .unwrap(),
        Duration::ZERO
    );
    assert_eq!(events.len(), 4);
}

#[test]
fn delayed_first_report_of_0_2_45_leaves_time_for_motion() {
    let leg = RouteLeg {
        origin: [-82099, 149635, -3129],
        waypoint: [-82312, 150184, -3112],
        next: None,
        source: WalkMode::Route,
    };
    let mut observation = MovementObservation::for_leg(831, 581, &leg);
    let limit = leg_timeout(leg.origin, leg.waypoint);
    assert_eq!(observation.position_timeout(true, limit), LEG_START_TIMEOUT);
    observation.client.as_mut().unwrap().observed_tick = Some(211870984);
    let delay = Duration::from_millis(31995);
    assert!(delay < observation.position_timeout(true, limit));
    assert!(delay > limit);
    let now = Instant::now();
    let mut progress = Progress::new(&leg, now);
    assert!(progress.resume_after_delay(now + delay));
    progress.observe([-82134, 149726, -3129], leg.waypoint, now + delay);
    assert_eq!(progress.started, now + delay);
    assert!(!progress.resume_after_delay(now + delay + POLL_INTERVAL));
    progress.observe(
        [-82309, 150177, -3129],
        leg.waypoint,
        now + Duration::from_millis(34202),
    );
    assert!(
        progress.last_progress.duration_since(progress.started)
            < observation.position_timeout(false, limit)
    );
    assert!(progress.best_distance <= LEG_TOLERANCE_SQUARED);
}

#[test]
fn passage_progress_accumulates_forward_steps_and_ignores_sideways_drift() {
    let link = Passage {
        start: [-84008, 151784, -3112],
        end: [-84008, 152024, -3112],
    };
    let leg = RouteLeg {
        origin: link.start,
        waypoint: link.end,
        next: None,
        source: WalkMode::Route,
    };
    let mut observation = MovementObservation::for_leg(1, 1, &leg);
    let client = observation.client.as_mut().unwrap();
    client.return_corridor = Some(link);
    client.observed_tick = Some(1);
    for (tick, x, y, stalled) in [
        (100, -84009, 151869, false),
        (1600, -84008, 151869, true),
        (1700, -84008, 151871, true),
        (1800, -84008, 151873, false),
        (3300, -84007, 151873, true),
    ] {
        let position: Position = [x, y, -3129];
        let payload: Vec<_> = position
            .into_iter()
            .chain([0])
            .flat_map(i32::to_le_bytes)
            .collect();
        client.observe(10, tick, &payload).unwrap();
        assert_eq!(client.passage_stalled(LEG_STALL), stalled);
    }
}

#[test]
fn validation_jump_of_0_2_73_does_not_accelerate_the_next_turn() {
    let leg = RouteLeg {
        origin: [-81720, 151630, -3129],
        waypoint: [-80920, 150664, -3032],
        next: Some([-80800, 150664, -3032]),
        source: WalkMode::Route,
    };
    let start = Instant::now();
    let mut progress = Progress::new(&leg, start);
    progress.observe(
        [-81670, 151570, -3129],
        leg.waypoint,
        start + Duration::from_millis(500),
    );
    let now = start + Duration::from_millis(1703);
    progress.observe([-81210, 151010, -3117], leg.waypoint, now);
    assert!(progress.speed() > 400.0);
    progress.reset_speed(now);
    assert_eq!(progress.speed(), 0.0);
    assert_eq!(progress.started, start);
    progress.observe(
        [-81066, 150839, -3044],
        leg.waypoint,
        now + Duration::from_millis(1200),
    );
    assert!((140.0..200.0).contains(&progress.speed()));
}

#[test]
fn hybrid_of_0_2_73_separates_shortened_commands_from_intermediate_points() {
    for (origin, goal, end, position, expected) in [
        (
            [-81541, 153726, -3178],
            [-81544, 153464, -3160],
            [-81544, 153720, -3168],
            [-81541, 153726, -3178],
            true,
        ),
        (
            [-78218, 151949, -3010],
            [-78200, 151464, -2904],
            [-78200, 151560, -3000],
            [-78200, 151566, -3001],
            true,
        ),
        (
            [-83937, 152375, -3129],
            [-84344, 152376, -3112],
            [-84200, 152376, -3120],
            [-84193, 152375, -3129],
            true,
        ),
        (
            [-80780, 150772, -3035],
            [-80776, 150696, -3032],
            [-80776, 150776, -3032],
            [-80780, 150772, -3035],
            true,
        ),
        (
            [-79758, 153718, -3178],
            [-79752, 153560, -3144],
            [-79752, 153720, -3168],
            [-79758, 153718, -3178],
            true,
        ),
        (
            [-83827, 152869, -3178],
            [-83002, 153008, -3168],
            [-83272, 152904, -3168],
            [-83278, 152903, -3178],
            false,
        ),
        ([0, 0, 0], [300, 0, 0], [12, 0, 0], [10, 0, 0], false),
        ([0, 0, 0], [300, 0, 0], [288, 0, 0], [286, 0, 0], false),
        ([0, 0, 0], [300, 0, 0], [128, 0, 0], [99, 0, 0], false),
    ] {
        let leg = RouteLeg {
            origin,
            waypoint: goal,
            next: None,
            source: WalkMode::Route,
        };
        let mut sample = MovementObservation::for_leg(1, 2, &leg);
        sample.destination = Some(end);
        assert_eq!(sample.fresh_sample(None), None);
        assert_eq!(
            sample.clipped_endpoint(goal, position).is_some(),
            expected,
            "{origin:?}"
        );
    }
}

#[test]
fn gludin_084_endpoint_checks_command_layer_and_return_mode() {
    for (origin, waypoint, end, position, returning) in [
        (
            [-83441, 148103, -3133],
            [-83680, 148108, -3148],
            [-83672, 148104, -3168],
            [-83665, 148103, -3145],
            true,
        ),
        (
            [-80803, 150737, -3041],
            [-80803, 150705, -3032],
            [-80808, 150712, -3040],
            [-80806, 150718, -3044],
            false,
        ),
        (
            [-80803, 150738, -3041],
            [-80803, 150706, -3032],
            [-80808, 150712, -3040],
            [-80806, 150717, -3044],
            false,
        ),
    ] {
        let leg = RouteLeg {
            origin,
            waypoint,
            next: None,
            source: WalkMode::Route,
        };
        let mut sample = MovementObservation::for_leg(1, 2, &leg);
        sample.destination = Some(end);
        sample.returning = returning;
        sample.client.as_mut().unwrap().observed_tick = Some(100);
        sample.client.as_mut().unwrap().report = Some((100, position));
        assert!(!sample.near_endpoint());
        sample.client.as_mut().unwrap().report = Some((101, position));
        assert!(sample.near_endpoint(), "{position:?}");
        if returning {
            sample.returning = false;
            assert!(!sample.near_endpoint());
        }
        sample.client.as_mut().unwrap().report =
            Some((102, [position[0], position[1], position[2] - 319]));
        assert!(!sample.near_endpoint());
    }
}

#[test]
fn server_reports_never_replace_client_position() {
    let leg = RouteLeg {
        origin: [152, 152, 0],
        waypoint: [552, 152, 0],
        next: None,
        source: WalkMode::Route,
    };
    let mut sample = MovementObservation::for_leg(1, 2, &leg);
    sample.destination = Some([544, 152, 0]);
    sample.actual = Some(("Stopped", leg.origin));
    assert_eq!(sample.fresh_sample(None), None);
    sample.client.as_mut().unwrap().observed_tick = Some(100);
    let before = sample;
    sample.latest_revision += 1;
    sample.client.as_mut().unwrap().report = Some((101, [400, 152, 0]));
    sample.actual = Some(("PositionValidated", [240, 152, 0]));
    assert_eq!(
        sample.fresh_sample(Some(before)),
        Some((CLIENT_REPORT, [400, 152, 0]))
    );
    assert_eq!(sample.fresh_sample(Some(sample)), None);
    let validated = sample;
    sample.client.as_mut().unwrap().report = Some((102, [250, 152, 0]));
    assert_eq!(
        sample.fresh_sample(Some(validated)),
        Some((CLIENT_REPORT, [250, 152, 0]))
    );
}

#[test]
fn reports_in_one_tick_keep_the_last_position_without_replaying_duplicates() {
    let leg = RouteLeg {
        origin: [-82996, 152995, -3178],
        waypoint: [-82968, 153928, -3168],
        next: Some([-81960, 153848, -3168]),
        source: WalkMode::Route,
    };
    let mut observation = MovementObservation::for_leg(497, 440, &leg);
    observation.client.as_mut().unwrap().observed_tick = Some(221801546);
    let before_reports = observation;
    let first: Position = [-82974, 153919, -3178];
    let last: Position = [-82972, 153922, -3178];
    for (tick, point, expected) in [
        (221801546, first, None),
        (221806859, first, Some(first)),
        (221806859, last, Some(last)),
        (221806859, last, None),
        (221806858, first, None),
        (221806860, last, Some(last)),
    ] {
        let previous = observation;
        let payload: Vec<_> = point
            .into_iter()
            .chain([0])
            .flat_map(i32::to_le_bytes)
            .collect();
        observation
            .client
            .as_mut()
            .unwrap()
            .observe(10, tick, &payload)
            .unwrap();
        assert_eq!(
            observation.fresh_sample(Some(previous)),
            expected.map(|p| (CLIENT_REPORT, p))
        );
        if expected == Some(last) && tick == 221806859 {
            // Если оба отчёта попали в один опрос, видна последняя позиция.
            assert_eq!(
                observation.fresh_sample(Some(before_reports)),
                Some((CLIENT_REPORT, last))
            );
        }
    }
    assert_eq!(observation.client.unwrap().report, Some((221806860, last)));
}

#[test]
#[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
fn guildsman_turn_replans_from_either_last_report_of_0_2_49() {
    let mut run = flat_navigation();
    let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    nav.city_sectors(
        [-82376, 151080, -3120],
        crate::navigation::CityBounds {
            center: [-82000, 151000],
            radius: 4096,
        },
    )
    .unwrap();
    let leg = RouteLeg {
        origin: [-82996, 152995, -3178],
        waypoint: [-82968, 153928, -3168],
        next: Some([-81960, 153848, -3168]),
        source: WalkMode::Route,
    };
    let actor = test_scene(leg.origin, &[[-81904, 153824, -3176]]).actors[0];
    run.navigator = Some(nav);
    for position in [[-82974, 153919, -3178], [-82972, 153922, -3178]] {
        let sample = LegSample {
            position,
            source: CLIENT_REPORT,

            near_endpoint: false,
            stalled: false,
            turn_distance: 24,
        };
        let outcome = run
            .evaluate_position(&leg, actor, actor, 80, sample)
            .unwrap();
        assert!(matches!(
            outcome,
            Some(LegOutcome::Replan {
                position: actual,
                reason: ReplanReason::TurnClearance,
                ..
            }) if actual == position
        ));
        let path = run
            .plan_route(position, actor, 80, 2, None, &mut |_| Ok(()))
            .unwrap();
        assert_eq!(path.len(), 1);
        assert!(run
            .navigator
            .as_mut()
            .unwrap()
            .can_walk(position, path[0])
            .unwrap());
        assert!(distance_squared(path[0], actor.position) <= 80 * 80);
    }
}

#[test]
fn mapped_progress_replays_the_first_leg_of_0_2_38() {
    let leg = RouteLeg {
        origin: [-84984, 150760, -3104],
        waypoint: [-84984, 149736, -3104],
        next: None,
        source: WalkMode::Single,
    };
    let mut observation = MovementObservation::for_leg(113, 10, &leg);
    let limit = leg_timeout(leg.origin, leg.waypoint);
    assert_eq!(observation.position_timeout(true, limit), LEG_START_TIMEOUT);
    assert_eq!(observation.position_timeout(false, limit), limit);

    let client = observation.client.as_mut().unwrap();
    client.observe(8, 201544875, &[]).unwrap();
    let mut observed = vec![1];
    for coordinate in leg.waypoint.into_iter().chain(leg.origin) {
        observed.extend(coordinate.to_le_bytes());
    }
    client.observe(9, 201544890, &observed).unwrap();
    assert_eq!(
        observation.position_timeout(true, limit),
        FIRST_REPORT_TIMEOUT
    );
    assert_eq!(observation.fresh_sample(None), None);
    observation.destination = Some([-84984, 149736, -3120]);
    let started = Instant::now();
    let mut progress = Progress::new(&leg, started);
    for (tick, y, z) in [
        (201544890, 149736, -3104),
        (201545062, 150759, -3106),
        (201546265, 150561, -3117),
        (201547468, 150339, -3119),
        (201548671, 150115, -3120),
        (201549875, 149892, -3120),
    ] {
        let previous = observation;
        let position: Position = [-84984, y, z];
        let mut payload = Vec::new();
        for value in position.into_iter().chain([0]) {
            payload.extend(value.to_le_bytes());
        }
        observation
            .client
            .as_mut()
            .unwrap()
            .observe(10, tick, &payload)
            .unwrap();
        let sample = observation.fresh_sample(Some(previous));
        if tick == 201544890 {
            // Отчёт с отметкой самой отправки не доказывает продвижение.
            assert!(sample.is_none());
            continue;
        }
        assert_eq!(sample, Some((CLIENT_REPORT, position)));
        assert!(observation.fresh_sample(Some(observation)).is_none());
        progress.observe(
            position,
            leg.waypoint,
            started + Duration::from_millis(tick - 201544875),
        );
    }
    assert_eq!(progress.last_report, Some([-84984, 149892, -3120]));
    assert_eq!(progress.last_progress, started + LEG_START_TIMEOUT);
    assert!(leg_timeout(leg.origin, leg.waypoint) > LEG_START_TIMEOUT);
    let previous = observation;
    observation.actual = Some(("Stopped", leg.waypoint));
    assert_eq!(observation.fresh_sample(Some(previous)), None);
}

#[test]
fn preview_survives_selection_only_when_route_inputs_match() {
    let mut run = flat_navigation();
    let before = test_scene([152, 152, 0], &[[552, 152, 0], [552, 552, 0]]);
    for change in 0..=3 {
        let mut candidate = run
            .nearest_reachable(&before, 80, None, &mut |_| Ok(()))
            .unwrap()
            .unwrap();
        let mut after = test_scene(before.own.position, &[[552, 152, 0], [552, 552, 0]]);
        after.target_id = candidate.actor.id;
        after.revision += 1;
        match change {
            1 => after.own.position[0] += 16,
            2 => after.actors[0].position[0] += 16,
            3 => after.actors[1].position = [352, 152, 0],
            _ => {}
        }
        candidate.confirm(&before, &after).unwrap();
        assert_eq!(candidate.preview.is_some(), change == 0);
        if change == 0 {
            let mut log = Vec::new();
            run.plan_route(
                after.own.position,
                candidate.actor,
                80,
                1,
                candidate.preview,
                &mut |line| {
                    log.push(line.to_owned());
                    Ok(())
                },
            )
            .unwrap();
            assert!(log[0].starts_with("event=route_reused "));
            assert!(!log
                .iter()
                .any(|entry| entry.starts_with("event=route_search ")));
        }
    }
}

#[test]
fn npc_interaction_requires_matching_events_in_order() {
    let mut run = flat_navigation();
    let mut selection = Evidence::Selection {
        target: 30,
        before: 72,
        approach: None,
        dialog: None,
        linked: None,
    };
    let event = move |revision: u32, kind: u16, object: u32, target: u32| {
        let mut payload = run.session_id.to_le_bytes().to_vec();
        payload.extend(revision.to_le_bytes());
        payload.extend(2u16.to_le_bytes());
        payload.extend(kind.to_le_bytes());
        if kind == 26 {
            payload.extend(object.to_le_bytes());
            payload.extend(target.to_le_bytes());
            payload.extend(3000i32.to_le_bytes());
            payload.extend([0; 12]);
        } else {
            payload.extend(target.to_le_bytes());
            payload.extend(0u32.to_le_bytes());
            payload.extend(1u16.to_le_bytes());
            payload.extend(0u32.to_le_bytes());
        }
        payload
    };
    for payload in [
        event(72, 26, run.own_id, 30),
        event(73, 32, 0, 30),
        event(74, 26, 99, 30),
        event(75, 32, 0, 30),
        event(76, 26, 99, 31),
        event(77, 32, 0, 30),
        event(86, 26, run.own_id, 30),
        event(86, 32, 0, 30),
        event(87, 32, 0, 31),
    ] {
        run.observe(&payload, &mut selection).unwrap();
        assert!(matches!(
            selection,
            Evidence::Selection { dialog: None, .. }
        ));
    }
    let mut world = test_scene([152, 152, 0], &[]);
    world.revision = 87;
    assert!(selection.confirmed_dialog(&world).is_none());
    world.target_id = 30;
    assert_eq!(
        selection.confirmed_dialog(&world),
        Some((87, "approach_and_selection"))
    );
    let mut action = Evidence::Dialog {
        target: 30,
        before: 172,
        release_previous: false,
        approach: None,
        opened: None,
        linked: None,
    };
    run.observe(&event(173, 26, run.own_id, 30), &mut action)
        .unwrap();
    run.observe(&event(174, 32, 0, 5), &mut action).unwrap();
    assert!(action.confirmed_dialog(&world).is_none());
    world.revision = 174;
    assert_eq!(
        action.confirmed_dialog(&world),
        Some((174, "approach_and_selection"))
    );
    world.actors.push(ActorSummary { id: 5, ..world.own });
    assert!(action.confirmed_dialog(&world).is_none());
    world.actors.clear();
    run.observe(&event(175, 26, run.own_id, 31), &mut action)
        .unwrap();
    assert!(action.confirmed_dialog(&world).is_none());
    let mut dialog = event(88, 32, 0, 30);
    run.observe(&dialog, &mut selection).unwrap();
    assert!(matches!(
        selection,
        Evidence::Selection {
            dialog: Some(88),
            ..
        }
    ));
    dialog.pop();
    assert!(run.observe(&dialog, &mut selection).is_err());
}

#[test]
#[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
fn approach_keeps_a_margin_for_the_last_report_of_0_2_41() {
    let mut navigator = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    let target = [-84816, 151008, -3127];
    let start = [-84984, 150968, -3096];
    let Route::Found(points) = navigator.route(start, target, 80).unwrap() else {
        panic!("Не найден последний отрезок пути");
    };
    let end = *points.last().unwrap();
    let report = [end[0] + 4, end[1] - 6, end[2] - 17];
    assert!(distance_squared(report, target) <= 80 * 80, "{points:?}");
    assert!(navigator.can_walk(points[points.len() - 2], end).unwrap());
    assert!(navigator.clear_to_target(report, target).unwrap());
    let Route::Found(short) = navigator
        .route([-84792, 150936, -3120], target, 30)
        .unwrap()
    else {
        panic!("Не найден короткий подход к NPC");
    };
    let end = *short.last().unwrap();
    assert!(distance_squared(end, target) <= 20 * 20);
    assert!(distance_squared([end[0] + 4, end[1] - 6, end[2] - 17], target) <= 30 * 30);
}

#[test]
fn approach_excludes_each_side_once_and_keeps_regular_routes_available() {
    let mut run = flat_navigation();
    let nav = run.navigator.as_mut().unwrap();
    let goal = [552, 552, 0];
    let origin = [440, 552, 0];
    let mut sides = ApproachSides::default();
    for (x, y, expected) in [
        (1, 0, "E"),
        (1, 1, "SE"),
        (0, 1, "S"),
        (-1, 1, "SW"),
        (-1, 0, "W"),
        (-1, -1, "NW"),
        (0, -1, "N"),
        (1, -1, "NE"),
    ] {
        assert_eq!(
            sides.exclude([552 + x * 64, 552 + y * 64, 0], goal),
            expected
        );
    }
    assert_eq!(
        nav.alternate_approach(origin, goal, 80, sides).unwrap(),
        Route::Unreachable
    );
    assert!(nav.actors_clear(origin, goal));
    assert!(matches!(
        nav.route(origin, goal, 80).unwrap(),
        Route::Found(_)
    ));
}

#[test]
fn distant_npc_updates_keep_the_route_until_the_neighborhood() {
    let mut run = flat_navigation();
    let leg = RouteLeg {
        origin: [152, 152, 0],
        waypoint: [1080, 152, 0],
        next: None,
        source: WalkMode::Route,
    };
    let anchor = test_scene(leg.origin, &[[1144, 152, 0]]).actors[0];
    let report = |x| LegSample {
        position: [x, 152, 0],
        source: CLIENT_REPORT,

        near_endpoint: false,
        stalled: false,
        turn_distance: LEG_TOLERANCE,
    };
    let mut npc = anchor;
    for step in 1..=40 {
        npc.position[1] += 4;
        assert!(run
            .evaluate_position(&leg, anchor, npc, 80, report(152 + 16 * step))
            .unwrap()
            .is_none());
    }
    assert!(matches!(
        run.evaluate_position(&leg, anchor, npc, 80, report(900)).unwrap(),
        Some(LegOutcome::Replan { target, reason: ReplanReason::TargetMoved, .. })
            if target.position == npc.position
    ));
    // Проход рядом с текущей целью засчитывается до достижения старой точки.
    npc.position = [522, 152, 0];
    assert!(matches!(
        run.evaluate_position(&leg, anchor, npc, 80, report(500)).unwrap(),
        Some(LegOutcome::Arrived(_, _, current)) if current == npc.position
    ));
    npc.position = [1144, 312, 0];
    run.navigator
        .as_mut()
        .unwrap()
        .update_actors([[640, 152, 0]].into_iter());
    assert!(matches!(
        run.evaluate_position(&leg, anchor, npc, 80, report(500))
            .unwrap(),
        Some(LegOutcome::Replan {
            reason: ReplanReason::ActorBlocking,
            ..
        })
    ));
}

#[test]
#[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
fn alternate_approach_replays_both_finishes_of_0_2_44() {
    let mut run = flat_navigation();
    run.navigator = Some(Navigator::new(
        std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap(),
    ));
    for (origin, waypoint, position, goal, neighbor) in [
        (
            [-83213, 150804, -3129],
            [-83192, 150840, -3112],
            [-83195, 150834, -3129],
            [-83123, 150868, -3120],
            [-83160, 150844, -3127],
        ),
        (
            [-84648, 150753, -3129],
            [-84648, 150760, -3112],
            [-84648, 150753, -3129],
            [-84624, 150832, -3129],
            [-84696, 150888, -3120],
        ),
    ] {
        let world = test_scene(origin, &[goal, neighbor]);
        let target = world.actors[0];
        run.update_actors(&world, target.id);
        let leg = RouteLeg {
            origin,
            waypoint,
            next: None,
            source: WalkMode::Route,
        };
        let report = LegSample {
            position,
            source: CLIENT_REPORT,

            near_endpoint: false,
            stalled: false,
            turn_distance: LEG_TOLERANCE,
        };
        assert!(matches!(
            run.evaluate_position(&leg, target, target, 80, report)
                .unwrap(),
            Some(LegOutcome::Replan {
                reason: ReplanReason::ApproachSide,
                ..
            })
        ));
        let nav = run.navigator.as_mut().unwrap();
        let mut sides = ApproachSides::default();
        let excluded = sides.exclude(position, goal);
        let Route::Found(path) = nav.alternate_approach(position, goal, 80, sides).unwrap() else {
            panic!("Не найден обход к {goal:?}");
        };
        let mut from = position;
        for point in path {
            assert!(nav.can_walk(from, point).unwrap());
            from = point;
        }
        assert_ne!(sides.exclude(from, goal), excluded);
        assert!(distance_squared(from, goal) <= 64 * 64);
        assert!(nav.clear_to_target(from, goal).unwrap());
        assert!(distance_squared([from[0] - 3, from[1] - 6, from[2] - 17], goal) <= 80 * 80);
    }
}

#[test]
fn client_at_the_goal_finishes_a_single_approach() {
    let mut run = flat_navigation();
    let target = test_scene([152, 152, 0], &[[552, 152, 0]]).actors[0];
    let leg = RouteLeg {
        origin: [152, 152, 0],
        waypoint: [488, 152, 0],
        next: None,
        source: WalkMode::Single,
    };
    let report = |source| LegSample {
        position: leg.waypoint,
        source,

        near_endpoint: false,
        stalled: true,
        turn_distance: LEG_TOLERANCE,
    };
    assert!(matches!(
        run.evaluate_position(&leg, target, target, 80, report(CLIENT_REPORT))
            .unwrap(),
        Some(LegOutcome::Arrived(_, CLIENT_REPORT, _))
    ));
}

#[test]
fn counter_limits_do_not_grant_proximity_or_ignore_actors() {
    let mut run = flat_navigation();
    let nav = run.navigator.as_mut().unwrap();
    let goal = [302, 152, 0];
    let stand = [152, 152, 0];
    assert!(!nav.can_request_dialog(stand, goal).unwrap());
    assert_eq!(
        nav.dialog_approach(stand, goal, false).unwrap(),
        Route::Found(vec![])
    );
    assert!(nav.can_request_dialog(stand, goal).unwrap());
    assert!(!nav.can_request_dialog([151, 152, 0], goal).unwrap());
    assert!(!nav.can_request_dialog([200, 152, 41], goal).unwrap());
    assert!(!nav.can_request_dialog(stand, [300, 152, 0]).unwrap());
    nav.update_actors(std::iter::once(stand));
    assert!(!nav.can_request_dialog(stand, goal).unwrap());
    nav.reset_obstacles();
    nav.update_actors(std::iter::empty());
    assert!(!nav.can_request_dialog(stand, goal).unwrap());
}

#[test]
fn selection_skips_unreachable_targets_before_sending_commands() {
    let mut run = flat_navigation();
    let mut world = test_scene(
        [152, 152, 0],
        &[[352, 152, 256], [152, 552, 0], [552, 152, 0]],
    );
    world.actors.reverse();
    let mut log = Vec::new();
    let chosen = run
        .nearest_reachable(&world, 80, None, &mut |event| {
            log.push(event.to_owned());
            Ok(())
        })
        .unwrap()
        .unwrap();
    assert_eq!(chosen.actor.id, 3);
    assert!(log
        .iter()
        .any(|entry| entry.starts_with("event=target_skipped target_id=2 ")));
    let next = run
        .nearest_reachable(&world, 30, Some(&[3]), &mut |_| Ok(()))
        .unwrap()
        .unwrap();
    assert_eq!(next.actor.id, 4);
    run.navigator = None;
    let direct = run
        .nearest_reachable(&world, 80, None, &mut |_| Ok(()))
        .unwrap()
        .unwrap();
    assert_eq!(direct.actor.id, 2);
}

fn test_scene(origin: Position, positions: &[Position]) -> WorldSnapshot {
    let own = ActorSummary {
        id: 1,
        kind: 1,
        position: origin,
        dead: false,
        attackable: false,
    };
    WorldSnapshot {
        run_dir: None,
        excluded: None,
        doors_revision: None,
        generation: 1,
        revision: 1,
        own,
        own_name: String::new(),
        target_id: 0,
        actors: positions
            .iter()
            .enumerate()
            .map(|(index, &position)| ActorSummary {
                id: index as u32 + 2,
                kind: 2,
                position,
                dead: false,
                attackable: false,
            })
            .collect(),
    }
}

#[test]
#[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
fn pawn_turn_has_room_before_the_long_leg_of_0_2_39() {
    let mut navigator = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    let start = [-85016, 150760, -3104];
    let target = [-84816, 151008, -3127];
    let Route::Found(points) = navigator.route(start, target, 80).unwrap() else {
        panic!("Не найден обход стены");
    };
    let turn = points[1];
    let next = points[2];
    assert!(turn[1] <= 149320, "{points:?}");
    let old_position = [-84921, 149342, -3125];
    assert!(navigator.can_walk(old_position, next).unwrap());
    assert!(!navigator.can_turn(old_position, turn, next).unwrap());
    assert!(navigator
        .can_turn([-84921, 149326, -3125], turn, next)
        .unwrap());
    for offset in [-16, 16] {
        assert!(navigator
            .can_walk([turn[0], turn[1] + offset, turn[2]], next)
            .unwrap());
    }
    let mut previous = start;
    for point in points {
        assert!(navigator.can_walk(previous, point).unwrap());
        previous = point;
    }
    assert!(navigator.block_exit(old_position, next).unwrap());
    let Route::Found(detour) = navigator.route(old_position, target, 80).unwrap() else {
        panic!("Не найден выход от стены");
    };
    assert!(detour[0][1] <= 149320);
    assert!(navigator.can_walk(old_position, detour[0]).unwrap());
    assert!(!navigator.can_walk(old_position, next).unwrap());
}

#[test]
#[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
fn monument_and_door_recover_from_reports_of_0_2_46() {
    let mut run = flat_navigation();
    run.navigator = Some(Navigator::new(
        std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap(),
    ));
    let report = |position| LegSample {
        position,
        source: CLIENT_REPORT,

        near_endpoint: false,
        stalled: false,
        turn_distance: LEG_TOLERANCE,
    };
    let monument = [-84816, 151008, -3127];
    for (origin, position) in [
        ([-84792, 150952, -3120], [-84795, 150986, -3129]),
        ([-84627, 150866, -3129], [-84794, 150987, -3129]),
    ] {
        let target = test_scene(origin, &[monument]).actors[0];
        let leg = RouteLeg {
            origin,
            waypoint: [-84808, 151000, -3112],
            next: None,
            source: WalkMode::Route,
        };
        let sample = report(position);
        assert!(matches!(
            run.evaluate_position(&leg, target, target, 30, sample)
                .unwrap(),
            Some(LegOutcome::Replan {
                reason: ReplanReason::ApproachSide,
                ..
            })
        ));
        let nav = run.navigator.as_mut().unwrap();
        let mut sides = ApproachSides::default();
        sides.exclude(position, monument);
        let Route::Found(points) = nav
            .alternate_approach(position, monument, 30, sides)
            .unwrap()
        else {
            panic!("Нет обхода монумента");
        };
        assert!(!nav.actors_clear(position, monument));
        let mut previous = position;
        for point in points {
            assert!(nav.can_walk(previous, point).unwrap());
            previous = point;
        }
        assert!(distance_squared(previous, monument) <= 900);
        nav.reset_obstacles();
        assert!(nav.actors_clear(position, monument));
    }
    let nav = run.navigator.as_mut().unwrap();
    nav.update_actors([[-80430, 150694, -3040], [-80324, 150762, -3039]].into_iter());
    let position = [-80754, 150780, -3035];
    let target = test_scene(position, &[[-80555, 150387, -3040]]).actors[0];
    let next = [-80776, 150616, -3032];
    let leg = RouteLeg {
        origin: [-80737, 150794, -3033],
        waypoint: [-80776, 150760, -3024],
        next: Some(next),
        source: WalkMode::Route,
    };
    assert!(!nav.can_walk(position, next).unwrap());
    let sample = report(position);
    assert!(matches!(
        run.evaluate_position(&leg, target, target, 80, sample)
            .unwrap(),
        Some(LegOutcome::Replan {
            reason: ReplanReason::TurnClearance,
            ..
        })
    ));
    let nav = run.navigator.as_mut().unwrap();
    let Route::Found(points) = nav.route(position, target.position, 80).unwrap() else {
        panic!("Не найден путь через дверь");
    };
    assert!(nav.can_walk(position, points[0]).unwrap());
}

#[test]
#[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
fn guard_turn_replans_from_the_actual_position_of_0_2_40() {
    let mut run = flat_navigation();
    let mut navigator = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    navigator.update_actors([[-83520, 149262, -3120], [-83524, 149488, -3127]].into_iter());
    let position = [-83518, 149225, -3121];
    let target = test_scene(position, &[[-84816, 151008, -3127]]).actors[0];
    let next = [-83480, 149272, -3104];
    let leg = RouteLeg {
        origin: [-83902, 149320, -3124],
        waypoint: [-83512, 149224, -3104],
        next: Some(next),
        source: WalkMode::Single,
    };
    assert!(navigator.can_walk(leg.waypoint, next).unwrap());
    assert!(navigator.clear_to_target(position, next).unwrap());
    assert!(!navigator.actors_clear(position, next));
    let Route::Found(points) = navigator
        .route([-84984, 150968, -3096], target.position, 80)
        .unwrap()
    else {
        panic!("Не найден обход ворот");
    };
    assert!(navigator
        .can_merge([-84984, 150101, -3120], points[1])
        .unwrap());
    assert!(!navigator
        .can_merge([-84933, 149458, -3124], points[2])
        .unwrap());
    assert_ne!(points[3], leg.waypoint);
    assert!(navigator.can_merge(points[3], points[4]).unwrap());
    // Та же погрешность, что в отчёте клиента у стражника.
    let actual = [points[3][0] - 6, points[3][1] + 1, points[3][2] - 17];
    assert!(navigator.can_turn(actual, points[3], points[4]).unwrap());
    run.navigator = Some(navigator);
    let sample = LegSample {
        position,
        source: CLIENT_REPORT,

        near_endpoint: false,
        stalled: false,
        turn_distance: LEG_TOLERANCE,
    };
    assert!(matches!(
        run.evaluate_position(&leg, target, target, 80, sample).unwrap(),
        Some(LegOutcome::Replan { position: observed, reason: ReplanReason::ActorBlocking, .. })
            if observed == position
    ));
    let detour = run
        .plan_route(position, target, 80, 2, None, &mut |_| Ok(()))
        .unwrap();
    assert_ne!(detour[0], leg.waypoint);
    assert!(run
        .navigator
        .as_mut()
        .unwrap()
        .can_walk(position, detour[0])
        .unwrap());
}

#[test]
fn actor_on_next_leg_of_0_2_58_triggers_an_early_detour() {
    let mut run = flat_navigation();
    let leg = RouteLeg {
        origin: [152, 152, 0],
        waypoint: [312, 152, 0],
        next: Some([312, 408, 0]),
        source: WalkMode::Route,
    };
    let position = [256, 152, 0];
    let target = test_scene(position, &[[312, 504, 0]]).actors[0];
    run.navigator
        .as_mut()
        .unwrap()
        .update_actors(std::iter::once([312, 360, 0]));
    let report = LegSample {
        position,
        source: CLIENT_REPORT,

        near_endpoint: false,
        stalled: false,
        turn_distance: 72,
    };
    assert!(matches!(
        run.evaluate_position(&leg, target, target, 80, report)
            .unwrap(),
        Some(LegOutcome::Replan {
            reason: ReplanReason::ActorBlocking,
            ..
        })
    ));
}

#[test]
fn turn_of_0_2_58_uses_the_last_report_before_the_corner() {
    let leg = RouteLeg {
        origin: [-84775, 151681, -3129],
        waypoint: [-84792, 151496, -3112],
        next: Some([-84600, 151272, -3112]),
        source: WalkMode::Route,
    };
    let position = [-84782, 151606, -3129];
    let remaining = distance_squared(position, leg.waypoint);
    let start = Instant::now();
    let mut progress = Progress::new(&leg, start);
    let interval = Duration::from_millis(804);
    progress.observe(position, leg.waypoint, start + interval);
    let limit = progress.observed_turn_distance(&leg, interval, 14);
    assert!(u128::from(limit).pow(2) >= remaining);
    assert!(limit > leg.turn_distance(progress.speed()));
    assert_eq!(
        progress.observed_turn_distance(&leg, LEG_STALL, 14),
        leg.turn_distance(progress.speed())
    );
}

#[test]
fn open_right_angle_of_0_2_71_uses_the_previous_report_window() {
    let leg = RouteLeg {
        origin: [232, 152, 0],
        waypoint: [552, 152, 0],
        next: Some([552, 552, 0]),
        source: WalkMode::Route,
    };
    let now = Instant::now();
    let mut progress = Progress::new(&leg, now);
    progress.observe([392, 152, 0], leg.waypoint, now + Duration::from_secs(1));
    let limit = progress.observed_turn_distance(&leg, Duration::from_millis(930), 10);
    assert!(limit >= 160, "окно поворота {limit} меньше оставшихся 160");
}

#[test]
fn slope_of_0_2_72_requires_a_slow_step_against_the_grade() {
    let leg = RouteLeg {
        origin: [-78203, 151581, -2991],
        waypoint: [-78200, 151192, -2824],
        next: Some([-78072, 151112, -2704]),
        source: WalkMode::Route,
    };
    let mut client = MovementObservation::for_leg(1, 2755, &leg).client.unwrap();
    client.observed_tick = Some(100);
    let point = [-78201, 151566, -3000];
    client.report = Some((428, point));
    assert!(client.slope_mismatch());
    for report in [
        None,
        Some((100, point)),
        Some((2000, point)),
        Some((428, leg.origin)),
        Some((428, [-78201, 151566, -2982])),
        Some((428, [-78201, 151480, -3000])),
    ] {
        client.report = report;
        assert!(!client.slope_mismatch());
    }
    client.report = Some((428, point));
    client.destination[2] = leg.origin[2];
    assert!(!client.slope_mismatch());
}

#[test]
fn short_stop_requires_two_distinct_reports_at_the_previous_endpoint() {
    let leg = RouteLeg {
        origin: [-85222, 153041, -3157],
        waypoint: [-84975, 153337, -3160],
        next: None,
        source: WalkMode::Route,
    };
    let previous = Some(([-85210, 153059, -3144], leg.origin));
    let point = [-85211, 153058, -3157];
    let mut client = MovementObservation::for_leg(1, 2995, &leg).client.unwrap();
    client.observed_tick = Some(100);
    client.progress_anchor = Some((256, point));
    client.report = Some((272, point));
    assert!(client.ended_at_previous_waypoint(previous));
    assert!(!client.ended_at_previous_waypoint(None));
    assert!(!client.ended_at_previous_waypoint(Some((leg.waypoint, leg.origin))));
    for report in [
        None,
        Some((256, point)),
        Some((272, leg.origin)),
        Some((401, point)),
    ] {
        client.report = report;
        assert!(!client.ended_at_previous_waypoint(previous));
    }
}

#[test]
fn approaching_a_turn_accelerates_polling_only_temporarily() {
    let mut leg = RouteLeg {
        origin: [152, 152, 0],
        waypoint: [1176, 152, 0],
        next: Some([1800, 216, 0]),
        source: WalkMode::Single,
    };
    let start = Instant::now();
    let mut progress = Progress::new(&leg, start);
    assert_eq!(progress.poll_interval(&leg, start), POLL_INTERVAL);
    let now = start + Duration::from_secs(5);
    let position = [1019, 152, 0];
    progress.observe(position, leg.waypoint, now);
    let limit = leg.turn_distance(progress.speed());
    assert!(limit > 157);
    assert_eq!(leg.turn_distance(0.0), LEG_TOLERANCE);
    assert_eq!(leg.turn_distance(500.0), 224);
    assert_eq!(
        progress.poll_interval(&leg, now + POLL_INTERVAL),
        Duration::from_millis(20)
    );
    assert_eq!(progress.poll_interval(&leg, now + LEG_STALL), POLL_INTERVAL);

    let mut run = flat_navigation();
    let target = test_scene(position, &[[1900, 216, 0]]).actors[0];
    let report = || LegSample {
        position,
        source: CLIENT_REPORT,

        near_endpoint: false,
        stalled: false,
        turn_distance: limit,
    };
    assert!(matches!(
        run.evaluate_position(&leg, target, target, 80, report())
            .unwrap(),
        Some(LegOutcome::Turn(_))
    ));
    // Занят только ранний срез. До самой точки ещё можно идти.
    run.navigator
        .as_mut()
        .unwrap()
        .update_actors([[1300, 210, 0]].into_iter());
    assert!(run
        .evaluate_position(&leg, target, target, 80, report())
        .unwrap()
        .is_none());
    leg.next = Some([1176, 952, 0]);
    assert!(leg.turn_distance(progress.speed()) < 157);
}

#[test]
fn column_loop_survives_target_changes_until_real_progress() {
    let mut motion = LocalMotion::default();
    let a = [-84808, 151918, -3129];
    let b = [-84808, 151969, -3129];
    for position in [a, b, a] {
        assert_eq!(motion.failure(position, [-84792, 151928, -3208]), None);
    }
    assert_eq!(motion.failure(b, [-84808, 151896, -3184]), Some(1));
    motion.tried.push([-84856, 151969, -3129]);
    motion.observe(a);
    assert_eq!(motion.tried.len(), 1);
    motion.observe([-84952, 151969, -3129]);
    assert!(motion.tried.is_empty());
    assert!(motion.anchor.is_none());
}

#[test]
fn sacks_after_partial_progress_use_two_fresh_reports() {
    let leg = RouteLeg {
        origin: [-84113, 154230, -3178],
        waypoint: [-84184, 154136, -3168],
        next: None,
        source: WalkMode::Route,
    };
    let end = Some([-84152, 154200, -3160]);
    let mut history = CorrectionHistory::default();
    history.observe([-84152, 154203, -3168], Some([-84120, 154232, -3176]));
    history.refine([-84152, 154203, -3168], end);
    history.observe(leg.waypoint, end);
    assert!(history.repeated);
    let mut client = MovementObservation::for_leg(1, 2116, &leg).client.unwrap();
    client.observed_tick = Some(295149953);
    let prior = Some((295150890, [-84151, 154219, -3178]));
    client.report = Some((295151468, [-84151, 154221, -3178]));
    assert_eq!(history.obstacle(client, prior, end), end);
    assert_eq!(history.obstacle(client, client.report, end), None);
    client.report = Some((295151468, [-84151, 154209, -3178]));
    assert_eq!(history.obstacle(client, prior, end), None);
}

#[test]
fn repeated_correction_at_sacks_requires_fresh_stationary_reports() {
    let leg = RouteLeg {
        origin: [-84151, 154221, -3178],
        waypoint: [-84184, 154136, -3168],
        next: Some([-84200, 154136, -3168]),
        source: WalkMode::Route,
    };
    let end = Some([-84152, 154200, -3160]);
    let mut history = CorrectionHistory::default();
    let mut client = MovementObservation::for_leg(1, 3453, &leg).client.unwrap();
    client.observed_tick = Some(282000859);
    let prior = Some((282002218, leg.origin));
    client.report = Some((282002358, leg.origin));
    history.observe(leg.waypoint, end);
    assert_eq!(history.obstacle(client, prior, end), None);
    history.observe(leg.waypoint, end);
    assert!(!history.repeated);
    history.observe([-84216, 154088, -3168], end);
    history.observe(leg.waypoint, end);
    assert!(history.repeated);
    assert_eq!(history.obstacle(client, prior, end), end);
    client.report = Some((282002359, leg.origin));
    assert_eq!(history.obstacle(client, prior, end), end);
    assert_eq!(history.obstacle(client, None, end), None);
    assert_eq!(history.obstacle(client, client.report, end), None);
    assert_eq!(history.obstacle(client, prior, None), None);
    client.report = Some((282002359, [-84151, 154210, -3178]));
    assert_eq!(history.obstacle(client, prior, end), None);
}

#[test]
fn temporary_obstacle_grows_and_allows_leaving_the_blocked_area() {
    let mut run = flat_navigation();
    let nav = run.navigator.as_mut().unwrap();
    let center = [152, 280, 0];
    let start = [232, 152, 0];
    let goal = [232, 440, 0];
    assert_eq!(nav.avoid_obstruction(center, false).0, 64);
    assert!(nav.can_walk(start, goal).unwrap());
    assert_eq!(nav.avoid_obstruction(center, true).0, 96);
    assert!(!nav.can_walk(start, goal).unwrap());
    assert!(nav.can_walk([152, 260, 0], [152, 152, 0]).unwrap());
    let Route::Found(path) = nav.route(start, goal, 30).unwrap() else {
        panic!()
    };
    assert!(path.len() > 1);
    nav.reset_obstacles();
    assert!(nav.can_walk(start, goal).unwrap());
}

#[test]
fn retreat_avoids_the_stalled_area_until_the_next_target() {
    let mut run = flat_navigation();
    let nav = run.navigator.as_mut().unwrap();
    let origin = [152, 152, 0];
    let wall = [152, 280, 0];
    let goal = [152, 440, 0];
    nav.avoid_after_retreat(wall);
    nav.update_actors(std::iter::empty());
    assert!(!nav.can_walk(origin, [168, 280, 0]).unwrap());
    assert!(nav.can_walk(wall, origin).unwrap());
    let Route::Found(path) = nav.route(origin, goal, 30).unwrap() else {
        panic!()
    };
    let mut last = origin;
    for point in path {
        assert!(nav.can_walk(last, point).unwrap());
        last = point;
    }
    assert!(distance_squared(last, goal) <= 30 * 30);
    nav.reset_obstacles();
    assert!(nav.can_walk(origin, goal).unwrap());
}

#[test]
fn narrow_turn_waits_for_the_planned_cell() {
    let mut run = flat_navigation();
    let navigator = run.navigator.as_mut().unwrap();
    let waypoint = [152, 152, 0];
    let next = [320, 152, 0];
    for y in [136, 152] {
        assert!(navigator.block_exit([152, y, 0], [152, y - 16, 0]).unwrap());
    }
    assert!(!navigator.can_turn([152, 136, 0], waypoint, next).unwrap());
    assert!(navigator.can_turn([152, 150, 0], waypoint, next).unwrap());
}

#[test]
#[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
fn passage_requires_actual_motion_and_distinguishes_an_occupied_door() {
    let mut run = flat_navigation();
    let mut nav = Navigator::new(std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap());
    let origin = [-81912, 150840, -3120];
    let actor = test_scene(origin, &[[-79559, 150661, -3043]]).actors[0];
    nav.city_sectors(
        origin,
        crate::navigation::CityBounds {
            center: [-82000, 151000],
            radius: 4096,
        },
    )
    .unwrap();
    let Route::Found(points) = nav
        .route_with_passages(origin, actor.position, 80, &mut |_| Ok(()))
        .unwrap()
    else {
        panic!()
    };
    let link = points
        .iter()
        .find_map(|&point| nav.passage_to(point))
        .unwrap();
    let leg = RouteLeg {
        origin: link.start,
        waypoint: link.end,
        next: Some([link.end[0] + 16, link.end[1], link.end[2]]),
        source: WalkMode::Route,
    };
    run.navigator = Some(nav);
    let sample = |position, stalled| LegSample {
        position,
        source: CLIENT_REPORT,

        near_endpoint: false,
        stalled,
        turn_distance: 24,
    };
    let mut events = Vec::new();
    let mut log = |line: &str| {
        events.push(line.to_owned());
        Ok(())
    };
    assert!(run
        .cross_passage(&leg, link, actor, 80, sample(link.start, false), &mut log)
        .unwrap()
        .is_none());
    run.navigator
        .as_mut()
        .unwrap()
        .update_actors(std::iter::once(link.end));
    assert!(matches!(
        run.cross_passage(&leg, link, actor, 80, sample(link.start, true), &mut log)
            .unwrap(),
        Some(LegOutcome::Replan {
            reason: ReplanReason::ActorBlocking,
            ..
        })
    ));
    run.navigator
        .as_mut()
        .unwrap()
        .update_actors(std::iter::empty());
    assert!(matches!(
        run.cross_passage(&leg, link, actor, 80, sample(link.end, false), &mut log)
            .unwrap(),
        Some(LegOutcome::Turn(_))
    ));
    assert!(matches!(
        run.cross_passage(&leg, link, actor, 80, sample(link.start, true), &mut log)
            .unwrap(),
        Some(LegOutcome::Replan {
            reason: ReplanReason::PassageRejected,
            ..
        })
    ));
    assert_eq!(events.len(), 3);
    assert!(events[0].starts_with("event=passage_occupied"));
    assert!(events[1].starts_with("event=passage_confirmed"));
    assert!(events[2].starts_with("event=passage_rejected"));
}

#[test]
#[ignore = "нужен внешний набор геодаты: EIDOLON_GEODATA_SAMPLE"]
fn selection_replays_the_isolated_npcs_of_0_2_37() {
    let mut run = flat_navigation();
    run.navigator = Some(Navigator::new(
        std::env::var("EIDOLON_GEODATA_SAMPLE").unwrap(),
    ));
    let world = test_scene(
        [-84904, 149912, -3120],
        &[
            [-84401, 149606, -3127],
            [-84642, 149630, -3127],
            [-84661, 149989, -3127],
            [-84400, 149872, -3129],
        ],
    );
    let mut skipped = Vec::new();
    let result = run.nearest_reachable(&world, 80, None, &mut |entry| {
        if entry.starts_with("event=target_skipped ") {
            skipped.push(entry.to_owned());
        }
        Ok(())
    });
    assert!(result.unwrap().is_some());
    assert!(run.navigator.as_ref().unwrap().has_passages());
    assert_eq!(skipped.len(), 4);
    assert!(skipped[0].contains("target_id=4 "));

    // Остальные NPC в пределах 1200 единиц и два соседних с поворотом.
    // ID тестовые. У Martin (шаблон 30731) проверяем именно координаты.
    let martin = [-84624, 150832, -3129];
    let mut scene = world;
    for position in [
        [-84816, 151056, -3127],
        [-84816, 151008, -3127],
        [-84664, 150904, -3120],
        [-83520, 149262, -3120],
        [-83524, 149488, -3127],
        martin,
    ] {
        scene.actors.push(ActorSummary {
            id: scene.actors.len() as u32 + 2,
            kind: 2,
            position,
            dead: false,
            attackable: false,
        });
    }
    for (radius, visited) in [(80, None), (30, Some(&[][..]))] {
        let target = run
            .nearest_reachable(&scene, radius, visited, &mut |_| Ok(()))
            .unwrap()
            .unwrap();
        assert_eq!(target.actor.position, martin);
        let mut start = scene.own.position;
        let path = run
            .plan_route(start, target.actor, radius, 1, target.preview, &mut |_| {
                Ok(())
            })
            .unwrap();
        assert!(path.len() > 1);
        let navigator = run.navigator.as_mut().unwrap();
        assert!(!navigator.can_walk(start, martin).unwrap());
        for point in path {
            assert!(navigator.can_walk(start, point).unwrap());
            start = point;
        }
        assert!(distance_squared(start, martin) <= u128::from(radius).pow(2));
        assert!(navigator.clear_to_target(start, martin).unwrap());
    }
}

#[test]
fn mapped_distance_limit_is_inclusive_and_only_applies_with_geodata() {
    let mut run = flat_navigation();
    let mut world = test_scene([152, 152, 0], &[[1352, 152, 0]]);
    assert!(run
        .nearest_reachable(&world, 80, None, &mut |_| Ok(()))
        .unwrap()
        .is_some());
    world.actors[0].position[0] += 1;
    assert!(
        matches!(run.nearest_reachable(&world, 80, None, &mut |_| Ok(())),
        Err(error) if error.starts_with("ERR-IG-025"))
    );
    run.navigator = None;
    assert!(check_distance(600 * 600, run.distance_limit()).is_ok());
    assert!(check_distance(601 * 601, run.distance_limit()).is_err());
}

#[test]
fn actor_crossing_a_live_leg_forces_a_detour_only_while_present() {
    let mut run = flat_navigation();
    let origin = [152, 152, 0];
    let target = ActorSummary {
        id: 2,
        kind: 2,
        position: [552, 152, 0],
        dead: false,
        attackable: false,
    };
    let blocker = ActorSummary {
        id: 3,
        position: [360, 152, 0],
        ..target
    };
    let mut world = WorldSnapshot {
        run_dir: None,
        excluded: None,
        doors_revision: None,
        generation: 1,
        revision: 1,
        own: ActorSummary {
            id: 1,
            kind: 1,
            position: origin,
            ..target
        },
        own_name: String::new(),
        target_id: target.id,
        actors: vec![
            target,
            ActorSummary {
                id: 1,
                kind: 1,
                ..blocker
            },
            ActorSummary {
                id: 4,
                dead: true,
                ..blocker
            },
            ActorSummary {
                id: 5,
                kind: 3,
                ..blocker
            },
            ActorSummary {
                id: 6,
                position: [360, 152, 128],
                ..blocker
            },
        ],
    };
    run.update_actors(&world, target.id);
    let direct = run
        .plan_route(origin, target, 30, 1, None, &mut |_| Ok(()))
        .unwrap();
    assert_eq!(direct.len(), 1);
    let position = [200, 152, 0];
    for (kind, source) in [(1, WalkMode::Single), (2, WalkMode::Route)] {
        world.actors.push(ActorSummary { kind, ..blocker });
        run.update_actors(&world, target.id);
        let leg = RouteLeg {
            origin,
            waypoint: direct[0],
            next: None,
            source,
        };
        let sample = LegSample {
            position,
            source: if source == WalkMode::Single {
                "PositionValidated"
            } else {
                "ClientPositionReported"
            },

            near_endpoint: false,
            stalled: false,
            turn_distance: LEG_TOLERANCE,
        };
        assert!(matches!(
            run.evaluate_position(&leg, target, target, 30, sample).unwrap(),
            Some(LegOutcome::Replan { reason: ReplanReason::ActorBlocking, position: observed, .. }) if observed == position
        ));
        let detour = run
            .plan_route(position, target, 30, 2, None, &mut |_| Ok(()))
            .unwrap();
        assert!(detour.len() > 1);
        let mut start = position;
        for end in detour {
            // Независимая проверка минимальной дистанции на всём отрезке.
            for step in 0..=1000 {
                let distance: f64 = (0..2)
                    .map(|axis| {
                        let offset = f64::from(start[axis] - blocker.position[axis]);
                        let delta = f64::from(end[axis] - start[axis]);
                        (offset + delta * f64::from(step) / 1000.0).powi(2)
                    })
                    .sum();
                assert!(distance >= 32.0 * 32.0 - 1e-8);
            }
            start = end;
        }
        assert!(distance_squared(start, target.position) <= 30 * 30);
        world.actors.pop();
        run.update_actors(&world, target.id);
        assert_eq!(
            run.plan_route(origin, target, 30, 3, None, &mut |_| Ok(()))
                .unwrap(),
            direct
        );
    }
}

#[test]
fn surrounded_character_does_not_get_a_path_through_actors() {
    let mut run = flat_navigation();
    let navigator = run.navigator.as_mut().unwrap();
    let start = [152, 152, 0];
    let goal = [552, 152, 0];
    let ring = [[192, 152, 0], [112, 152, 0], [152, 192, 0], [152, 112, 0]];
    navigator.update_actors(ring.into_iter());
    assert_eq!(
        navigator.route(start, goal, 80).unwrap(),
        Route::Unreachable
    );
    navigator.update_actors(ring.into_iter().skip(1));
    assert!(matches!(
        navigator.route(start, goal, 80).unwrap(),
        Route::Found(_)
    ));
}

#[test]
fn actor_clearance_allows_escape_but_prevents_cutting_the_turn() {
    let mut run = flat_navigation();
    let navigator = run.navigator.as_mut().unwrap();
    let start = [152, 152, 0];
    let end = [312, 152, 0];
    navigator.update_actors([[232, 183, 0]].into_iter());
    assert!(!navigator.can_walk(start, end).unwrap());
    navigator.update_actors([[232, 184, 0]].into_iter());
    assert!(navigator.can_walk(start, end).unwrap());
    navigator.update_actors([[160, 152, 0]].into_iter());
    assert!(!navigator.can_walk(start, end).unwrap());
    assert!(navigator.can_walk(start, [88, 152, 0]).unwrap());
}

#[test]
fn returns_to_the_same_point_do_not_reset_progress() {
    let leg = RouteLeg {
        origin: [0; 3],
        waypoint: [100, 0, 0],
        next: None,
        source: WalkMode::Route,
    };
    let start = Instant::now();
    let mut progress = Progress::new(&leg, start);
    progress.observe([20, 0, 0], leg.waypoint, start);
    let later = start + LEG_STALL;
    progress.observe([20, 0, 0], leg.waypoint, later);
    progress.observe(leg.origin, leg.waypoint, later);
    progress.observe([20, 0, 0], leg.waypoint, later);
    assert_eq!(progress.last_progress, start);
    progress.observe([50, 0, 0], leg.waypoint, later);
    assert_eq!(progress.last_progress, later);
}

#[test]
fn early_turn_requires_clearance_from_the_reported_position() {
    let mut run = flat_navigation();
    let navigator = run.navigator.as_mut().unwrap();
    let position = [152, 152, 0];
    let next = [320, 152, 0];
    assert!(navigator.block_exit(position, next).unwrap());
    let actor = ActorSummary {
        id: 2,
        kind: 2,
        position: [400, 152, 0],
        dead: false,
        attackable: false,
    };
    let leg = RouteLeg {
        origin: [152, 64, 0],
        waypoint: [152, 168, 0],
        next: Some(next),
        source: WalkMode::Route,
    };
    let sample = |position| LegSample {
        position,
        source: "ClientPositionReported",

        near_endpoint: false,
        stalled: false,
        turn_distance: LEG_TOLERANCE,
    };
    assert!(run
        .evaluate_position(&leg, actor, actor, 30, sample(position))
        .unwrap()
        .is_none());
    assert!(matches!(
        run.evaluate_position(&leg, actor, actor, 30, sample([152, 170, 0]))
            .unwrap(),
        Some(LegOutcome::Turn(_))
    ));
}
