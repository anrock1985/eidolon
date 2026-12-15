# Среда разработки на Windows и macOS

[Основной язык Eidolon — Rust](../requirements/project/README.md#requirement-eid-arch-11). Локальные проверки IG и учебный повтор работают без игры. Для будущей сессии OOG сохранены [контрольные данные](../../oog/fixtures/README.md). Условия живых прогонов и требования к отдельной учётной записи описаны в [планах проверок](../plans/README.md).

## Общие инструменты

| Инструмент | Когда нужен |
|---|---|
| Git | Получение исходников и просмотр изменений. Команда проверки — `git --version` |
| Rust и Cargo | Установите стабильную цепочку через rustup. Windows-лаунчер использует edition 2021. Для сравнения сборок записывайте точную версию компилятора. [Установка Rust](https://www.rust-lang.org/tools/install) |
| Python 3 | Нужен для вспомогательных сценариев и проверок файлов. Используйте поддерживаемый Python 3. [Установка Python](https://www.python.org/downloads/) |
| Wireshark и Graphviz | Wireshark нужен для учебного PCAP и разрешённых сетевых проверок. Graphviz нужен при изменении диаграмм `.dot`. Установите по задаче. [Практикум Wireshark](../guide/02-capture.md) · [Установка Graphviz](https://graphviz.org/download/) |

## Windows

1. Установите Git for Windows с Git Bash, Python 3 и rustup. После установки откройте новые окна PowerShell и Git Bash. [Git for Windows](https://git-scm.com/install/windows)
2. Для сборки Rust под Windows установите Visual C++ Build Tools и Windows SDK. Штатная цепочка Rust с целевой платформой MSVC использует их для линковки. [Компоненты Visual Studio Build Tools](https://learn.microsoft.com/en-us/visualstudio/install/workload-component-id-vs-build-tools)
3. Для проверки запуска подготовьте совместимый клиент Interlude. [Диагностика запуска IG](../plans/02-01-ig-interlude/prototype.md)

В Git Bash проверьте команды ниже. Если PowerShell видит инструмент, а Git Bash его не находит, проверьте пути, которые добавляет профиль Bash. На Windows официальный установщик Python добавляет `python.exe`. Для сценариев с командой `python3` настройте её на тот же интерпретатор и сравните вывод обеих команд.

```bash
git --version
rustc --version
cargo --version
python --version
```

### Сборка IG из исходников

Соберите исполняемый файл из корня `eidolon` в PowerShell.

```powershell
cargo build --locked --release --manifest-path ig/rust/Cargo.toml
```

Сборка Rust создаёт `ig\rust\target\release\lineage2-ig.exe`. Игровой клиент нужен для живого прогона. Совместимую сборку клиента указывает план этапа.

## macOS

1. Установите Command Line Tools for Xcode. Они дают Git, clang и системный SDK для нативных сборок. [Руководство Apple](https://developer.apple.com/documentation/xcode/installing-the-command-line-tools/)
2. Установите стабильный Rust через rustup и Python 3. Для Apple Silicon выберите ARM64, для Intel — x64. После установки откройте новый терминал и проверьте команды версий из предыдущего раздела. Для Python на macOS используйте `python3 --version`.
3. На macOS можно собрать консольную программу, выполнить офлайн-проверки и работать с документацией. Запуск игрового клиента проверяйте на Windows.

Для установки инструментов Apple выполните:

```bash
xcode-select --install
```

## Проверка среды

Из корня проекта в Bash проверьте основной пакет и [учебный пример](../../examples/rust-core/README.md).

```bash
(cd ig/rust && cargo test --locked)
(cd examples/rust-core && rustc --edition 2021 --test replay.rs -o replay-tests && ./replay-tests)
```

Команда `cargo test --locked --offline` в `ig/rust` выполняет тесты автомата, пакетного профиля и исполнителя сессии. [Сборка проверочного релиза для Windows](windows-release.md) описывает инструменты, команду и состав архива.

15 декабря 2026 года на macOS с Rust и Cargo 1.100.1 прошли тесты основного пакета, автономной конфигурации и учебного повтора. Для Windows выполнена перекрёстная проверка `cargo check` с целью `x86_64-pc-windows-gnu`. Сборку MSVC и запуск клиента на Windows предстоит проверить отдельно.

## Когда обновлять страницу

Этот документ входит в комплект изменений среды разработки. Когда добавляете или удаляете инструмент, меняете минимальную версию, целевую платформу, команду сборки или тестирования, обновите соответствующую строку и инструкцию в той же правке. Сверяйте данные с файлами модулей, текущими командами сборки и официальными инструкциями. После изменения прогоните команду проверки на затронутой ОС и запишите результат с датой и версией инструмента. Платформу, на которой проверку ещё предстоит выполнить, укажите отдельно.
