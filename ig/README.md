# In-Game

Два прототипа запуска клиента и прикладного ядра IG (`Go` и `Rust`). У каждого своя точка входа и модель мира. Общая контрольная запись используется для офлайн-проверки поведения.

Для обмена с запущенным окном клиента на Windows используется внешний автономный транспортный мост **`ghostline`** (чёрный ящик). Прикладное ядро IG обращается к нему исключительно через:
1. CLI **`ghostline-ctl.exe`** (путь задаётся переменной `GHOSTLINE_CTL` или локальным каталогом `runtime/ghostline/ghostline-ctl.exe`);
2. локальный именованный канал **`\\.\pipe\ghostline-<pid>`** по бинарному контракту `v1` (`magic = 0x2501`).

- [Go](go/README.md)
- [Rust](rust/README.md)
- [Контрольные данные](fixtures/README.md)
- [Порядок запуска и текущий статус](../docs/guide/ig-stage-1.md)
- [Спецификация IPC-контракта `ghostline` v1](../docs/architecture/07-ghostline-contract.md)
- [Разделение проектов `eidolon` и `ghostline`](../docs/architecture/08-project-split.md)
- [Этап 1 — пакетный интерфейс клиента](../plans/ig-packet-interface/README.md) · [Этап 2 — реализация IG](../plans/ig-interlude/README.md)
