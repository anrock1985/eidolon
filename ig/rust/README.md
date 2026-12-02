# Реализация IG на Rust

Самостоятельный Cargo-пакет. Структура исходников описана в [src](src/README.md). Команды находятся в [руководстве](../../docs/guide/ig-stage-1.md).

На Windows двойной щелчок по [run-stage1-replay.cmd](run-stage1-replay.cmd) запускает тесты и пять офлайн-сценариев этапа 1. Ярлык работает из исходников с Cargo и из распакованного комплекта с двумя EXE. Сборщик `build_replay_kit.py` выпускает комплект в `builds/` с версией из Cargo. [Инструкция и расположение журналов](../../docs/guide/37-offline-kit.md) · [Среда сборки](../../docs/development/33-development-tools.md)
