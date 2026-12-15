use super::*;

const EXISTING: &str = include_str!("../../../fixtures/stage1-existing.csv");
const CREATE: &str = include_str!("../../../fixtures/stage1-create.csv");
const ADAPTER: &str = include_str!("../../../fixtures/stage1-adapter.csv");
const WIRE_EXISTING: &str = include_str!("../../../fixtures/stage1-wire-existing.csv");
const WIRE_CREATE: &str = include_str!("../../../fixtures/stage1-wire-create.csv");

#[test]
fn mismatched_binding_stops_before_first_command() {
    let ready = WIRE_EXISTING.lines().nth(2).unwrap();
    for modified in [
        ready.replace("ready,1234", "ready,1235"),
        ready.replace(",4096,", ",0,"),
        ready.replace("0123456789abcdef", "1123456789abcdef"),
        ready.replace(",3,2,", ",2,2,"),
        ready.replace(",3,2,", ",3,1,"),
        "ready".to_string(),
    ] {
        let (result, log) = run(&WIRE_EXISTING.replace(ready, &modified));
        assert!(matches!(result, Err((3, None, Failure("ERR-IG-031", _)))));
        assert!(!log.contains("dispatch session="));
    }
}

#[test]
fn every_required_capability_is_checked_before_login() {
    let ready = WIRE_EXISTING.lines().nth(2).unwrap();
    let (binding, capabilities) = ready.rsplit_once(',').unwrap();
    for missing in capabilities.split(':') {
        let remaining: Vec<_> = capabilities
            .split(':')
            .filter(|cap| *cap != missing)
            .collect();
        let fixture = WIRE_EXISTING.replace(ready, &format!("{binding},{}", remaining.join(":")));
        let (result, log) = run(&fixture);
        assert!(matches!(result, Err((3, None, Failure("ERR-IG-032", _)))));
        assert!(log.contains(&format!("missing_capability={missing}")));
        assert!(!log.contains("decision=login"));
    }
    let extra = WIRE_EXISTING.replace(ready, &format!("{ready}:optional_feature"));
    assert!(run(&extra).0.is_ok());
}

#[test]
fn observes_objects_arriving_before_self_after_selection() {
    let scene = "1700040a000000fbffffff00000000000000002a000000";
    let npc = "1b001614000000a08601000000000028000000fbffffff00000000";
    let fixture = WIRE_EXISTING
        .replace(scene, "SELF_HERE")
        .replace(npc, scene)
        .replace("SELF_HERE", npc)
        .replace("12,tick", "15,tick")
        .replace("12,sent", "15,sent")
        .replace("13,in", "15,in")
        .replace("14,in", "15,in")
        .replace("14,sent", "15,sent");
    let (result, log) = run(&fixture);
    assert!(result.is_ok(), "{result:?}");
    assert!(log.contains("arrival=movement_confirmed target=20"));
}

#[test]
fn current_scene_excludes_old_positions_and_can_wait_for_first_object() {
    let (prefix, _) = WIRE_EXISTING.split_once("8,in,3,2,11").unwrap();
    let empty = format!("{prefix}12,tick\n13,in,3,2,11,game,1b001614000000a08601000000000028000000fbffffff00000000\nout,5,game,140004140000000a000000fbffffff0000000000\n");
    let (_, log) = run(&empty);
    assert!(log.contains("wire_verified action=5"));
    let stale = WIRE_EXISTING.replace("12,tick", "70,tick");
    assert!(!run(&stale).1.contains("decision=select_target"));
}

#[test]
fn fresh_update_of_stationary_target_can_confirm_arrival_after_own_position() {
    let (prefix, _) = WIRE_EXISTING.split_once("15,in,3,2,18").unwrap();
    let fixture = format!("{prefix}70,in,3,2,18,game,1700472a00000024000000fbffffff0000000000000000\n71,in,3,2,19,game,1b001614000000a08601000000000028000000fbffffff00000000\n");
    assert!(run(&fixture).0.is_ok());
}

