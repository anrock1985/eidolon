//! Каталог дополнительных действий. Номер остаётся ориентиром для инструкции и журналов.
use crate::release_login::{Acceptance, LoginMode};

#[derive(Clone, Copy)]
pub enum Action {
    Game(LoginMode),
    Account,
    Map,
    Logs,
}

pub const ACTIONS: &[(&str, Action)] = &[
    (
        "3. Войти и подойти к ближайшему объекту",
        Action::Game(LoginMode::Approach),
    ),
    ("4. Учётная запись LS", Action::Account),
    (
        "5. Подойти к NPC по карте",
        Action::Game(LoginMode::AgentDefault),
    ),
    (
        "6. Запустить клиент без входа",
        Action::Game(LoginMode::WithoutLogin),
    ),
    (
        "7. Посетить три цели и написать в чат",
        Action::Game(LoginMode::RouteAndChat),
    ),
    (
        "8. Записать окружение при ручной игре",
        Action::Game(LoginMode::Capture),
    ),
    ("9. Открыть последний игровой журнал", Action::Logs),
    ("10. Обойти область", Action::Game(LoginMode::CityTour)),
    ("11. Подготовить или подключить карту", Action::Map),
    (
        "12. Обойти область с базовым режимом дверей",
        Action::Game(LoginMode::CityTourLegacy),
    ),
    (
        "99. Серия обходов (до 101 прогона)",
        Action::Game(LoginMode::CitySeries),
    ),
    (
        "301. Войти существующим персонажем",
        Action::Game(LoginMode::Acceptance(Acceptance::Existing)),
    ),
    (
        "302. Создать персонажа",
        Action::Game(LoginMode::Acceptance(Acceptance::Create)),
    ),
    (
        "303. Восстановить список персонажей",
        Action::Game(LoginMode::Acceptance(Acceptance::Recover)),
    ),
    (
        "304. Повторно войти персонажем из 302",
        Action::Game(LoginMode::Acceptance(Acceptance::Repeat)),
    ),
];

impl Action {
    pub fn creates(self) -> bool {
        matches!(self, Self::Game(LoginMode::Acceptance(Acceptance::Create)))
    }

    pub fn hint(self) -> &'static str {
        match self {
            Self::Account=>"Сохранение меняет общую запись LS для сценариев и профилей, которые её используют.",
            Self::Map=>"Укажите папку базы. Для подготовки новой карты потребуется папка клиента или L2J.",
            Self::Logs=>"Откроется папка последней игровой попытки.",
            Self::Game(LoginMode::WithoutLogin)=>"Клиент откроется без передачи реквизитов. Дождитесь повторной проверки стадии входа.",
            Self::Game(LoginMode::Acceptance(Acceptance::Create))=>"Будет использована общая запись LS. Укажите имя до 16 символов. Новый персонаж останется на сервере.",
            Self::Game(LoginMode::RouteAndChat|LoginMode::CityTour|LoginMode::CityTourLegacy|LoginMode::CitySeries)=>"Общая запись LS из действия 4. Сценарий может писать в общий чат. Кнопка «Стоп» завершает весь запуск.",
            Self::Game(_)=>"Используется общая запись LS из действия 4. Выбор строки на основной панели не меняет этот аккаунт.",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_actions_are_named_and_creation_is_explicit() {
        let mut ids = Vec::new();
        for &(name, action) in ACTIONS {
            let code = name.split_once('.').unwrap().0;
            assert_eq!(action.creates(), code == "302");
            assert!(!action.hint().is_empty());
            if let Action::Game(LoginMode::Acceptance(case)) = action {
                assert_eq!(case.code(), code);
            }
            ids.push(code);
        }
        assert_eq!(
            ids,
            [
                "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "99", "301", "302", "303",
                "304"
            ]
        );
    }
}
