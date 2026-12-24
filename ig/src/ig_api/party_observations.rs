//! Числовые наблюдения из SessionEvent::World. Их нельзя использовать как подтверждение команд.
use super::{number, take, INVALID_FRAME};
use std::fmt::Write;

const MAX_ENTRIES: usize = 64;
const ITEM_SIZE: usize = 22;

pub(super) fn record_event(
    revision: u32,
    kind: u16,
    data: &[u8],
    record: &mut impl FnMut(&str) -> Result<(), String>,
) -> Result<(), String> {
    match describe(kind, data) {
        Ok(Some(fields)) => record(&format!(
            "event=panel_observation revision={revision} kind={fields}"
        )),
        Ok(None) => Ok(()),
        Err(_) => record(&format!(
            "event=panel_observation_invalid revision={revision} kind_id={kind} size={}",
            data.len()
        )),
    }
}

fn short(data: &mut &[u8]) -> Result<u16, &'static str> {
    Ok(u16::from_le_bytes(take(data)?))
}

fn describe(kind: u16, mut data: &[u8]) -> Result<Option<String>, &'static str> {
    let line = match kind {
        9 => {
            let id = number(&mut data)?;
            let mut line = format!("Status object_id={id}");
            entries(&mut data, &mut line, 8, |entry| {
                Ok(format!("{}:{}", number(entry)?, number(entry)?))
            })?;
            line
        }
        10 => {
            let attacker = number(&mut data)?;
            let target = number(&mut data)?;
            take::<17>(&mut data)?; // Урон, флаги, позиция.
            let hits = short(&mut data)?;
            if data.len() != usize::from(hits) * 9 {
                return Err(INVALID_FRAME);
            }
            return Ok(Some(format!(
                "Attack attacker_id={attacker} target_id={target} hit_count={hits}"
            )));
        }
        11 | 12 | 31 => {
            let name = match kind {
                11 => "Die",
                12 => "Revive",
                _ => "SkillCanceled",
            };
            format!("{name} object_id={}", number(&mut data)?)
        }
        14 | 15 => {
            let id = number(&mut data)?;
            let line = if kind == 14 {
                format!(
                    "TargetSelected object_id={id} target_id={}",
                    number(&mut data)?
                )
            } else {
                format!("TargetUnselected object_id={id}")
            };
            take::<12>(&mut data)?;
            line
        }
        16 => {
            let id = number(&mut data)?;
            let target = number(&mut data)?;
            let skill = number(&mut data)?;
            let level = number(&mut data)?;
            let hit_time = number(&mut data)?;
            take::<16>(&mut data)?; // Задержка повторного применения и позиция.
            format!("SkillUse object_id={id} target_id={target} skill_id={skill} level={level} hit_time={hit_time}")
        }
        17 | 30 => {
            let id = number(&mut data)?;
            let skill = number(&mut data)?;
            let level = number(&mut data)?;
            let source = format!("object_id={id} skill_id={skill} level={level}");
            if kind == 17 {
                // В Interlude значение failed=false не доказывает успех.
                take::<1>(&mut data)?;
                format!("SkillLaunched {source} target_id={}", number(&mut data)?)
            } else {
                let mut line = format!("SkillLaunchedTargets {source}");
                entries(&mut data, &mut line, 4, |entry| {
                    Ok(number(entry)?.to_string())
                })?;
                line
            }
        }
        20 => {
            let mut line = String::from("InventoryUpdate");
            entries(&mut data, &mut line, ITEM_SIZE + 2, |entry| {
                let change = short(entry)?;
                let id = number(entry)?;
                let item = number(entry)?;
                let count = number(entry)?;
                Ok(format!("{change}:{id}:{item}:{count}"))
            })?;
            line
        }
        21 => {
            let count = short(&mut data)?;
            if data.len() != usize::from(count) * ITEM_SIZE {
                return Err(INVALID_FRAME);
            }
            return Ok(Some(format!("ItemList count={count}")));
        }
        28 => {
            let target = number(&mut data)?;
            take::<2>(&mut data)?;
            format!("OwnTargetSelected target_id={target}")
        }
        29 => String::from("ActionFailed"),
        43 => format!("JoinParty response={}", number(&mut data)?),
        34 => {
            let name = match short(&mut data)? {
                0x00F3 => "EtcStatus",
                0xFE2E => "StorageLimits",
                _ => return Ok(None),
            };
            let mut line = format!("{name} values=");
            for index in 0..7 {
                if index > 0 {
                    line.push(',');
                }
                write!(line, "{}", number(&mut data)?).unwrap();
            }
            line
        }
        _ => return Ok(None),
    };
    if !data.is_empty() {
        return Err(INVALID_FRAME);
    }
    Ok(Some(line))
}

