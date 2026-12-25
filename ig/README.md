# In-Game

[Программа этапа 1](../docs/architecture/implementation.md) на Rust выполняет живой сценарий, запись окружения и автономный повтор. Для проверки модели без клиента используйте контрольную запись и ожидаемый результат.

Для живой сессии этапа 1 Eidolon подключается к агенту по API IG (`0x2502`, v2). Один агент запускает клиенты и публикует снимки и события; Eidolon выбирает цель и проверяет результат команды. Прототип запуска окна и офлайн-повтор можно проверять независимо от агента.

- [Панель на Mac](../docs/panel.md#запуск-на-mac) · [Собрать и открыть отладочное приложение](preview-macos.command)
- [Исходники и устройство приложения](src/README.md)
- [Контрольные данные](fixtures/README.md)
- [Запуск и проверка этапа 1](../docs/plans/done/01-01-ig-packet-interface/launch.md) · [Проверки этапа 2](../docs/plans/02-01-ig-interlude/prototype.md)
- [Управляющий протокол API IG v2](../docs/architecture/07-ig-contract.md)
- [Разделение ответственности Eidolon](../docs/architecture/08-project-split.md)
- [Этап 1 — пакетный интерфейс клиента](../docs/plans/done/01-01-ig-packet-interface/README.md) · [Этап 2 — реализация IG](../docs/plans/02-01-ig-interlude/README.md)

`eidolon.exe` после проверки комплекта сразу открывает [графическую панель](src/panel/README.md) для входа существующим персонажем и наблюдения за группой. [Порядок проверки](../docs/plans/02-01-ig-interlude/operator.md).

## Сборка и проверки

При сборке для Windows [build.rs](build.rs) встраивает в `eidolon.exe` [иконку](../docs/branding/README.md) и манифест UAC из [eidolon.rc](eidolon.rc). Для GNU используется `windres`, для MSVC нужен `rc.exe` из Windows SDK в `PATH`. Режим `standalone` пропускает эти ресурсы.

Самостоятельный Cargo-пакет с двумя путями исполнения. [Живой режим](src/ig_api/README.md) использует агент Windows, [повтор](../docs/plans/done/01-01-ig-packet-interface/offline-kit.md) читает записи без клиента. [Как интерпретировать исход](../docs/architecture/implementation.md). Структура исходников описана в [src](src/README.md). Команды находятся в [руководстве этапа 1](../docs/plans/done/01-01-ig-packet-interface/launch.md) и в [инструкции по проверке IG этапа 2](../docs/plans/02-01-ig-interlude/prototype.md).

В Windows пользователь выбирает игровой сценарий в `eidolon.exe`. Тестовые записи остаются в исходниках. [Сборщик](build_release.py) проверяет пять записей из исходников и добавляет базу рельефа Interlude, документы, контрольные суммы и API IG из этой же попытки. Сборка релиза собирает полный интеграционный бинарник и принимает путь к новому ZIP сервиса IG через обязательный параметр сборщика. [Команда сборки релиза](../docs/development/windows-release.md) · [Инструкция оператора Windows](../docs/release-operator.md)

Сборщик полностью очищает `builds/` перед сборкой. Проверить очистку и блокировку на временных каталогах можно из корня проекта командой `python3 -B -m unittest discover -s ig -p 'test_build_release.py'`.
