//! Короткие записи для проверки отдельных решений без Windows и игрового клиента.
//! В формате v2 каждая команда должна совпасть с ближайшей строкой expect.
use super::scenario::{Stage, LOST, REJECTED};
use super::{play, Journal};
use crate::run_log::RunLog;
use std::time::Instant;

const LOGIN: &str = "stage1-v2,2,7,true,10,1,3,2,100
expect,1,login
1,event,3,2,1,login_ok
2,event,3,2,2,servers,2
expect,2,select_server,2
3,event,3,2,3,server_ready,2";

const EXISTING: &str = "4,event,3,2,4,roster,false,8,7
expect,3,select_character,7
5,event,3,2,5,character_selected,7
expect,4,enter_world
6,event,3,2,6,world,7,100,0,0,0";

const CREATE: &str = "4,event,3,2,4,roster,true,8
expect,3,create_character,7";

const CREATED: &str = "5,event,3,2,5,created
expect,4,refresh_roster
6,event,3,2,6,roster,false,8,7
expect,5,select_character,7
7,event,3,2,7,character_selected,7
expect,6,enter_world
8,event,3,2,8,world,7,100,0,0,0
9,event,3,2,9,object,21,player,40,0,0
10,event,3,2,10,scene_ready
expect,7,select_target,21
11,event,3,2,11,target,100,21
expect,8,move,21,40,0,0
12,event,3,2,12,position,100,35,0,0";

const NPC: &str = "7,event,3,2,7,object,21,player,60,0,0
8,event,3,2,8,object,20,npc,40,0,0
9,event,3,2,9,scene_ready
expect,5,select_target,20
10,event,3,2,10,target,100,20
expect,6,move,20,40,0,0
11,event,3,2,11,position,100,35,0,0";

const PLAYER: &str = "7,event,3,2,7,object,20,npc,60,0,0
8,event,3,2,8,object,21,player,40,0,0
9,event,3,2,9,scene_ready
expect,5,select_target,21
10,event,3,2,10,target,100,21
expect,6,move,21,40,0,0
11,event,3,2,11,position,100,35,0,0";

const TIE: &str = "7,event,3,2,7,scene_ready
8,event,3,2,8,object,21,player,40,0,0
9,event,3,2,9,object,20,npc,40,0,0
10,event,3,2,10,scene_ready
expect,5,select_target,20
11,event,3,2,11,target,100,20
expect,6,move,20,40,0,0
12,event,3,2,12,position,100,35,0,0";

const RESELECT: &str = "7,event,3,2,7,object,20,npc,40,0,0
8,event,3,2,8,scene_ready
expect,5,select_target,20
9,event,3,2,9,removed,20
10,event,3,2,10,object,21,player,40,0,0
11,event,3,2,11,scene_ready
expect,6,select_target,21
12,event,3,2,12,target,100,21
expect,7,move,21,40,0,0
13,event,3,2,13,object,21,player,55,0,0
expect,8,move,21,55,0,0
14,event,3,2,14,position,100,50,0,0";

fn check(
    log: &RunLog,
    parts: &[&str],
    expected_error: Option<(Stage, &str)>,
) -> Result<(), String> {
    let recording = parts.join("\n");
    let mut journal = Journal {
        output: Vec::new(),
        start: Instant::now(),
    };
    let outcome = play(recording.as_bytes(), &mut journal).map_err(|error| error.to_string())?;
    for line in String::from_utf8_lossy(&journal.output).lines() {
        log.record(line)?;
    }
    match (outcome, expected_error) {
        (Ok(()), None) => Ok(()),
        (Err((line, Some(stage), failure)), Some(expected))
            if (stage, failure.0) == expected && line == recording.lines().count() =>
        {
            log.record(format_args!(
                "expected_failure stage={stage:?} code={}",
                failure.0
            ))
        }
        (Err((line, stage, failure)), _) => Err(format!(
            "{}: строка {line}, стадия {stage:?} — {}",
            failure.0, failure.1
        )),
        (Ok(()), Some((stage, code))) => Err(format!("Ожидался отказ {code} на стадии {stage:?}")),
    }
}

pub(crate) fn existing(log: &RunLog) -> Result<(), String> {
    check(
        log,
        &[include_str!("../../../fixtures/stage1-adapter.csv")],
        None,
    )
}

pub(crate) fn create(log: &RunLog) -> Result<(), String> {
    check(log, &[LOGIN, CREATE, CREATED], None)
}

pub(crate) fn lost_reply(log: &RunLog) -> Result<(), String> {
    check(
        log,
        &[LOGIN, CREATE, "5,event,3,2,5,disconnect"],
        Some((Stage::Create, LOST.0)),
    )?;
    log.record("event=restart source=fixture roster=restored")?;
    npc(log)
}

pub(crate) fn repeat_login(log: &RunLog) -> Result<(), String> {
    create(log)?;
    log.record("event=restart source=fixture roster=after_creation")?;
    npc(log)
}

pub(crate) fn npc(log: &RunLog) -> Result<(), String> {
    check(log, &[LOGIN, EXISTING, NPC], None)
}

pub(crate) fn player(log: &RunLog) -> Result<(), String> {
    check(log, &[LOGIN, EXISTING, PLAYER], None)
}

pub(crate) fn tie(log: &RunLog) -> Result<(), String> {
    check(log, &[LOGIN, EXISTING, TIE], None)
}

pub(crate) fn reselect(log: &RunLog) -> Result<(), String> {
    check(log, &[LOGIN, EXISTING, RESELECT], None)
}

pub(crate) fn denied(log: &RunLog) -> Result<(), String> {
    check(
        log,
        &["stage1-v2,2,7,true,10,1,3,2,100\nexpect,1,login\n1,event,3,2,1,rejected"],
        Some((Stage::Login, REJECTED.0)),
    )?;
    check(
        log,
        &[LOGIN, "4,event,3,2,4,roster,false,8"],
        Some((Stage::Roster, "ERR-IG-022")),
    )
}

#[test]
fn expected_denial_requires_the_right_stage_and_the_last_event() {
    let root = crate::run_log::create_run_directory(&std::env::temp_dir(), "denial").unwrap();
    let log = RunLog::create(&root.join("debug.log")).unwrap();
    let full = "4,event,3,2,4,roster,false,8";
    let denied = Some((Stage::Roster, "ERR-IG-022"));
    assert!(check(&log, &[LOGIN, full], Some((Stage::Login, "ERR-IG-022"))).is_err());
    assert!(check(&log, &[LOGIN, full, "5,event,3,2,5,disconnect"], denied).is_err());
    assert!(check(&log, &[LOGIN, EXISTING, NPC], denied).is_err());
    assert!(check(&log, &[LOGIN, EXISTING, "7,event,3,2,7,scene_ready"], None).is_err());
    drop(log);
    std::fs::remove_dir_all(root).unwrap();
}
