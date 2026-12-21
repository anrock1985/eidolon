# Eidolon

**Eidolon — бот для Lineage II Interlude.** Он выбирает ближайшую цель, прокладывает путь и проверяет, подошёл ли персонаж достаточно близко. В журнале можно проследить каждое решение. С игровым клиентом бот взаимодействует через API IG. [Основной язык проекта — Rust](docs/requirements/project/README.md#requirement-eid-arch-11).

[Первый запуск](docs/plans/01-01-ig-packet-interface/standalone-operator.md) · [Функции бота](docs/features.md) · [Результаты испытаний](docs/plans/01-01-ig-packet-interface/evidence.md) · [Архитектура](docs/architecture/README.md) · [Документация](docs/README.md)

## Что можно попробовать

Самостоятельный ZIP содержит только автономные проверки. Остальные сценарии таблицы относятся к интеграционному стенду разработки.

| Сценарий | Что вы увидите |
|---|---|
| **Повтор без игры** | Пять учебных сценариев показывают, как бот реагирует на события. Программа сравнивает решения с ожидаемыми действиями. Клиент, сеть и аккаунт не нужны. |
| **Игра с открытым клиентом (IG)** | Бот входит в мир существующим персонажем, выбирает ближайшего игрока или NPC и подходит к нему. В журнале видны выбор цели и координаты, по которым бот проверил результат. |
| **Проверки этапа 1 в исходниках** | [Пункты 301–309 и 313](docs/plans/01-01-ig-packet-interface/release-operator.md#проверка-этапа-1-на-ls-x10) проверяют создание персонажа, повторный вход и подход по координатам сервера. Для приёмки на Windows нужен новый интеграционный комплект. |
| **Навигация** | Пункт 11 интеграционного меню [готовит карту](docs/architecture/geodata-encoder.md) или [подключает SQLite](docs/architecture/sqlite.md). В пунктах 5, 7 и 10 бот [строит и выполняет маршрут](docs/architecture/pathfinding.md). Пункты 5 и 7 успешно проходили в игре. [Навигация в Gludin принята в 0.2.99](docs/technical-debt/01-gludin-pathfinding-0.2.99.md). В серии пункта 99 бот завершил 39 обходов с перечнем пропусков. Один обход остановил оператор. |
| **Наблюдение** | Вы управляете персонажем вручную. После входа Eidolon записывает изменения вокруг него и не отдаёт игровых команд. |

## Первый запуск на Windows 11 x64

1. Распакуйте ZIP из `builds/` и дважды щёлкните по `eidolon.exe`. [Как собрать комплект из исходников](docs/development/windows-release.md)
2. Выберите **1 · Verify release files**. Дождитесь `PASS`.
3. Выберите **2 · Run offline scenarios**. После пяти успешных проверок появится `PASS: all five offline scenarios completed.`
4. Чтобы посмотреть критерии будущих проверок, выберите **3 · Plan scenarios**, введите номер (например, `302`) и нажмите Enter. Заготовки возвращают `NOT_IMPLEMENTED`. Для возврата введите `0`.

Пункт **9 · Offline logs** открывает результаты последнего прогона. [Инструкция самостоятельного выпуска](docs/plans/01-01-ig-packet-interface/standalone-operator.md) · [Отдельный интеграционный стенд](docs/plans/01-01-ig-packet-interface/release-operator.md)

## Что уже подтверждено

На **Interlude LS [x10]** принят [этап 0](docs/architecture/08-project-split.md#статус-интеграции) — связь с клиентом. На [этапе 1](docs/plans/01-01-ig-packet-interface/README.md) бот вошёл в мир существующим персонажем, выбрал цель и достиг заданного радиуса по данным клиента.

Для завершения этапа нужно создать персонажа и войти им в мир за одну сессию. Ещё предстоит подтвердить позицию по данным сервера при подходе к двум типам целей — NPC и другому игроку.

**Игра без клиента (OOG)** запланирована на Rust для отдельного сервера. На LS [x10] разрешён только IG. [Сценарии и данные OOG](oog/README.md) · [Условия проверки](docs/plans/03-01-oog-interlude/launch.md)

## Разработчикам

- [Как работает Eidolon](docs/architecture/implementation.md) · [Реализация IG на Rust](ig/README.md) · [Контракт IG](docs/architecture/07-ig-contract.md) · [Границы проектов](docs/architecture/08-project-split.md)
- [Среда разработки на macOS и Windows](docs/development/README.md) · [Запуск и повтор](docs/plans/01-01-ig-packet-interface/launch.md) · [Проверка IG на Rust](docs/plans/02-01-ig-interlude/prototype.md) · [Учебные примеры High Five](examples/README.md)
- [Планы](docs/plans/README.md) · [Задачи по API IG](docs/exchange/INDEX.md) · [Цикл выпуска](docs/release-cycle.md) · [Состав релиза](docs/requirements/infrastructure/README.md#requirement-infra-doc-05)

При изменении кода сверяйте [инварианты](INVARIANTS.md). В той же правке обновляйте описание поведения, [изменившиеся гарантии](docs/requirements/infrastructure/README.md#requirement-infra-doc-06) и [инструкции по настройке среды](docs/development/33-development-tools.md#когда-обновлять-страницу).
