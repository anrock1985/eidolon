//! Каталог проверок планов. Отсутствие обработчика не считается успехом.
use super::{fallback_logs, open_attempt, show, RunLog};
#[cfg(feature = "standalone")]
use std::io::BufRead;
use std::path::Path;

type ScenarioCheck = fn(&RunLog) -> Result<(), String>;

#[derive(Clone, Copy)]
pub(super) struct Scenario {
    code: &'static str,
    plan: &'static str,
    title: &'static str,
    expected: &'static str,
    check: Option<ScenarioCheck>,
}

const SCENARIOS: &[Scenario] = &[
    Scenario {
        code: "301",
        plan: "PLAN-0003",
        title: "Вход существующим персонажем",
        expected: "Выбран персонаж профиля. Создание не запрашивалось.",
        check: None,
    },
    Scenario {
        code: "302",
        plan: "PLAN-0003",
        title: "Создание при непустом списке",
        expected: "Создан один персонаж. После обновления списка выбран его ID в той же сессии.",
        check: None,
    },
    Scenario {
        code: "303",
        plan: "PLAN-0003",
        title: "Потеря ответа на записи и восстановление списка",
        expected: "Список восстановлен до следующего решения. Повторного создания вслепую нет.",
        check: None,
    },
    Scenario {
        code: "304",
        plan: "PLAN-0003",
        title: "Повторный вход",
        expected: "При втором запуске выбран прежний ID. Дубликат не создан.",
        check: None,
    },
    Scenario {
        code: "305",
        plan: "PLAN-0003",
        title: "Подход к ближайшему NPC",
        expected: "Выбор NPC и прибытие в радиус из-за его пределов подтверждены сервером.",
        check: None,
    },
    Scenario {
        code: "306",
        plan: "PLAN-0003",
        title: "Подход к ближайшему игроку",
        expected: "Выбран ближайший другой игрок. Сервер подтвердил движение и итоговую позицию.",
        check: None,
    },
    Scenario {
        code: "307",
        plan: "PLAN-0003",
        title: "Пустая сцена и равные расстояния",
        expected:
            "Без кандидатов сохраняется ожидание. При равенстве расстояний выбран меньший ID.",
        check: None,
    },
    Scenario {
        code: "308",
        plan: "PLAN-0003",
        title: "Цель исчезла или переместилась",
        expected: "Устаревшее решение отменено. Повторный выбор ограничен, ложного прибытия нет.",
        check: None,
    },
    Scenario {
        code: "309",
        plan: "PLAN-0003",
        title: "Отказ входа или нет свободного слота",
        expected: "Записаны стадия и причина отказа. Последующие действия не выполнялись.",
        check: None,
    },
    Scenario {
        code: "310",
        plan: "PLAN-0003",
        title: "Обход стены через проход",
        expected: "Путь проходит через доступный проход. Прибытие подтверждено.",
        check: None,
    },
    Scenario {
        code: "311",
        plan: "PLAN-0003",
        title: "Непроходимая стена и застревание",
        expected: "Отсутствие прогресса обнаружено. После ограниченных попыток зафиксирован отказ.",
        check: None,
    },
    Scenario {
        code: "312",
        plan: "PLAN-0003",
        title: "Нет геоданных",
        expected: "Проверка остановлена до движения с кодом ERR-IG-034.",
        check: None,
    },
    #[cfg(not(feature = "standalone"))]
    Scenario {
        code: "313",
        plan: "PLAN-0003",
        title: "Все записи 301–309 и сверка живых прогонов",
        expected: "Обе ветки входа, повторный вход, отказы и подход к NPC и игроку проверены.",
        check: None,
    },
    Scenario {
        code: "501",
        plan: "PLAN-0005",
        title: "Переподключение двух сессий",
        expected: "Старый ответ отброшен. Новое событие принято, цель второй сессии сохранена.",
        check: None,
    },
    Scenario {
        code: "502",
        plan: "PLAN-0005",
        title: "Потеря событий и восстановление",
        expected: "До восстановления состояния зависящие от него решения приостановлены.",
        check: None,
    },
    Scenario {
        code: "503",
        plan: "PLAN-0005",
        title: "Перегрузка одной сессии",
        expected: "Очередь ограничена, в соседней сессии сохраняются порядок событий и отклик.",
        check: None,
    },
    Scenario {
        code: "504",
        plan: "PLAN-0005",
        title: "Устаревший расчёт пути",
        expected: "Результат расчёта для предыдущей цели или поколения отброшен.",
        check: None,
    },
    Scenario {
        code: "505",
        plan: "PLAN-0005",
        title: "Отказ журнала",
        expected:
            "Обязательная запись не прошла. Попытка не засчитана, причина доступна оператору.",
        check: None,
    },
    Scenario {
        code: "601",
        plan: "PLAN-0006",
        title: "IG из панели управления",
        expected: "Один запуск из панели, шаг и выбор ближайшей цели подтверждены наблюдениями.",
        check: None,
    },
    Scenario {
        code: "602",
        plan: "PLAN-0006",
        title: "Производительность IG",
        expected: "На одном стенде собраны отдельные результаты времени отклика, CPU и памяти.",
        check: None,
    },
    Scenario {
        code: "701",
        plan: "PLAN-0007",
        title: "OOG без игрового клиента",
        expected: "На выделенном стенде состояние самостоятельной сессии совпадает с панелью.",
        check: None,
    },
    Scenario {
        code: "702",
        plan: "PLAN-0007",
        title: "Производительность OOG",
        expected: "Для одинакового сценария получены независимые замеры задержек и ресурсов.",
        check: None,
    },
];