// Проверяем весь размер до записи, ограничиваем только представление длинного списка в журнале.
fn entries(
    data: &mut &[u8],
    line: &mut String,
    width: usize,
    describe_entry: impl Fn(&mut &[u8]) -> Result<String, &'static str>,
) -> Result<(), &'static str> {
    let count = usize::from(short(data)?);
    if data.len() != count * width {
        return Err(INVALID_FRAME);
    }
    write!(line, " count={count} entries=[").unwrap();
    for (index, mut entry) in data.chunks_exact(width).take(MAX_ENTRIES).enumerate() {
        if index > 0 {
            line.push(',');
        }
        line.push_str(&describe_entry(&mut entry)?);
    }
    line.push(']');
    if count > MAX_ENTRIES {
        line.push_str(" truncated=true");
    }
    *data = &[];
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targeted_launch_keeps_empty_lists_and_repeated_targets() {
        let mut data = [1u32, 2, 3]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect::<Vec<_>>();
        data.extend([0, 0]);
        let line = describe(30, &data).unwrap().unwrap();
        assert_eq!(
            line,
            "SkillLaunchedTargets object_id=1 skill_id=2 level=3 count=0 entries=[]"
        );
        data[12] = 3;
        for id in [5u32, 9, 5] {
            data.extend(id.to_le_bytes());
        }
        assert!(describe(30, &data)
            .unwrap()
            .unwrap()
            .ends_with("entries=[5,9,5]"));
        data.pop();
        assert!(describe(30, &data).is_err());
    }

    #[test]
    fn inventory_changes_keep_stack_id_and_type_separate() {
        let mut data = vec![1, 0, 2, 0];
        for value in [19u32, 57, 300] {
            data.extend(value.to_le_bytes());
        }
        data.extend([0; 10]);
        assert_eq!(
            describe(20, &data).unwrap().unwrap(),
            "InventoryUpdate count=1 entries=[2:19:57:300]"
        );
        data.drain(2..4);
        assert_eq!(describe(21, &data).unwrap().unwrap(), "ItemList count=1");
        data.pop();
        assert!(describe(21, &data).is_err());
    }

    #[test]
    fn unknown_and_malformed_events_never_dump_payloads() {
        let mut lines = Vec::new();
        for kind in [18, 19, 32, 99, 31] {
            record_event(5, kind, b"private", &mut |line| {
                lines.push(line.to_string());
                Ok(())
            })
            .unwrap();
        }
        assert_eq!(
            lines,
            ["event=panel_observation_invalid revision=5 kind_id=31 size=7"]
        );
    }

    #[test]
    fn status_output_has_a_bound_and_keeps_zero_values() {
        let mut data = vec![7, 0, 0, 0, 65, 0];
        for attribute in 0u32..65 {
            data.extend(attribute.to_le_bytes());
            data.extend(0u32.to_le_bytes());
        }
        let line = describe(9, &data).unwrap().unwrap();
        assert!(line.contains("count=65 entries=[0:0,1:0,"));
        assert!(line.ends_with("63:0] truncated=true"));
    }

    #[test]
    fn fixed_observations_require_the_exact_payload_and_no_trailing_data() {
        for (kind, size, name) in [
            (10, 27, "Attack"),
            (11, 4, "Die"),
            (12, 4, "Revive"),
            (14, 20, "TargetSelected"),
            (15, 16, "TargetUnselected"),
            (16, 36, "SkillUse"),
            (17, 17, "SkillLaunched"),
            (28, 6, "OwnTargetSelected"),
            (29, 0, "ActionFailed"),
            (31, 4, "SkillCanceled"),
            (43, 4, "JoinParty"),
        ] {
            let mut data = vec![0; size];
            assert!(describe(kind, &data).unwrap().unwrap().starts_with(name));
            data.push(0);
            assert!(describe(kind, &data).is_err());
        }
        for (subtype, name) in [(0x00F3u16, "EtcStatus"), (0xFE2E, "StorageLimits")] {
            let mut data = subtype.to_le_bytes().to_vec();
            data.extend([0; 28]);
            assert_eq!(
                describe(34, &data).unwrap().unwrap(),
                format!("{name} values=0,0,0,0,0,0,0")
            );
            data.pop();
            assert!(describe(34, &data).is_err());
        }
    }
}
