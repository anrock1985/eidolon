//! Из меню доступны только сценарии с реальным игровым запуском.
use super::release_login::Acceptance;
#[cfg(not(windows))]
use super::release_login::{self, LoginMode};
use super::RunLog;
#[cfg(not(windows))]
use std::path::Path;

pub(super) fn catalog() -> String {
    let mut text = String::from("\nЭтап 1 · LS [x10]\nPLAN-0003\n");
    for case in Acceptance::CASES {
        let title = match case {
            Acceptance::Existing => "Вход существующим персонажем · Pawn",
            Acceptance::Create => "Создание при непустом списке · имя нового персонажа",
            Acceptance::Recover => "Восстановление списка · персонаж из 302",
            Acceptance::Repeat => "Повторный вход · персонаж из 302",
        };
        text.push_str(&format!("  {}. {title}\n", case.code()));
    }
    text
}

#[cfg(not(windows))]
pub(super) fn execute(root: &Path, menu: &RunLog, case: Acceptance) -> Result<(), String> {
    menu.record(format_args!(
        "event=plan_selection plan=PLAN-0003 scenario={} mode=live",
        case.code()
    ))?;
    release_login::start(root, menu, LoginMode::Acceptance(case))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stage1::menu_checks;
    use std::fs;

    #[test]
    fn only_live_cases_are_selectable() {
        let text = catalog();
        assert_eq!(
            Acceptance::CASES.map(Acceptance::code),
            ["301", "302", "303", "304"]
        );
        for case in Acceptance::CASES {
            assert_eq!(Acceptance::parse(case.code()), Some(case));
            assert_eq!(text.matches(&format!("  {}. ", case.code())).count(), 1);
        }
        for code in ["307", "308", "309", "313", "501", "0313", ""] {
            assert!(Acceptance::parse(code).is_none());
            assert!(!text.contains(&format!("  {code}. ")));
        }
    }

    #[test]
    fn recorded_decisions_cover_login_selection_and_denial() {
        let root =
            crate::run_log::create_run_directory(&std::env::temp_dir(), "plan-test").unwrap();
        let path = root.join("suite.log");
        let report = RunLog::create(&path).unwrap();
        menu_checks::existing(&report).unwrap();
        menu_checks::create(&report).unwrap();
        menu_checks::lost_reply(&report).unwrap();
        menu_checks::repeat_login(&report).unwrap();
        menu_checks::tie(&report).unwrap();
        menu_checks::reselect(&report).unwrap();
        menu_checks::denied(&report).unwrap();
        assert!(super::super::acceptance_summary::verify(&root, &report).is_err());
        drop(report);
        let text = fs::read_to_string(path).unwrap();
        assert!(text.contains("decision=create_character"));
        assert!(text.contains("decision=refresh_roster"));
        assert!(text.contains("expected_failure stage=Create code=ERR-IG-023"));
        assert!(text.contains("arrival=movement_confirmed target=20"));
        assert!(text.contains("arrival=movement_confirmed target=21"));
        fs::remove_dir_all(root).unwrap();
    }
}