#[cfg(feature = "standalone")]
fn scenarios() -> impl Iterator<Item = Scenario> {
    SCENARIOS.iter().copied()
}

#[cfg(not(feature = "standalone"))]
fn scenarios() -> impl Iterator<Item = Scenario> {
    use crate::stage1::menu_checks;

    SCENARIOS.iter().copied().filter_map(|mut item| {
        item.check = Some(match item.code {
            "301" => menu_checks::existing,
            "302" => menu_checks::create,
            "303" => menu_checks::lost_reply,
            "304" => menu_checks::repeat_login,
            "305" => menu_checks::npc,
            "306" => menu_checks::player,
            "307" => menu_checks::tie,
            "308" => menu_checks::reselect,
            "309" => menu_checks::denied,
            "313" => suite,
            _ => return None,
        });
        Some(item)
    })
}

#[cfg(not(feature = "standalone"))]
fn suite(log: &RunLog) -> Result<(), String> {
    for item in scenarios().filter(|item| item.code != "313") {
        log.record(format_args!("event=case_started scenario={}", item.code))?;
        let check = item.check.ok_or("Нет обработчика проверки")?;
        if let Err(error) = check(log) {
            log.record(format_args!(
                "event=case_finished scenario={} result=FAIL",
                item.code
            ))?;
            return Err(format!("Сценарий {}: {error}", item.code));
        }
        log.record(format_args!(
            "event=case_finished scenario={} result=PASS",
            item.code
        ))?;
    }
    Ok(())
}

pub(super) fn find(code: &str) -> Option<Scenario> {
    scenarios().find(|item| item.code == code)
}

pub(super) fn catalog() -> String {
    #[cfg(feature = "standalone")]
    let mut text = String::from("\nПроверки планов Eidolon\n");
    #[cfg(not(feature = "standalone"))]
    let mut text = String::from("\nЭтап 1 · LS [x10]");
    let mut group = "";
    for item in scenarios() {
        if group != item.plan {
            group = item.plan;
            text.push_str(&format!("\n{group}\n"));
        }
        #[cfg(feature = "standalone")]
        let label = if item.check.is_none() {
            " [заготовка]"
        } else {
            ""
        };
        #[cfg(not(feature = "standalone"))]
        let label = match super::release_login::Acceptance::parse(item.code) {
            Some(super::release_login::Acceptance::Create) => " [ИГРА · создаёт EidolonTest]",
            Some(case) if case.character() == "Pawn" => " [ИГРА · Pawn]",
            Some(_) => " [ИГРА · EidolonTest]",
            None if item.code == "313" => " [журналы]",
            None => " [запись]",
        };
        text.push_str(&format!("  {}. {}{label}\n", item.code, item.title));
    }
    #[cfg(feature = "standalone")]
    text.push_str("\n0. В главное меню\nВыберите номер и нажмите Enter: ");
    text
}