#[test]
fn interrupted_or_ambiguous_movement_does_not_pass_acceptance() {
    let (prefix, _) = WIRE_EXISTING.split_once("15,in,3,2,18").unwrap();
    for (record, code) in [
        ("15,in,3,2,18,game,1300282a00000024000000fbffffff00000000", "ERR-IG-023"),
        ("15,in,3,2,18,game,17002a2a00000024000000fbffffff0000000000000000", "ERR-IG-022"),
        ("15,sent,3,2,18,client,game,1f000128000000fbffffff000000000a000000fbffffff0000000001000000", "ERR-IG-030"),
    ] {
        let (result, log) = run(&format!("{prefix}{record}\n"));
        assert!(matches!(result, Err((_, _, Failure(actual, _))) if actual == code), "{result:?}");
        assert!(!log.contains("arrival=movement_confirmed"));
    }
}

#[test]
fn rejects_truncated_roster_invalid_utf16_and_excessive_line_without_echo() {
    let start = WIRE_EXISTING.split_once("5,in,3,2,6,game,").unwrap().0;
    for content in ["07001301000000", "0b00130100000000d80000"] {
        assert!(matches!(
            run(&format!("{start}5,in,3,2,6,game,{content}\n")).0,
            Err((_, _, Failure("ERR-IG-026", _)))
        ));
    }
    let (result, log) = run(&format!("{start}{}secret-sentinel\n", "a".repeat(132_000)));
    assert!(matches!(result, Err((_, _, Failure("ERR-IG-021", _)))));
    assert!(!log.contains("secret-sentinel"));
}

#[test]
fn binary_transcripts_verify_both_branches_and_different_nearest_targets() {
    for (fixture, target, actions) in [(WIRE_EXISTING, 20, 6), (WIRE_CREATE, 21, 8)] {
        let (result, log) = run(fixture);
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(log.matches("wire_verified action=").count(), actions);
        assert_eq!(log.matches("service_verified").count(), 3);
        assert!(log.contains(&format!("arrival=movement_confirmed target={target}")));
        assert!(!log.contains("Scout"));
        assert!(!log.contains("fixture"));
        assert!(!log.contains("0100000002000000"));
    }
}

#[test]
fn mismatched_slot_output_or_observed_send_fails_before_success() {
    for marker in ["out,3,game,", "5,sent,3,2,7,3,game,"] {
        let fixture =
            WIRE_EXISTING.replace(&format!("{marker}15000d01"), &format!("{marker}15000d00"));
        assert!(matches!(
            run(&fixture).0,
            Err((_, _, Failure("ERR-IG-028", _)))
        ));
    }
}

#[test]
fn malformed_packet_or_wrong_profile_fails_without_logging_bytes() {
    for (old, new, code) in [
        ("acis409-746", "unknown", "ERR-IG-027"),
        ("1,login,0b0003", "1,game,0b0003", "ERR-IG-027"),
        ("1,login,0b0003", "1,login,ff0003", "ERR-IG-026"),
        ("0b00030100000002000000", "03ef_not_a_secret", "ERR-IG-026"),
        (
            "service,game,070000ea020000",
            "service,game,070000e9020000",
            "ERR-IG-028",
        ),
        (
            "0b00070300000004000000",
            "0b00070400000003000000",
            "ERR-IG-028",
        ),
        (
            "0c0000010102030405060708",
            "0c0000000102030405060708",
            "ERR-IG-022",
        ),
    ] {
        let (result, log) = run(&WIRE_EXISTING.replace(old, new));
        assert!(
            matches!(result, Err((_, _, Failure(actual, _))) if actual == code),
            "{result:?}"
        );
        assert!(!log.contains("not_a_secret"));
    }
}

#[test]
fn stale_generation_is_filtered_before_decoding() {
    let fixture = WIRE_EXISTING.replace("1,in,3,2,1,", "0,in,3,1,1,game,badhex\n1,in,3,2,1,");
    let (result, log) = run(&fixture);
    assert!(result.is_ok());
    assert!(log.contains("foreign_session_or_generation"));
    assert!(!log.contains("badhex"));
}

