# In-Game

Два прототипа запуска клиента и прикладного ядра IG (`Go` и `Rust`). У каждого своя точка входа и модель мира. Общая контрольная запись используется для офлайн-проверки поведения.

Для живой сессии этапа 1 предстоит подключить Eidolon к `ghostline-agent.exe` через `\\.\pipe\ghostline-agent` (`0x2502`, v1). Один агент запускает клиенты и публикует снимки и события; Eidolon выбирает цель и проверяет результат команды. Прототип запуска окна и офлайн-повтор можно проверять независимо от агента.

- [Go](go/README.md)
- [Rust](rust/README.md)
- [Контрольные данные](fixtures/README.md)
- [Запуск и проверка этапа 1](../plans/ig-packet-interface/launch.md) · [Сборка прототипов этапа 2](../plans/ig-interlude/prototype.md)
- [Спецификация IPC-контракта `ghostline` v1](../docs/architecture/07-ghostline-contract.md)
- [Разделение проектов `eidolon` и `ghostline`](../docs/architecture/08-project-split.md)
- [Этап 1 — пакетный интерфейс клиента](../plans/ig-packet-interface/README.md) · [Этап 2 — реализация IG](../plans/ig-interlude/README.md)
