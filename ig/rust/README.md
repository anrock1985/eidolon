# Реализация IG на Rust

При сборке для Windows [build.rs](build.rs) встраивает в `eidolon.exe` [иконку](../../docs/branding/README.md) и манифест UAC из [eidolon.rc](eidolon.rc). Для GNU используется `windres`, для MSVC нужен `rc.exe` из Windows SDK в `PATH`. Режим `standalone` пропускает эти ресурсы.

Самостоятельный Cargo-пакет с двумя путями исполнения. [Живой режим](src/ig_api/README.md) использует агент Windows, [повтор](../../docs/plans/01-01-ig-packet-interface/offline-kit.md) читает записи без клиента. [Как интерпретировать исход](../../docs/architecture/implementation.md). Структура исходников описана в [src](src/README.md). Команды находятся в [руководстве этапа 1](../../docs/plans/01-01-ig-packet-interface/launch.md) и в [инструкции по проверке IG этапа 2](../../docs/plans/02-01-ig-interlude/prototype.md).

В распакованном релизе все проверки доступны из `eidolon.exe`. [Сборщик](build_release.py) добавляет к нему собственные записи, документы, контрольные суммы и API IG из этой же попытки. Сборка релиза собирает полный интеграционный бинарник и принимает путь к новому ZIP сервиса IG через обязательный параметр сборщика. [Команда сборки релиза](../../docs/development/windows-release.md) · [Инструкция оператора этапа 1](../../docs/plans/01-01-ig-packet-interface/release-operator.md)

Сборщик полностью очищает `builds/` перед сборкой. Проверить очистку и блокировку на временных каталогах можно из корня проекта командой `python3 -B -m unittest discover -s ig/rust -p 'test_build_release.py'`.