#[test]
fn ambiguous_roster_full_roster_and_wrong_self_identity_stop_selection() {
    let scout = "530063006f0075007400";
    let other = "4f007400680065007200";
    for fixture in [
        WIRE_EXISTING.replace(other, scout),
        WIRE_CREATE.replace("Scout,7,5", "Scout,1,5"),
        WIRE_EXISTING.replace(
            "130015530063006f007500740000002a",
            "130015530063006f007500740000002b",
        ),
        WIRE_EXISTING.replace("000000002a000000\n8,in", "000000002b000000\n8,in"),
    ] {
        let (result, log) = run(&fixture);
        assert!(
            matches!(result, Err((_, _, Failure("ERR-IG-022", _)))),
            "{result:?}"
        );
        assert!(!log.contains("decision=move"));
    }
}

#[test]
fn stale_target_blocks_movement_and_stale_arrival_is_not_success() {
    let fixture = WIRE_EXISTING.replace("14,in,3,2,16", "70,in,3,2,16");
    assert!(matches!(
        run(&fixture).0,
        Err((_, Some(Stage::Target(20)), Failure("ERR-IG-025", _)))
    ));
    let (prefix, _) = WIRE_EXISTING.split_once("15,in,3,2,18").unwrap();
    let (result, log) = run(&format!(
        "{prefix}80,in,3,2,18,game,1700472a00000024000000fbffffff0000000000000000\n114,tick\n"
    ));
    assert!(matches!(
        result,
        Err((_, Some(Stage::Approach { .. }), Failure("ERR-IG-025", _)))
    ));
    assert!(!log.contains("arrival=movement_confirmed"));
}

#[test]
fn fresh_stationary_observations_and_absent_observations_have_different_errors() {
    let (prefix, _) = WIRE_EXISTING.split_once("15,in,3,2,18").unwrap();
    let stationary =
        format!("{prefix}34,in,3,2,18,game,1700472a0000000a000000fbffffff0000000000000000\n");
    assert!(matches!(
        run(&stationary).0,
        Err((_, _, Failure("ERR-IG-029", _)))
    ));
    assert!(matches!(
        run(&format!("{prefix}114,tick\n")).0,
        Err((_, _, Failure("ERR-IG-025", _)))
    ));
}

#[test]
fn missing_observed_send_is_detected_even_after_arrival() {
    let fixture = WIRE_EXISTING
        .lines()
        .filter(|line| !line.starts_with("14,sent"))
        .collect::<Vec<_>>()
        .join("\n")
        .replace("15,in,3,2,18", "15,in,3,2,17");
    let (result, log) = run(&fixture);
    assert!(log.contains("arrival=movement_confirmed"));
    assert!(matches!(
        result,
        Err((_, Some(Stage::Complete), Failure("ERR-IG-028", _)))
    ));
}

#[test]
fn denied_creation_preserves_the_server_reason_without_retrying() {
    let fixture = WIRE_CREATE.replace("07001901000000", "07001a04000000");
    let (result, log) = run(&fixture);
    assert!(matches!(
        result,
        Err((_, Some(Stage::Create), Failure("ERR-IG-022", _)))
    ));
    assert!(log.contains("server_reason=4"));
    assert_eq!(log.matches("decision=create_character").count(), 1);
}

fn run(fixture: &str) -> (Result<(), ReplayFailure>, String) {
    let mut log = Journal {
        output: Vec::new(),
        start: Instant::now(),
    };
    let result = play(fixture.as_bytes(), &mut log).unwrap();
    (result, String::from_utf8(log.output).unwrap())
}

#[test]
fn confirms_nearest_npc_and_ignores_items_self_and_foreign_confirmation() {
    let (result, log) = run(EXISTING);
    assert!(result.is_ok());
    assert!(!log.contains("decision=create_character"));
    assert!(log.contains("decision=select_target id=20"));
    assert!(!log.contains("decision=select_target id=11"));
    assert!(!log.contains("decision=select_target id=100"));
    assert_eq!(log.matches("decision=move").count(), 1);
    let confirmation = log.find("observation=Target { actor: 100").unwrap();
    assert!(log.find("decision=move").unwrap() > confirmation);
    assert!(log.contains("arrival=movement_confirmed target=20"));
}

