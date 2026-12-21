# Документация

[Имена файлов и идентификаторы](requirements/infrastructure/naming.md) · [Протокол выполнения плана](requirements/integration/plan-execution.md) · [Цикл выпуска](release-cycle.md) · [Решения по результатам прогона](requirements/integration/plan-execution.md#5-выбрать-следующее-действие) · [Иконка приложения](branding/README.md)

[Планы и статус этапов](plans/README.md) объединяют текущие задачи, инструкции к проверочным сборкам и результаты испытаний. Ниже собраны требования, архитектура, руководства и справочники проекта.

| Раздел | Что здесь искать |
|---|---|
| [Функции Eidolon](features.md) | Возможности бота по разделам, режимы, пункты меню и ограничения |
| [Технический долг](technical-debt/README.md) | [Приёмка навигации в Gludin](technical-debt/01-gludin-pathfinding-0.2.99.md) и отложенные доработки с критериями проверки |
| [Реализации](architecture/implementation.md) | Живой IG, повтор, навигация, данные OOG и [инварианты](../INVARIANTS.md) |
| [Требования](requirements/README.md) | Инфраструктура, интеграция, возможности Eidolon и критерии приёмки |
| [Межпроектные задачи](exchange/README.md) | [Очередь](exchange/INDEX.md), ответы и действия обеих сторон |
| [Цикл выпуска Windows-релиза](release-cycle.md) | Порядок связанного выпуска Eidolon, проверка ZIP, приёмка и возврат журналов. [Сборка Eidolon](development/windows-release.md) |
| [Внешние источники](sources/README.md) | Каталог источников Eidolon. Открытые боты, протоколы, серверы, геодата, статьи и документация инструментов |
| [Исследования](research/README.md) | [Сравнение проектов](research/03-projects.md), возможности Adrenaline, сравнение подходов и исследования интерфейсов |
| [Геодата и движение](architecture/pathfinding.md) | [Подготовка карты из клиента или L2J](architecture/geodata-encoder.md), [перенос и устройство SQLite](architecture/sqlite.md), выбор пути, [возврат по следам](architecture/README.md#когда-временный-запрет-не-мешает-вернуться) и [проверка обхода Gludin](architecture/README.md#следующий-прогон-в-gludin) |
| [Архитектура](architecture/README.md) | Выбор Rust, ответственность модулей, контракт IG и граница ответственности Eidolon |
| [Учебный курс](guide/README.md) | Механика игровой сессии, пакетная интеграция и упражнение на Rust |
| [Заимствования](attributions/README.md) | Документ 09. Благодарность открытым проектам |
| [Среда разработки](development/README.md) | Установка инструментов, проверка Windows и macOS, запуск клиента Interlude с MacBook на удалённом или виртуальном стенде |
| [Протоколы Lineage II и взаимодействие клиента с сервером](protocol/README.md) | Окно и сессия, поля сообщений, команды, события, воспроизведение, [разбор исходников L2J](protocol/client-reference/21-l2j-server.md), [управление двусторонним обменом](protocol/client-reference/23-bidirectional-protocol.md), [движение и геодата](protocol/client-reference/30-movement-and-geodata.md). [Предметный указатель](protocol/client-reference/offline/README.md) |

При закрытии этапа интегрируйте подтверждённые результаты в подходящие разделы `docs/`. [Порядок переноса](plans/README.md#жизненный-цикл-документации-этапа)