#[cfg(feature = "standalone")]
pub(super) fn select(
    root: &Path,
    menu: &RunLog,
    launch_id: &str,
    mut input: impl BufRead,
) -> Result<(), String> {
    show(menu, &catalog())?;
    let mut line = String::new();
    loop {
        line.clear();
        if input
            .read_line(&mut line)
            .map_err(|error| error.to_string())?
            == 0
            || line.trim() == "0"
        {
            return menu.record("event=plan_menu_closed");
        }
        let Some(item) = find(line.trim()) else {
            menu.record("event=plan_selection action=invalid")?;
            show(menu, "Неизвестный номер. Повторите выбор или введите 0: ")?;
            continue;
        };
        run(root, menu, launch_id, item)?;
        show(
            menu,
            "\nВведите другой номер или 0 для выхода в главное меню: ",
        )?;
    }
}

#[cfg(not(feature = "standalone"))]
pub(super) fn execute(
    root: &Path,
    menu: &RunLog,
    launch_id: &str,
    item: Scenario,
) -> Result<(), String> {
    use super::{release_login, LoginMode};
    run(root, menu, launch_id, item)?;
    if let Some(case) = release_login::Acceptance::parse(item.code) {
        show(
            menu,
            "Начинается отдельная проверка в игре. Её итог — в журнале живого запуска.\n",
        )?;
        menu.record(format_args!(
            "event=plan_selection plan={} scenario={} mode=live",
            item.plan, item.code
        ))?;
        release_login::start(root, menu, LoginMode::Acceptance(case))?;
    }
    Ok(())
}

