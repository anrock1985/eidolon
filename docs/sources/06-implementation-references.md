# 06. Материалы для сверки реализации и среды

В [подборке проектов](01-bots.md) удобно искать реализацию по задаче. Здесь собраны ссылки на конкретные файлы и ревизии, спецификации Windows и материалы о среде разработки. Состав инструментов для текущей сборки определяют инструкции соответствующего проекта. Наличие ссылки в этом списке не делает инструмент обязательным.

Для сопоставления запросов с наблюдаемым состоянием см. [модель мира](../protocol/ig-api/04-world-model.md).

## Модели и интерфейсы открытых проектов

| Источник | Материал |
|---|---|
| BudongJW/L2Grinder | [L2Grinder, уведомления #L35-L65](https://github.com/BudongJW/L2Grinder/blob/94aa7b29401bdfd6e2f98038673f0e27306fb6b5/Client/Domain/Service/WorldHandler.cs#L35-L65) |
| L2-Net/L2Net | [Диспетчер команд #L968-L976](https://github.com/L2-Net/L2Net/blob/9be33da637c765b4a52704dae342bdfc21be17e3/Code/Scripting/ScriptEngineThread.cs#L968-L976) |
| L2-Net/L2Net | [Разбор аргумента #L2665-L2672](https://github.com/L2-Net/L2Net/blob/9be33da637c765b4a52704dae342bdfc21be17e3/Code/Scripting/Handlers/Script_Handlers_L2.cs#L2665-L2672) |
| L2-Net/L2Net | [Семантика повторного выбора](https://github.com/L2-Net/L2Net/blob/9be33da637c765b4a52704dae342bdfc21be17e3/docs/HTML/Commands/TARGET.html) |
| ciws/L2Bot | [Методы панели ciws #L70-L99](https://github.com/ciws/L2Bot/blob/1c761182949a4fca46fc004c981931963d1a02e0/Client/Domain/Service/WorldHandler.cs#L70-L99) |
| ciws/L2Bot | [Обработка перемещения #L70-L78](https://github.com/ciws/L2Bot/blob/1c761182949a4fca46fc004c981931963d1a02e0/Client/Domain/Service/WorldHandler.cs#L70-L78) |
| k0t9i/L2Bot2.0 | [k0t9i, обе проверки #L34-L64](https://github.com/k0t9i/L2Bot2.0/blob/fa078bcead5bd68c4ee4558212c683693022da6f/Client/Domain/Service/WorldHandler.cs#L34-L64) |
| raw.githubusercontent.com | [AUTOLOGIN.md](https://raw.githubusercontent.com/gigabelka/l2py-highfive-client-l2jmobius/main/docs/AUTOLOGIN.md) |

## Изображения для панели

[Проверка ресурсов и подключение значков](../client-artwork.md) описывает границы применения к Interlude.

| Источник | Материал |
|---|---|
| [UE Viewer](https://www.gildor.org/en/projects/umodel) | Экспорт текстур. [Совместимость](https://www.gildor.org/projects/umodel/compat) указана для Lineage II 131.40. Конкретный клиент Interlude требует проверки. |
| [MultisellCreator](https://github.com/Skache994/MultisellCreator) | Выгрузка иконок предметов в PNG с данными Mobius. |
| [Подборка умений](https://maxcheaters.com/topic/237920-all-lineage-2-class-skills-icons/) | Заявлены PNG 32 × 32. Доступ к публикации архива ограничен, версия клиента не подтверждена. |

## Среда разработки и сборка

| Источник | Материал |
|---|---|
| aka.ms | [Скачать установщик](https://aka.ms/vs/17/release/vs_buildtools.exe) |
| doc.rust-lang.org | [Типы библиотек Rust](https://doc.rust-lang.org/reference/linkage.html) |
| learn.microsoft.com | [Кодировки Windows PowerShell](https://learn.microsoft.com/en-us/powershell/module/microsoft.powershell.core/about/about_character_encoding?view=powershell-5.1) |
| learn.microsoft.com | [Скачать Windows SDK](https://learn.microsoft.com/en-us/windows/apps/windows-sdk/downloads) |
| learn.microsoft.com | [Список компонентов #desktop-development-with-c](https://learn.microsoft.com/en-us/visualstudio/install/workload-component-id-vs-build-tools?view=vs-2022#desktop-development-with-c) |
| rust-lang.github.io | [Выбор тулчейна в rustup](https://rust-lang.github.io/rustup/overrides.html) |
| rust-lang.github.io | [Установка Rust на Windows](https://rust-lang.github.io/rustup/installation/windows.html) |
| rustup.rs | [Скачать rustup](https://rustup.rs/) |
| www.microsoft.com | [Windows 11 ARM64](https://www.microsoft.com/software-download/windows11arm64) |
| www.msys2.org | [Как MSYS2 формирует PATH #path](https://www.msys2.org/wiki/MSYS2-introduction/#path) |
| www.msys2.org | [Скачать MSYS2](https://www.msys2.org/) |
| www.python.org | [Скачать Python](https://www.python.org/downloads/windows/) |

[К каталогу источников](README.md)
