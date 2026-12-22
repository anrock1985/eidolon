//! Тест сопоставляет журналы отдельных запусков. Нельзя создать персонажа
//! повторно ради серии или считать два разных старта одной игровой сессией.
use crate::console::show;
use crate::release_login::Acceptance;
use crate::run_log::RunLog;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    line.split_ascii_whitespace()
        .filter_map(|pair| pair.split_once('='))
        .find_map(|(key, value)| (key == name).then_some(value))
}

struct Proof {
    character: String,
    case: Acceptance,
    world_id: u32,
    client: String,
    agent: String,
    run: String,
    time: u64,
}

fn proof(dir: &Path) -> Option<Proof> {
    let run = dir.file_name()?.to_str()?;
    if !run.starts_with("stage1-login-")
        || !run.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
    {
        return None;
    }
    let startup = fs::read_to_string(dir.join("startup.log")).ok()?;
    let case = Acceptance::parse(field(startup.lines().next()?, "mode")?)?;
    if field(startup.lines().last()?, "result")? != "success" {
        return None;
    }
    let launcher = fs::read_to_string(dir.join("launcher.log")).ok()?;
    let client = launcher
        .lines()
        .find(|line| field(line, "event") == Some("client_checked"))?;
    let character = field(client, "character")?;
    if field(client, "profile")? != "l2cat-ls-x10"
        || field(client, "server_id")? != "1"
        || !case.accepts(character)
        || field(launcher.lines().last()?, "result")? != "success"
    {
        return None;
    }
    let debug = fs::read_to_string(dir.join("debug.log")).ok()?;
    let last = debug.lines().last()?;
    let first = debug.lines().next()?;
    if field(first, "event")? != "run_started"
        || field(first, "eidolon_version")? != env!("CARGO_PKG_VERSION")
        || field(last, "result")? != "success"
        || field(last, "scenario")? != case.code()
    {
        return None;
    }
    let meets = match case {
        Acceptance::Create => {
            field(last, "created")? == "true"
                && field(last, "recovered")? == "true"
                && field(last, "approach")? == "confirmed"
        }
        Acceptance::Recover => {
            field(last, "recovered")? == "true" && field(last, "create_requested")? == "false"
        }
        Acceptance::Repeat => field(last, "create_requested")? == "false",
        Acceptance::Existing => {
            field(last, "created")? == "false" && field(last, "approach")? == "confirmed"
        }
    };
    // У старых журналов character_id взят из списка и может совпадать у всех слотов.
    let verified = debug
        .lines()
        .find(|line| field(line, "event") == Some("verified_character"))?;
    let world_id: u32 = field(verified, "world_id")?.parse().ok()?;
    if world_id == 0 || field(last, "world_id")?.parse::<u32>().ok()? != world_id {
        return None;
    }
    let sha = field(client, "sha256")?;
    if !meets || sha.len() != 64 || !sha.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some(Proof {
        character: character.to_owned(),
        case,
        world_id,
        client: sha.to_owned(),
        agent: field(last, "agent_version")?.to_owned(),
        run: run.to_owned(),
        time: field(last, "utc_ms")?.parse().ok()?,
    })
}