fn run(root: &Path, menu: &RunLog, launch_id: &str, item: Scenario) -> Result<(), String> {
    menu.record(format_args!(
        "event=plan_selection plan={} scenario={} mode=offline",
        item.plan, item.code
    ))?;
    let mode = format!("plan-{}", item.code);
    let (directory, log) = open_attempt(
        &root.join("logs"),
        fallback_logs().as_deref(),
        &mode,
        "debug.log",
    )?;
    let source = if item.code == "313" {
        "offline_and_logs"
    } else {
        "offline"
    };
    log.record(format_args!(
        "event=plan_started launch_id={launch_id} plan={} scenario={} mode={source} version={}",
        item.plan,
        item.code,
        env!("CARGO_PKG_VERSION")
    ))?;
    log.record(format_args!(
        "title={:?} expected={:?}",
        item.title, item.expected
    ))?;
    show(
        menu,
        &format!(
            "\n{} / {} — {}\nКритерий на записи: {}\nЖурналы: {}\n",
            item.plan,
            item.code,
            item.title,
            item.expected,
            directory.display()
        ),
    )?;

    let outcome = item.check.map(|check| check(&log));
    #[cfg(not(feature = "standalone"))]
    let outcome = if item.code == "313" && matches!(outcome, Some(Ok(()))) {
        Some(super::acceptance_summary::verify(root, &log))
    } else {
        outcome
    };
    let (result, message) = match outcome {
        None => (
            "NOT_IMPLEMENTED",
            "Проверка ещё не реализована. Критерий не оценивался.".to_owned(),
        ),
        Some(Ok(())) if item.code == "313" => (
            "PASS",
            "Проверены записи и подтверждения живых запусков 301–306.".to_owned(),
        ),
        Some(Ok(())) => (
            "PASS",
            "Проверка на записи пройдена. Игра не запускалась.".to_owned(),
        ),
        Some(Err(error)) => ("FAIL", error),
    };
    log.finish(format_args!(
        "event=plan_finished result={result} message={message:?}"
    ))?;
    menu.record(format_args!(
        "event=scenario_finished plan={} scenario={} mode={source} result={result}",
        item.plan, item.code
    ))?;
    show(menu, &format!("{result} — {message}\n"))?;
    if result == "FAIL" {
        return Err(format!("Проверка {} на записи не прошла", item.code));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn catalog_has_unique_selectable_codes() {
        let mut codes = std::collections::HashSet::new();
        for item in scenarios() {
            assert!(codes.insert(item.code));
            assert_ne!(item.code, "0");
            assert!(!item.expected.is_empty());
            assert!(catalog().contains(&format!("{}. {}", item.code, item.title)));
        }
    }

    #[cfg(feature = "standalone")]
    #[test]
    fn missing_check_preserves_attempts_and_never_reports_success() {
        let root =
            crate::run_log::create_run_directory(&std::env::temp_dir(), "plan-test").unwrap();
        let path = root.join("menu.log");
        let menu = RunLog::create(&path).unwrap();
        let item = SCENARIOS.iter().find(|item| item.check.is_none()).unwrap();
        let input = format!("private-input\n{}\n{}\n0\n", item.code, item.code);
        select(&root, &menu, "menu-test", input.as_bytes()).unwrap();
        drop(menu);
        let transcript = fs::read_to_string(path).unwrap();
        assert!(!transcript.contains("private-input"));
        assert!(!transcript.contains("result=success"));
        assert_eq!(transcript.matches("result=NOT_IMPLEMENTED").count(), 2);
        let attempts = fs::read_dir(root.join("logs"))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(attempts.len(), 2);
        for attempt in attempts {
            let text = fs::read_to_string(attempt.path().join("debug.log")).unwrap();
            assert!(text.contains("launch_id=menu-test"));
            assert!(text.contains(item.plan));
            assert!(text.contains("result=NOT_IMPLEMENTED"));
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(not(feature = "standalone"))]
    #[test]
    fn stage_one_selection_runs_offline_and_preserves_every_attempt() {
        let root =
            crate::run_log::create_run_directory(&std::env::temp_dir(), "plan-test").unwrap();
        let menu = RunLog::create(&root.join("menu.log")).unwrap();
        assert_eq!(
            scenarios().map(|item| item.code).collect::<Vec<_>>(),
            ["301", "302", "303", "304", "305", "306", "307", "308", "309", "313"]
        );
        for invalid in ["3", "99", "310", "501", "0313", ""] {
            assert!(find(invalid).is_none());
        }
        for code in ["302", "302"] {
            run(&root, &menu, "menu-test", find(code).unwrap()).unwrap();
        }
        drop(menu);
        let logs = super::super::history(
            &root.join("logs"),
            None,
            &RunLog::create(&root.join("history.log")).unwrap(),
        )
        .unwrap();
        assert_eq!(logs.len(), 2);
        for path in logs {
            let text = fs::read_to_string(path.join("debug.log")).unwrap();
            assert!(text.contains("launch_id=menu-test"));
            assert!(text.contains("mode=offline"));
            assert!(text.contains("event=plan_finished result=PASS"), "{text}");
            assert_eq!(text.matches("decision=create_character").count(), 1);
            assert!(text.contains("decision=refresh_roster"));
        }
        let report = RunLog::create(&root.join("suite.log")).unwrap();
        suite(&report).unwrap();
        assert!(super::super::acceptance_summary::verify(&root, &report).is_err());
        drop(report);
        let text = fs::read_to_string(root.join("suite.log")).unwrap();
        assert_eq!(text.matches("event=case_finished").count(), 9);
        assert!(text.contains("expected_failure stage=Create code=ERR-IG-023"));
        assert!(text.contains("arrival=movement_confirmed target=20"));
        assert!(text.contains("arrival=movement_confirmed target=21"));
        fs::remove_dir_all(root).unwrap();
    }
}
