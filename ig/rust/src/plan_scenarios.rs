//! Каталог проверок планов. Отсутствие обработчика не считается успехом.
use super::{fallback_logs, open_attempt, show, RunLog};
use std::io::BufRead;
use std::path::Path;

type ScenarioCheck = fn(&RunLog) -> Result<(), String>;

struct Scenario {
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
        title: "Потеря ответа при создании",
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
        title: "Сравнение реализаций IG",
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
        title: "Сравнение реализаций OOG",
        expected: "Для одинакового сценария получены независимые замеры задержек и ресурсов.",
        check: None,
    },
];

fn catalog() -> String {
    let mut text = String::from("\nПроверки планов Eidolon\n");
    let mut group = "";
    for item in SCENARIOS {
        if group != item.plan {
            group = item.plan;
            text.push_str(&format!("\n{group}\n"));
        }
        let label = if item.check.is_none() {
            " [заготовка]"
        } else {
            ""
        };
        text.push_str(&format!("  {}. {}{label}\n", item.code, item.title));
    }
    text.push_str("\n0. В главное меню\nВыберите номер и нажмите Enter: ");
    text
}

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
        let Some(item) = SCENARIOS.iter().find(|item| item.code == line.trim()) else {
            menu.record("event=plan_selection action=invalid")?;
            show(menu, "Неизвестный номер. Повторите выбор или введите 0: ")?;
            continue;
        };
        menu.record(format_args!(
            "event=plan_selection plan={} scenario={}",
            item.plan, item.code
        ))?;
        run(root, menu, launch_id, item)?;
        show(
            menu,
            "\nВведите другой номер или 0 для выхода в главное меню: ",
        )?;
    }
}

fn run(root: &Path, menu: &RunLog, launch_id: &str, item: &Scenario) -> Result<(), String> {
    let mode = format!("plan-{}", item.code);
    let (directory, log) = open_attempt(
        &root.join("logs"),
        fallback_logs().as_deref(),
        &mode,
        "debug.log",
    )?;
    log.record(format_args!(
        "event=plan_started launch_id={launch_id} plan={} scenario={} version={}",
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
            "\n{} / {} — {}\nКритерий проверки: {}\nЖурналы: {}\n",
            item.plan,
            item.code,
            item.title,
            item.expected,
            directory.display()
        ),
    )?;

    let (result, message) = match item.check.map(|check| check(&log)) {
        None => (
            "NOT_IMPLEMENTED",
            "Проверка ещё не реализована. Критерий не оценивался.".to_owned(),
        ),
        Some(Ok(())) => ("PASS", "Критерий подтверждён.".to_owned()),
        Some(Err(error)) => ("FAIL", error),
    };
    log.finish(format_args!(
        "event=plan_finished result={result} message={message:?}"
    ))?;
    menu.record(format_args!(
        "event=scenario_finished plan={} scenario={} result={result}",
        item.plan, item.code
    ))?;
    show(menu, &format!("{result} — {message}\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn catalog_has_unique_selectable_codes() {
        let mut codes = std::collections::HashSet::new();
        for item in SCENARIOS {
            assert!(codes.insert(item.code));
            assert_ne!(item.code, "0");
            assert!(!item.expected.is_empty());
            assert!(catalog().contains(&format!("{}. {}", item.code, item.title)));
        }
    }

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
}
