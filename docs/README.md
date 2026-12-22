# Документация Eidolon

| Задача | Начните здесь | Подробности |
|---|---|---|
| Запустить приложение | [Инструкция для Windows](plans/01-01-ig-packet-interface/release-operator.md) | [Возможности и ограничения](features.md) |
| Разобрать ошибку | [Каталоги журналов](plans/01-01-ig-packet-interface/release-operator.md#2-журналы-игровых-запусков) | [Ошибки создания](plans/01-01-ig-packet-interface/release-operator.md#ошибки-создания-персонажа) · [Диагностика движения](architecture/pathfinding.md#диагностика-движения) |
| Разобраться в системе | [Архитектура](architecture/README.md) | [Реализация](architecture/implementation.md) · [Инварианты](../INVARIANTS.md) · [Граница IG](architecture/07-ig-contract.md) |
| Изучить навигацию | [Поиск и исполнение маршрута](architecture/pathfinding.md) | [Подготовка карты](architecture/geodata-encoder.md) · [Хранение](architecture/sqlite.md) · [Подтверждение поворота](architecture/arrival.md) |
| Изучить игровой обмен | [Учебный курс](guide/README.md) | [Протоколы по хроникам](protocol/README.md) · [Указатель пакетов](protocol/client-reference/15-packet-index.md) |
| Подготовить рабочее место | [Среда разработки](development/README.md) | [IG](../ig/README.md) · [Контрольные данные OOG](../oog/README.md) |
| Проверить поставку | [Цикл выпуска](release-cycle.md) | [Сборка Windows](development/windows-release.md) · [Проверка комплекта](plans/01-01-ig-packet-interface/windows-check.md) |

## Требования и состояние работ

- [Требования](requirements/README.md) задают гарантии проекта. [Правила именования](requirements/infrastructure/naming.md) объясняют идентификаторы документов, задач и инвариантов.
- [Планы](plans/README.md) определяют порядок разработки. [Протокол исполнения](requirements/integration/plan-execution.md) описывает приёмку и действия после проверки.
- [Результаты испытаний](plans/01-01-ig-packet-interface/evidence.md) привязаны к версиям. [Технический долг](technical-debt/README.md) содержит отложенные вопросы с условиями повторной проверки.
- [Обмен задачами](exchange/README.md) и [очередь](exchange/INDEX.md) фиксируют наблюдения и ответы по контракту IG.

## Справочные материалы

[Исследования](research/README.md) · [Источники](sources/README.md) · [Благодарности](attributions/README.md) · [Иконка приложения](branding/README.md)
