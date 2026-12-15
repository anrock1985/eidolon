# In-Game

[Программа этапа 1](../docs/architecture/implementation.md) на Rust выполняет живой сценарий, запись окружения и автономный повтор. Для проверки модели без клиента используйте контрольную запись и ожидаемый результат.

Для живой сессии этапа 1 Eidolon подключается к агенту по API IG (`0x2502`, v2). Один агент запускает клиенты и публикует снимки и события; Eidolon выбирает цель и проверяет результат команды. Прототип запуска окна и офлайн-повтор можно проверять независимо от агента.

- [Rust](rust/README.md)
- [Контрольные данные](fixtures/README.md)
- [Запуск и проверка этапа 1](../docs/plans/01-01-ig-packet-interface/launch.md) · [Проверки этапа 2](../docs/plans/02-01-ig-interlude/prototype.md)
- [Управляющий протокол API IG v2](../docs/architecture/07-ig-contract.md)
- [Разделение ответственности Eidolon](../docs/architecture/08-project-split.md)
- [Этап 1 — пакетный интерфейс клиента](../docs/plans/01-01-ig-packet-interface/README.md) · [Этап 2 — реализация IG](../docs/plans/02-01-ig-interlude/README.md)
