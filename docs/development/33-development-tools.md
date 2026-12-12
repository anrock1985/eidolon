# Среда разработки на Windows и macOS

Эта страница описывает инструменты для работы с исходниками, локальных тестов Go и Rust, сборки OOG и диагностики. Проверки сетевого протокола в базовом наборе используют тестовую запись или loopback. Для живых прогонов параметры сервера и отдельная учётная запись описываются в плане соответствующего стенда. [Планы проверок](../plans/README.md)

## Общие инструменты

| Инструмент | Когда нужен |
|---|---|
| Git | Получение исходников и просмотр изменений. Команда проверки — `git --version` |
| Go | Основной и учебный модули требуют Go 1.22 или новее. [Основной модуль](../../ig/go/go.mod) · [Учебный модуль](../../examples/go-core/go.mod) · [Установка Go](https://go.dev/doc/install) |
| Rust и Cargo | Установите стабильную цепочку через rustup. Windows-лаунчер использует edition 2021. Для сравнения реализаций записывайте точную версию компилятора. [Установка Rust](https://www.rust-lang.org/tools/install) |
| Python 3 | Нужен для вспомогательных сценариев и проверок файлов. Используйте поддерживаемый Python 3. [Установка Python](https://www.python.org/downloads/) |
| Wireshark и Graphviz | Wireshark нужен для учебного PCAP и разрешённых сетевых проверок. Graphviz нужен при изменении диаграмм `.dot`. Установите по задаче. [Практикум Wireshark](../guide/02-capture.md) · [Установка Graphviz](https://graphviz.org/download/) |

## Windows

1. Установите Git for Windows с Git Bash, Go, Python 3 и rustup. После установки откройте новые окна PowerShell и Git Bash. [Git for Windows](https://git-scm.com/install/windows)
2. Для сборки Rust под Windows установите Visual C++ Build Tools и Windows SDK. Штатная цепочка Rust с целевой платформой MSVC использует их для линковки. [Компоненты Visual Studio Build Tools](https://learn.microsoft.com/en-us/visualstudio/install/workload-component-id-vs-build-tools)
3. Для проверки графической оболочки используйте Windows PowerShell с WinForms. Для диагностики штатного клиента подготовьте его отдельно. [Запуск OOG](../plans/03-01-oog-interlude/launch.md) · [Диагностика запуска IG](../plans/02-01-ig-interlude/prototype.md)

В Git Bash проверьте команды ниже. Если PowerShell видит инструмент, а Git Bash его не находит, проверьте пути, которые добавляет профиль Bash. На Windows официальный установщик Python добавляет `python.exe`. Для сценариев с командой `python3` настройте её на тот же интерпретатор и сравните вывод обеих команд.

```bash
git --version
go version
rustc --version
cargo --version
python --version
```

### Сборка IG из исходников

В PowerShell из корня `eidolon` выполните команды для выбранной реализации:

```powershell
Push-Location ig/go
go build -o ig-go.exe .
Pop-Location

cargo build --release --manifest-path ig/rust/Cargo.toml
```

Сборка Go создаёт `ig\go\ig-go.exe`, сборка Rust — `ig\rust\target\release\lineage2-ig.exe`. Игровой клиент нужен для живого прогона. Совместимую сборку клиента указывает план этапа.

## macOS

1. Установите Command Line Tools for Xcode. Они дают Git, clang и системный SDK для нативных сборок. [Руководство Apple](https://developer.apple.com/documentation/xcode/installing-the-command-line-tools/)
2. Установите Go для архитектуры Mac, стабильный Rust через rustup и Python 3. Для Apple Silicon выберите ARM64, для Intel — x64. После установки откройте новый терминал и проверьте команды версий из предыдущего раздела. Для Python на macOS используйте `python3 --version`.
3. Используйте macOS для сборки Go, офлайн-прогонов, работы с документацией и консольным OOG. Графическую оболочку WinForms и запуск штатного клиента проверяйте на Windows. [План OOG](../plans/03-01-oog-interlude/README.md)

Для установки инструментов Apple выполните:

```bash
xcode-select --install
```

## Проверка среды

Из корня проекта выполните проверки в Bash. Go-тесты в основном модуле включают авторизацию на loopback и проверку игры по контрольному обмену.

```bash
(cd ig/go && go test ./... && go vet ./...)
(cd ig/rust && cargo test --locked)
(cd examples/go-core && go test ./...)
```

Команда `cargo test --locked --offline` в `ig/rust` выполняет тесты автомата, пакетного профиля и исполнителя сессии. [Сборка проверочного релиза для Windows](windows-release.md) описывает инструменты, команду и состав архива.

## Когда обновлять страницу

Этот документ входит в комплект изменений среды разработки. Когда добавляете или удаляете инструмент, меняете минимальную версию, целевую платформу, команду сборки или тестирования, обновите соответствующую строку и инструкцию в той же правке. Сверяйте данные с файлами модулей, текущими командами сборки и официальными инструкциями. После изменения прогоните команду проверки на затронутой ОС и запишите результат с датой и версией инструмента. Платформу, на которой проверку ещё предстоит выполнить, укажите отдельно.
