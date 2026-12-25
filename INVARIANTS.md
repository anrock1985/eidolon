# Инварианты Eidolon

[Главная](README.md) · [Реализация](docs/architecture/implementation.md) · [Требование к инвариантам](docs/requirements/infrastructure/README.md#requirement-infra-doc-06)

Определения находятся рядом с проверяемым кодом или исходниками схем. При изменении кода сверяйте именно таблицу его каталога. Уточняйте гарантию вместе с изменением поведения. В общем справочнике исправляйте исходные страницы.

## Учёт выпусков

| ID | Инвариант |
|---|---|
| `INV-REL-01` | `release.py` определяет итерацию и записывает выпуск только в активный план. При выборе версий обоих компонентов он также учитывает выпуски в завершённых планах, даже если исходные ZIP удалены. |

## Инварианты модулей

| Область | Где читать гарантии |
|---|---|
| Схемы приложения | [`docs/architecture/diagrams`](docs/architecture/diagrams/INVARIANTS.md) |
| Синхронизация справочника | [`docs/protocol`](docs/protocol/INVARIANTS.md) |
| Схемы интерфейсов | [`docs/protocol/client-reference`](docs/protocol/client-reference/INVARIANTS.md) |
| Схемы наблюдений в клиенте | [`docs/protocol/client-reference/diagrams`](docs/protocol/client-reference/diagrams/INVARIANTS.md) |
| Публичный интерфейс IG | [`docs/protocol/ig-api/diagrams`](docs/protocol/ig-api/diagrams/INVARIANTS.md) |
| Требования и обмен | [`docs/requirements`](docs/requirements/INVARIANTS.md) |
| Схемы исследований Eidolon | [`docs/research/diagrams`](docs/research/diagrams/INVARIANTS.md) |
| Источники | [`docs/sources`](docs/sources/INVARIANTS.md) |
| Сценарии OOG | [`oog`](oog/INVARIANTS.md) |
| Проверки профиля Interlude | [`oog/fixtures`](oog/fixtures/INVARIANTS.md) |
| Сборка и запуск Rust | [`ig`](ig/INVARIANTS.md) |
| Сценарии, навигация и журналы | [`ig/src`](ig/src/INVARIANTS.md) |
| Окно профилей и групп | [`ig/src/panel`](ig/src/panel/INVARIANTS.md) |
| Реестр персонажей | [`ig/src/profiles`](ig/src/profiles/INVARIANTS.md) |
| Локальная библиотека текстур | [`ig/src/assets`](ig/src/assets/INVARIANTS.md) |
| Попытки и контроль связи | [`ig/src/sessions`](ig/src/sessions/INVARIANTS.md) |
| Меню релиза | [`ig/src/release_menu`](ig/src/release_menu/INVARIANTS.md) |
| Вход в игру | [`ig/src/release_login`](ig/src/release_login/INVARIANTS.md) |
| Вывод и дочерние процессы | [`ig/src/console`](ig/src/console/INVARIANTS.md) |
| Проверка состава поставки | [`ig/src/integrity`](ig/src/integrity/INVARIANTS.md) |
| Автономный повтор | [`ig/src/stage1`](ig/src/stage1/INVARIANTS.md) |
| Поиск пути | [`ig/src/navigation`](ig/src/navigation/INVARIANTS.md) |
| Действия сессии | [`ig/src/ig_api/live_actions`](ig/src/ig_api/live_actions/INVARIANTS.md) |
| Обход города | [`ig/src/ig_api/live_actions/city`](ig/src/ig_api/live_actions/city/INVARIANTS.md) |
| Генерация и хранение геодаты | [`ig/src/geodata`](ig/src/geodata/INVARIANTS.md) |
| Потребитель агента | [`ig/src/ig_api`](ig/src/ig_api/INVARIANTS.md) |
| Схемы компонентов | [`docs/plans/01-03-component-interaction/diagrams`](docs/plans/01-03-component-interaction/diagrams/INVARIANTS.md) |
| Схемы пакетного IG | [`docs/plans/02-01-ig-interlude/diagrams`](docs/plans/02-01-ig-interlude/diagrams/INVARIANTS.md) |
| Макеты GUI и локальный просмотр | [`docs/plans/02-01-ig-interlude/mockups`](docs/plans/02-01-ig-interlude/mockups/INVARIANTS.md) |
| Схемы приёмки | [`docs/plans/done/01-01-ig-packet-interface/diagrams`](docs/plans/done/01-01-ig-packet-interface/diagrams/INVARIANTS.md) |