#[test]
fn creates_once_and_adjusts_destination_when_player_moves() {
    let (result, log) = run(CREATE);
    assert!(result.is_ok());
    assert_eq!(log.matches("decision=create_character id=7").count(), 1);
    assert!(
        log.find("decision=refresh_roster").unwrap()
            < log.find("decision=select_character").unwrap()
    );
    assert!(log.contains("decision=select_target id=21"));
    assert!(log.contains("decision=move target=21 destination=[45, 0, 0]"));
}

#[test]
fn does_not_repeat_creation_when_response_is_lost() {
    let (prefix, _) = CREATE.split_once("created\n").unwrap();
    let (result, log) = run(&format!("{prefix}disconnect\n"));
    assert!(matches!(
        result,
        Err((_, Some(Stage::Create), Failure("ERR-IG-023", _)))
    ));
    assert_eq!(log.matches("decision=create_character").count(), 1);
    assert!(!log.contains("decision=select_character"));
}

#[test]
fn distance_ties_select_smaller_id_and_lost_target_requires_fresh_scene() {
    let fixture = EXISTING.replace(
        "object,21,player,60,0,0\nobject,20,npc,40,0,0\nscene_ready\ntarget,999,20\ntarget,100,20\nposition,100,35,0,0",
        "object,21,player,40,0,0\nobject,20,npc,40,0,0\nscene_ready\nremoved,20\nscene_ready\nobject,21,player,40,0,0\nscene_ready\ntarget,100,21\nposition,100,35,0,0",
    );
    let (result, log) = run(&fixture);
    assert!(result.is_ok());
    let first = log.find("decision=select_target id=20").unwrap();
    let second = log.find("decision=select_target id=21").unwrap();
    let fresh = log.rfind("observation=SceneReady").unwrap();
    assert!(first < fresh && fresh < second);
}

#[test]
fn target_moving_into_radius_does_not_prove_own_movement() {
    let fixture = EXISTING.replace(
        "position,100,35,0,0",
        "object,20,npc,5,0,0\nposition,100,0,0,0\ntimeout",
    );
    let (result, log) = run(&fixture);
    assert!(matches!(
        result,
        Err((_, Some(Stage::Approach { .. }), Failure("ERR-IG-025", _)))
    ));
    assert!(!log.contains("arrival=movement_confirmed"));
}

#[test]
fn does_not_echo_unrecognized_input_into_log() {
    let (result, log) = run("stage1-v1,2,7,true,10,1\npassword=synthetic_secret\n");
    assert!(matches!(
        result,
        Err((2, Some(Stage::Login), Failure("ERR-IG-021", _)))
    ));
    assert!(!log.contains("synthetic_secret"));
}

#[test]
fn adapter_checks_every_command_and_routes_replies_by_session_and_generation() {
    let (result, log) = run(ADAPTER);
    assert!(result.is_ok());
    assert_eq!(log.matches("adapter_verified action=").count(), 6);
    assert_eq!(log.matches("outcome=Confirmed").count(), 6);
    assert_eq!(
        log.matches("delivery=foreign_session_or_generation")
            .count(),
        2
    );
    assert_eq!(log.matches("delivery=late_receipt").count(), 2);
    assert_eq!(log.matches("delivery=duplicate_observation").count(), 1);
    let confirmation = log
        .find("sequence=10 observation=Target { actor: 100")
        .unwrap();
    assert!(log.find("decision=move").unwrap() > confirmation);
}

#[test]
fn receipt_and_foreign_events_cannot_extend_the_deadline() {
    let (prefix, _) = ADAPTER.split_once("14,event").unwrap();
    let (result, log) = run(&format!("{prefix}108,tick\n109,tick\n"));
    assert!(matches!(
        result,
        Err((_, Some(Stage::Target(20)), Failure("ERR-IG-025", _)))
    ));
    assert!(!log.contains("decision=move"));
    assert_eq!(log.matches("action=5 outcome=Unknown").count(), 1);
}

