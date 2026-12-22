//! Ограничения приёмочного профиля LS и сверка объекта мира между запусками.
use super::characters::{Selection, SlotPolicy};
use crate::release_login::{identity_path, Acceptance};
use std::path::Path;

pub(super) fn slot_policy(case: Acceptance) -> SlotPolicy {
    match case {
        Acceptance::Create => SlotPolicy::CreateIfMissing { required: "Pawn" },
        Acceptance::Recover => SlotPolicy::Recover,
        Acceptance::Existing | Acceptance::Repeat => SlotPolicy::Existing,
    }
}

impl Selection {
    // Вызывается после проверки сервера, сессии и имени в снимке InGame.
    pub(super) fn verify_world_id(
        &self,
        directory: &Path,
        world_id: u32,
        expected: Option<&(String, u32)>,
    ) -> Result<(), String> {
        if world_id == 0 || expected.is_some_and(|(name, id)| *id != world_id || *name != self.name)
        {
            return Err("ERR-IG-022: ID персонажа в мире не подтверждён".into());
        }
        if self.created {
            std::fs::write(
                identity_path(directory)?,
                format!("name={}\nworld_id={world_id}\n", self.name),
            )
            .map_err(|error| format!("ERR-IG-024: не сохранён ID персонажа: {error}"))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::release_login::confirmed_character;

    #[test]
    fn repeat_requires_the_world_id_from_creation_and_never_overwrites_it() {
        let root = crate::run_log::create_run_directory(&std::env::temp_dir(), "world-id").unwrap();
        let attempt = root.join("stage1-login-302");
        let marker = identity_path(&attempt).unwrap();
        for invalid in [
            "77",
            "world_id=120",
            "name=Pawn\nworld_id=120",
            "name=Hero\nworld_id=0",
            "name=Hero\nworld_id=bad",
        ] {
            std::fs::write(&marker, invalid).unwrap();
            assert!(confirmed_character(&attempt).is_err());
        }
        let creation = Selection {
            name: "Hero".into(),
            created: true,
            recovered: true,
        };
        creation.verify_world_id(&attempt, 120, None).unwrap();
        let expected = confirmed_character(&attempt).unwrap();
        assert_eq!(expected, ("Hero".to_string(), 120));

        let mut repeat = Selection {
            name: "Hero".into(),
            created: false,
            recovered: false,
        };
        repeat
            .verify_world_id(&attempt, 120, Some(&expected))
            .unwrap();
        assert!(repeat
            .verify_world_id(&attempt, 77, Some(&expected))
            .is_err());
        repeat.name = "Other".into();
        assert!(repeat
            .verify_world_id(&attempt, 120, Some(&expected))
            .is_err());
        assert_eq!(confirmed_character(&attempt).unwrap(), expected);
        std::fs::remove_dir_all(root).unwrap();
    }
}
