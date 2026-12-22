# Eidolon

**Eidolon — бот для Lineage II Interlude.** Он выбирает ближайшую цель, прокладывает путь и проверяет, подошёл ли персонаж достаточно близко. В журнале можно проследить каждое решение. С игровым клиентом бот взаимодействует через API IG. [Основной язык проекта — Rust](docs/requirements/project/README.md#requirement-eid-arch-11).

[Первый запуск](docs/plans/01-01-ig-packet-interface/release-operator.md) · [Функции бота](docs/features.md) · [Результаты испытаний](docs/plans/01-01-ig-packet-interface/evidence.md) · [Архитектура](docs/architecture/README.md) · [Документация](docs/README.md)

## Что можно попробовать

В Windows-комплекте доступны игровые сценарии и средства диагностики. Контрольные записи выполняются в тестах разработчика.

| Сценарий | Что вы увидите |
|---|---|
| **Тесты из исходников** | Пять учебных сценариев показывают, как бот реагирует на события. Программа сравнивает решения с ожидаемыми действиями. Клиент, сеть и аккаунт не нужны. |
| **Игра с открытым клиентом (IG)** | Бот входит в мир существующим персонажем, выбирает ближайшего игрока или NPC и подходит к нему. В журнале видны выбор цели и координаты, по которым бот проверил результат. |
| **Проверки этапа 1** | [Пункты 301–304](docs/plans/01-01-ig-packet-interface/release-operator.md#проверка-этапа-1-на-ls-x10) проверяют создание персонажа, повторный вход и восстановление списка. Имя для 302 вводится в консоли. |
| **Навигация** | Пункт 11 интеграционного меню [готовит карту](docs/architecture/geodata-encoder.md) или [подключает SQLite](docs/architecture/sqlite.md). В пунктах 5, 7 и 10 бот [строит и выполняет маршрут](docs/architecture/pathfinding.md). Пункты 5 и 7 успешно проходили в игре. [Навигация в Gludin принята в 0.2.99](docs/technical-debt/01-gludin-pathfinding-0.2.99.md). В серии пункта 99 бот завершил 39 обходов с перечнем пропусков. Один обход остановил оператор. |
| **Наблюдение** | Вы управляете персонажем вручную. После входа Eidolon записывает изменения вокруг него и не отдаёт игровых команд. |

## Первый запуск на Windows 11 x64

1. Распакуйте ZIP из `builds/` и дважды щёлкните по `eidolon.exe`. [Как собрать комплект из исходников](docs/development/windows-release.md)
2. Дождитесь автоматической проверки файлов. Если она завершилась ошибкой, распакуйте исходный архив в новую папку.
3. Для входа существующим персонажем выберите **301**. Пункт **302** может создать персонажа на сервере.

Пункт **9 · Game logs** открывает папку последнего игрового запуска. [Инструкция для Windows](docs/plans/01-01-ig-packet-interface/release-operator.md)

## Что уже подтверждено

На **Interlude LS [x10]** принят [этап 0](docs/architecture/08-project-split.md#статус-интеграции) — связь с клиентом. На [этапе 1](docs/plans/01-01-ig-packet-interface/README.md) бот вошёл в мир существующим персонажем, выбрал цель и достиг заданного радиуса по данным клиента.

Создание персонажа, вход в той же сессии и повторный вход без дубликата [подтверждены на Windows](docs/plans/01-01-ig-packet-interface/evidence.md#создание-и-подход-в-02105). В [пяти запусках 302](docs/plans/01-01-ig-packet-interface/evidence.md#пять-попыток-302-в-02107) проверены выбор существующего имени, два создания, отказ сервера и заполненный список.

**Игра без клиента (OOG)** запланирована на Rust для отдельного сервера. На LS [x10] разрешён только IG. [Сценарии и данные OOG](oog/README.md) · [Условия проверки](docs/plans/03-01-oog-interlude/launch.md)

## Разработчикам

- [Как работает Eidolon](docs/architecture/implementation.md) · [Реализация IG на Rust](ig/README.md) · [Контракт IG](docs/architecture/07-ig-contract.md) · [Границы проектов](docs/architecture/08-project-split.md)
- [Среда разработки на macOS и Windows](docs/development/README.md) · [Запуск и повтор](docs/plans/01-01-ig-packet-interface/launch.md) · [Проверка IG на Rust](docs/plans/02-01-ig-interlude/prototype.md) · [Разбор событий High Five](docs/guide/08-rust-core.md)
- [Планы](docs/plans/README.md) · [Задачи по API IG](docs/exchange/INDEX.md) · [Цикл выпуска](docs/release-cycle.md) · [Состав релиза](docs/requirements/infrastructure/README.md#requirement-infra-doc-05)

При изменении кода сверяйте [инварианты](INVARIANTS.md). В той же правке обновляйте описание поведения, [изменившиеся гарантии](docs/requirements/infrastructure/README.md#requirement-infra-doc-06) и [инструкции по настройке среды](docs/development/33-development-tools.md#когда-обновлять-страницу).