#[test]
fn missing_observation_fails_current_action_without_dispatching_the_next() {
    let fixture = ADAPTER.replace("14,event,3,2,10", "14,event,3,2,11");
    let (result, log) = run(&fixture);
    assert!(matches!(
        result,
        Err((_, Some(Stage::Target(20)), Failure("ERR-IG-023", _)))
    ));
    assert!(!log.contains("decision=move"));
}

#[test]
fn verifies_destination_and_rejects_an_unchecked_command() {
    for fixture in [
        ADAPTER.replace("expect,6,move,20,40,0,0", "expect,6,move,20,41,0,0"),
        ADAPTER.replace("expect,6,move,20,40,0,0\n", ""),
    ] {
        assert!(matches!(
            run(&fixture).0,
            Err((_, _, Failure("ERR-IG-021", _)))
        ));
    }
}

#[test]
fn rejected_action_does_not_consume_a_later_observation() {
    let fixture = ADAPTER.replace("10,ack,3,2,5,ok", "10,ack,3,2,5,reject");
    let (result, log) = run(&fixture);
    assert!(matches!(
        result,
        Err((_, Some(Stage::Target(20)), Failure("ERR-IG-022", _)))
    ));
    assert!(log.contains("action=5 outcome=Failed"));
    assert!(!log.contains("decision=move"));
}

#[test]
fn cannot_confirm_approach_with_receipt_only() {
    let (prefix, _) = ADAPTER.split_once("16,event").unwrap();
    let fixture = format!("{prefix}16,ack,3,2,6,ok\n114,tick\n");
    let (result, log) = run(&fixture);
    assert!(matches!(
        result,
        Err((_, Some(Stage::Approach { .. }), Failure("ERR-IG-025", _)))
    ));
    assert!(!log.contains("arrival=movement_confirmed"));
}

#[test]
fn interleaved_sessions_keep_independent_state_with_identical_action_ids() {
    let config = || {
        parse_profile("stage1-v2,2,7,true,10,1,1,1,100")
            .unwrap()
            .profile
    };
    let first = SessionKey {
        id: 1,
        generation: 1,
    };
    let second = SessionKey {
        id: 2,
        generation: 1,
    };
    let (mut left, _) = Session::start(config(), first, Some(100));
    let (mut right, _) = Session::start(config(), second, Some(100));
    let login = || {
        Input::Delivery(
            first,
            Delivery::Game {
                sequence: 1,
                event: Event::LoginOk,
            },
        )
    };
    right.handle(1, login()).unwrap();
    left.handle(1, login()).unwrap();
    assert_eq!(left.stage(), Stage::Servers);
    assert_eq!(right.stage(), Stage::Login);
    let reject = Input::Delivery(
        second,
        Delivery::Receipt {
            action: 1,
            accepted: false,
        },
    );
    assert!(right.handle(2, reject).is_err());
    assert!(right.handle(3, Input::Tick).is_err());
    let servers = Input::Delivery(
        first,
        Delivery::Game {
            sequence: 2,
            event: Event::Servers(vec![2]),
        },
    );
    let action = left.handle(3, servers).unwrap().action.unwrap();
    assert_eq!(action.key, first);
    assert_eq!(action.id, 2);
    assert_eq!(action.decision, Decision::SelectServer(2));
}

#[test]
fn duplicate_or_foreign_receipt_cannot_repeat_character_creation() {
    let fixture = "stage1-v2,2,7,true,10,1,3,2,100\n\
        expect,1,login\n1,event,3,2,1,login_ok\n2,event,3,2,2,servers,2\n\
        expect,2,select_server,2\n3,event,3,2,3,server_ready,2\n4,event,3,2,4,roster,true\n\
        expect,3,create_character,7\n5,ack,3,2,3,ok\n6,ack,3,2,3,ok\n7,ack,3,1,3,reject\n\
        8,event,3,2,5,disconnect\n";
    let (result, log) = run(fixture);
    assert!(matches!(
        result,
        Err((_, Some(Stage::Create), Failure("ERR-IG-023", _)))
    ));
    assert_eq!(log.matches("decision=create_character").count(), 1);
    assert_eq!(log.matches("action=3 outcome=Unknown").count(), 1);
}
