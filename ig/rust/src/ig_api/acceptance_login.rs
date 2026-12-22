//! Ограничения приёмочного профиля LS и сверка объекта мира между запусками.
use super::characters::{Selection, SlotPolicy};
use crate::release_login::Acceptance;
use std::path::{Path, PathBuf};

pub(super) fn slot_policy(case: Acceptance) -> SlotPolicy {
    match case {
        Acceptance::Create => SlotPolicy::CreateIfMissing {
            required: Acceptance::Existing.character(),
        },
        Acceptance::Recover => SlotPolicy::Recover,
        Acceptance::Existing | Acceptance::Repeat | Acceptance::Npc | Acceptance::Player => {
            SlotPolicy::Existing
        }
    }
}

fn identity_path(directory: &Path) -> Result<PathBuf, String> {
    Ok(directory
        .parent()
        .ok_or("ERR-IG-024: нет каталога журналов")?
        .join(format!("ls-{}.id", Acceptance::Create.character())))
}

pub(super) fn read_world_id(directory: &Path) -> Result<u32, String> {
    // В 0.2.100 файл содержал число из списка. Оно не подтверждает ID мира.
    let value = std::fs::read_to_string(identity_path(directory)?)
        .map_err(|_| "ERR-IG-022: нет подтверждённого ID мира из пункта 302")?;
    value
        .trim()
        .strip_prefix("world_id=")
        .and_then(|id| id.parse().ok())
        .filter(|&id| id != 0)
        .ok_or_else(|| "ERR-IG-022: устаревший или неверный ID мира из пункта 302".into())
}

impl Selection {
    // Вызывается после проверки сервера, сессии и имени в снимке InGame.
    pub(super) fn verify_world_id(
        &self,
        directory: &Path,
        world_id: u32,
        expected: Option<u32>,
    ) -> Result<(), String> {
        if world_id == 0 || expected.is_some_and(|id| id != world_id) {
            return Err("ERR-IG-022: ID персонажа в мире не подтверждён".into());
        }
        if self.created {
            std::fs::write(identity_path(directory)?, format!("world_id={world_id}\n"))
                .map_err(|error| format!("ERR-IG-024: не сохранён ID персонажа: {error}"))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeat_requires_the_world_id_from_creation_and_never_overwrites_it() {
        let root = crate::run_log::create_run_directory(&std::env::temp_dir(), "world-id").unwrap();
        let attempt = root.join("stage1-login-302");
        let marker = identity_path(&attempt).unwrap();
        for invalid in ["77", "world_id=0", "world_id=bad"] {
            std::fs::write(&marker, invalid).unwrap();
            assert!(read_world_id(&attempt).is_err());
        }
        let creation = Selection {
            created: true,
            recovered: true,
        };
        creation.verify_world_id(&attempt, 120, None).unwrap();
        let expected = read_world_id(&attempt).unwrap();
        assert_eq!(expected, 120);

        let repeat = Selection {
            created: false,
            recovered: false,
        };
        repeat
            .verify_world_id(&attempt, 120, Some(expected))
            .unwrap();
        assert!(repeat
            .verify_world_id(&attempt, 77, Some(expected))
            .is_err());
        assert_eq!(read_world_id(&attempt).unwrap(), expected);
        std::fs::remove_dir_all(root).unwrap();
    }
}
