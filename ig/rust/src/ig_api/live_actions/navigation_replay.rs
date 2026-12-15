use super::tests::flat_navigation;
use super::*;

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