pub(super) fn verify(root: &Path, log: &RunLog) -> Result<(), String> {
    let mut latest = BTreeMap::new();
    for entry in fs::read_dir(root.join("logs")).map_err(|e| format!("ERR-IG-024: {e}"))? {
        let path = entry.map_err(|e| format!("ERR-IG-024: {e}"))?.path();
        if let Some(item) = proof(&path) {
            let code = item.case.code();
            if latest
                .get(code)
                .is_none_or(|old: &Proof| old.time < item.time)
            {
                latest.insert(code, item);
            }
        }
    }
    let mut missing = Vec::new();
    for case in Acceptance::CASES {
        let code = case.code();
        let reference = if case.uses_pawn() { "301" } else { "302" };
        if let Some(item) = latest.get(code) {
            let same_profile = latest
                .get("301")
                .is_some_and(|base| base.client == item.client && base.agent == item.agent);
            let same_character = latest.get(reference).is_some_and(|base| {
                base.character == item.character
                    && base.world_id == item.world_id
                    && (reference != "302" || item.time >= base.time)
            });
            let distinct_characters = reference != "302"
                || latest
                    .get("301")
                    .is_none_or(|pawn| pawn.world_id != item.world_id);
            show(
                log,
                &format!(
                    "Пункт {code} · {} · профиль={same_profile} · персонаж={same_character} · разные персонажи={distinct_characters}\n",
                    item.run
                ),
            )?;
            if same_profile && same_character && distinct_characters {
                continue;
            }
        }
        missing.push(code);
    }
    if !missing.is_empty() {
        return Err(format!(
            "ERR-IG-025: недостаточно совместимых живых результатов: {}",
            missing.join(", ")
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_case(root: &Path, case: Acceptance, id: u32, result: &str, hash: char) {
        let code = case.code();
        let dir = root.join("logs").join(format!("stage1-login-{code}"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("startup.log"),
            format!("event=login_process_requested mode={code}\nresult=success\n"),
        )
        .unwrap();
        fs::write(dir.join("launcher.log"), format!(
            "event=client_checked profile=l2cat-ls-x10 server_id=1 character={} sha256={}\nresult=success\n",
            case.character(), hash.to_string().repeat(64)
        )).unwrap();
        let fields = match case {
            Acceptance::Existing => "created=false approach=confirmed",
            Acceptance::Create => "created=true recovered=true approach=confirmed",
            Acceptance::Recover => "recovered=true create_requested=false",
            Acceptance::Repeat => "create_requested=false",
        };
        fs::write(dir.join("debug.log"), format!(
            "event=run_started eidolon_version={}\nevent=verified_character world_id={id}\nutc_ms={code} result={result} scenario={code} agent_version=0.1.309 world_id={id} {fields}\n",
            env!("CARGO_PKG_VERSION")
        )).unwrap();
    }

    #[test]
    fn summary_requires_matching_identity_profile_and_all_completed_cases() {
        let root = crate::run_log::create_run_directory(&std::env::temp_dir(), "summary").unwrap();
        let log = RunLog::create(&root.join("debug.log")).unwrap();
        for case in Acceptance::CASES {
            let id = if case.character() == "Pawn" { 12 } else { 23 };
            write_case(&root, case, id, "success", 'a');
        }
        verify(&root, &log).unwrap();
        for (id, result, sha) in [
            (23, "cancelled", 'a'),
            (13, "success", 'a'),
            (23, "success", 'b'),
        ] {
            write_case(&root, Acceptance::Repeat, id, result, sha);
            assert!(verify(&root, &log).unwrap_err().ends_with("304"));
        }
        write_case(&root, Acceptance::Repeat, 12, "success", 'a');
        write_case(&root, Acceptance::Repeat, 42, "success", 'a');
        assert!(verify(&root, &log).unwrap_err().ends_with("304"));
        write_case(&root, Acceptance::Repeat, 23, "success", 'a');
        let launcher = root.join("logs/stage1-login-304/launcher.log");
        let saved = fs::read_to_string(&launcher).unwrap();
        fs::write(&launcher, saved.replace("EidolonTest", "Other")).unwrap();
        assert!(verify(&root, &log).unwrap_err().ends_with("304"));
        fs::write(&launcher, saved).unwrap();
        let creation = root.join("logs/stage1-login-302/debug.log");
        let original = fs::read_to_string(&creation).unwrap();
        for invalid in [
            original.replace("created=true", "created=false"),
            original.replace("recovered=true", "recovered=false"),
            original.replace("approach=confirmed", "approach=missing"),
            original.replace("world_id=", "character_id="),
            original.replacen("world_id=23", "world_id=42", 1),
            original.replace("world_id=23", "world_id=0"),
        ] {
            fs::write(&creation, invalid).unwrap();
            assert!(verify(&root, &log).unwrap_err().ends_with("302, 303, 304"));
        }
        fs::write(&creation, original.replace("utc_ms=302", "utc_ms=310")).unwrap();
        assert!(verify(&root, &log).unwrap_err().ends_with("303, 304"));
        for case in [Acceptance::Create, Acceptance::Recover, Acceptance::Repeat] {
            write_case(&root, case, 12, "success", 'a');
        }
        assert!(verify(&root, &log).unwrap_err().ends_with("302, 303, 304"));
        drop(log);
        fs::remove_dir_all(root).unwrap();
    }
}
