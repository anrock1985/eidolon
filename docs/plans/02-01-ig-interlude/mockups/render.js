// Одна модель для самостоятельных SVG и макета в браузере.
function atlas(data) {
    const { windows, roles, classes, scenarios, hotkeys, ranges, delays, radii, bot } = data;
    const pages = [];
    const people = ["Aster", "Vega", "Orion", "Mira"];
    const groups = ["Aster", "Vega"];
    const panel = "Панель",
        settings = "Настройки",
        party = "Группа",
        commands = "Команды",
        tools = "Сценарии",
        prompts = "Сообщения";
    function page(key, title, section, route, id, type = "window", extra = {}) {
        pages.push({ key, title, section, route, id, type, ...extra });
    }
    page("account-list", "Персонажи", panel, "Запуск Eidolon · выбран работающий бот", 101);
    page(
        "party-list",
        "Диагностика и ресурсы",
        panel,
        "Диагностика → наведение на полосы участника",
        101,
        "state",
    );
    page("idle", "До запуска", panel, "Все сессии остановлены · доступны настройки и сценарии", 101, "state");
    page("empty", "Пустой список", panel, "Первый запуск → добавить профиль кнопкой «+»", 101, "state");
    page("profile", "Новый профиль", panel, "Панель → +", 102);
    page("profile-edit", "Редактор профиля", panel, "ПКМ по остановленному боту → Изменить…", 102, "state");
    page("settings", "Настройки", settings, "Панель → шестерёнка", 106);
    page("textures", "Текстуры", settings, "Настройки → Текстуры · пример после импорта", 107);
    page("scenarios", "Список сценариев", tools, "Панель → Сценарии · выбор пункта 302", 103);
    page("scenario-list", "Начало списка", tools, "Сценарии → прокрутка к началу", 103, "state");
    page("account", "Учётная запись LS", tools, "Сценарии → 4 → Пуск", 104);
    page("map", "Подготовка карты", tools, "Сценарии → 11 → Пуск", 105);
    page("party-settings", "Настройки группы", party, "Панель → Группа… → профиль ведомого", 108);
    page("party-leader", "Пати лидер", party, "Группа → профиль лидера → Приглашать", 108, "state");
    page(
        "joint",
        "Совместное следование",
        party,
        "Следование → Совместно · задержки недоступны",
        108,
        "state",
    );
    function popup(key, title, section, route, items, extra = {}) {
        page(key, title, section, route, null, "menu", { items, ...extra });
    }
    function choice(key, title, section, owner, field, items, selected = 0) {
        const base = pages.find((p) => p.key === owner);
        popup(key, title, section, base.title + " → " + title, items, { owner, field, selected });
    }
    const item = (name, to, enabled = true) => ({ name, to, enabled });
    popup("bot", "Бот", panel, "Остановленный бот → Бот", [
        item(bot[0], "create"),
        "-",
        item(bot[1], "exit"),
    ]);
    popup("bot-live", "Бот в мире", panel, "В мире → Бот", [
        item(bot[0], null, false),
        "-",
        item(bot[1], "exit"),
    ]);
    popup("context", "ПКМ · остановлен", panel, "Правый клик по имени бота", [
        item("✎  Изменить…", "profile-edit"),
        item("×  Удалить…", "delete"),
    ]);
    popup("context-live", "ПКМ · в мире", panel, "Правый клик по работающему боту", [
        item("✎  Изменить…", null, false),
        item("×  Удалить…", null, false),
    ]);
    popup("context-dead", "ПКМ · погиб", panel, "Правый клик по погибшему боту", [
        "Возродиться в городе",
        "-",
        item("✎  Изменить…", null, false),
        item("×  Удалить…", null, false),
    ]);
    choice("sort", "Сортировка", panel, "account-list", 111, ["По имени", "По статусу"]);
    choice("logins", "Логин", panel, "profile", 130, ["demo01", "demo02", "demo03", "demo04"]);
    choice("hotkeys", "Пауза / стоп", settings, "settings", 161, hotkeys);
    choice("classes", "Профессия", settings, "textures", 204, classes);
    function nameItems(state, key) {
        const trust = key === "whitelist";
        const selected = trust
            ? state.fields[354]
                  .split(/[,;]+/)
                  .map((n) => n.trim())
                  .filter(Boolean)
            : key === "invitees"
              ? state.invited
              : state.links;
        const distances = state.party === "Mira" ? {} : { Ken: 34, Aster: 62, Vega: 62, Orion: 147 };
        const candidates = [...people];
        if (trust) {
            for (const name of [...Object.keys(distances), ...selected]) {
                if (!candidates.some((n) => n.toLowerCase() === name.toLowerCase())) {
                    candidates.push(name);
                }
            }
        }
        const rows = [];
        let last;
        candidates.sort(
            (a, b) => (distances[a] ?? Infinity) - (distances[b] ?? Infinity) || a.localeCompare(b),
        );
        for (const name of candidates) {
            if (name === state.party) {
                continue;
            }
            const distance = distances[name];
            const title = distance === undefined ? "Сохранённые имена" : "Рядом · расстояние";
            if (title !== last) {
                rows.push(item(title, null, false));
                last = title;
            }
            const owner = Object.keys(state.plans).find((n) => n === name || state.plans[n].includes(name));
            const busy = key === "invitees" && owner && owner !== state.party;
            const label = [name, distance, busy ? "лидер " + owner : null]
                .filter((v) => v != null)
                .join("  ·  ");
            rows.push({
                ...item(label, null, !busy),
                person: name,
                checked: selected.some((n) => n.toLowerCase() === name.toLowerCase()),
            });
        }
        return rows;
    }
    for (const [key, title, owner] of [
        ["whitelist", "Белый список", "party-settings"],
        ["invitees", "Приглашать", "party-leader"],
        ["anchors", "Ведущие", "party-settings"],
    ]) {
        popup(
            key,
            title,
            party,
            "Настройки группы → " + title,
            nameItems(defaults({ id: 108, key: owner }), key),
            { owner },
        );
    }
    choice("distance", "Дистанция", party, "party-settings", 338, ranges, 2);
    choice("radius", "Радиус", party, "party-settings", 339, radii, 2);
    choice("mode", "Режим", party, "party-settings", 340, ["Совместно", "По приоритету"], 1);
    choice("loss", "Ожидание", party, "party-settings", 341, delays, 1);
    choice("return", "Возврат", party, "party-settings", 342, delays, 2);
    const branch = (name, to) => ({ ...item(name, to), branch: true });
    const mark = (name) => ({ name, checked: true });
    const actor = "Группа… → Персонаж";
    const movement = actor + " → Движение";
    const group = "Группа… → Группа";
    const basic = [
        "Сверить состав",
        branch("Роли профиля", "roles"),
        branch("Выбрать целью", "targets"),
        branch("Ассист · только выбор цели", "assist"),
        branch("Движение", "movement"),
    ];
    popup("actor", "Персонаж · лидер", commands, actor + " → лидер", [
        basic[0],
        item("Следуют за мной · Vega", null, false),
        ...basic.slice(1, 4),
        branch("Движение", "movement-free"),
        "Выйти из группы",
        branch("Передать лидерство", "transfer"),
        branch("Исключить из группы", "expel"),
    ]);
    popup("member", "Персонаж · участник", commands, actor + " → участник", [...basic, "Выйти из группы"]);
    popup("solo", "Вне группы · погиб", commands, actor + " → вне группы", [basic[1]]);
    popup("disagreement", "Разные данные о лидере", commands, actor + " → разногласие сессий", [
        basic[0],
        item("Окна расходятся по лидерству", null, false),
        ...basic.slice(1),
        "Выйти из группы",
    ]);
    popup("unavailable", "Нет доступных действий", commands, group + " → нет подходящих сессий", [
        item("Нет доступных действий", null, false),
    ]);
    popup("actor-dead", "Персонаж · погиб", commands, actor + " → погибший", [
        "Сверить состав",
        branch("Роли профиля", "roles"),
        "Выйти из группы",
    ]);
    popup("unknown", "Лидер неизвестен", commands, actor + " → нет подтверждения", [
        "Сверить состав",
        item("Сессия ещё не подтвердила лидера", null, false),
        ...basic.slice(1),
        "Выйти из группы",
    ]);
    popup(
        "roles",
        "Роли профиля",
        commands,
        actor + " → Роли профиля",
        roles.map((r, i) => (i === 3 ? mark(r) : r)),
    );
    popup("targets", "Выбрать целью", commands, actor + " → Выбрать целью", [
        "Ken · 34",
        mark("Aster · 62"),
        "Orion · 147",
        "Минимум HP % · Ken",
        "Минимум MP % · Aster",
    ]);
    popup("assist", "Ассист", commands, actor + " → Ассист · только выбор цели", ["★ Aster · 62 → #120"]);
    popup("transfer", "Передать лидерство", commands, actor + " → Передать лидерство", [
        "Ken · 34",
        "Vega · 62",
    ]);
    popup("expel", "Исключить из группы", commands, actor + " → Исключить из группы", [
        "Ken · 34",
        "Vega · 62",
    ]);
    popup("movement", "Движение", commands, movement, [
        branch("Шаблон следования", "template"),
        "Снять назначение движения",
        "Совместно",
        mark("По приоритету добавления"),
        branch("Ожидать ведущего", "wait"),
        branch("Возврат к приоритетному", "recover"),
        branch("Радиус", "move-radius"),
        branch("Aster · 62", "leader"),
        "Следовать · Ken · 34",
        "Следовать · Orion · 147",
    ]);
    popup("template", "Шаблон следования", commands, movement + " → Шаблон следования", [
        "Сохранить текущий…",
        "Удалить…",
    ]);
    for (const [key, title, rows, active] of [
        ["wait", "Ожидать ведущего", delays, 1],
        ["recover", "Возврат к приоритетному", delays, 2],
        ["move-radius", "Радиус движения", radii, 2],
        ["leader", "Ведущий · Aster", ["Снять", "Общий радиус", ...ranges.slice(1)], 3],
    ]) {
        popup(
            key,
            title,
            commands,
            movement + " → " + title,
            rows.map((r, i) => (active === i ? mark(r) : r)),
        );
    }
    const freeTemplate = branch("Шаблон следования", "template-free");
    popup("template-free", "Шаблон · без назначения", commands, movement + " → Шаблон следования", [
        "Применить…",
        "Удалить…",
    ]);
    popup("movement-free", "До назначения", commands, movement + " → свободен", [
        "Удерживать эту позицию…",
        freeTemplate,
        mark("Совместно"),
        "По приоритету добавления",
        branch("Радиус", "move-radius"),
        "Следовать · Ken · 34",
        "Следовать · Aster · 62",
    ]);
    for (const [key, title, desc] of [
        ["hold", "Удержание позиции", "Позиция [120, 640, 32] · радиус 80"],
        ["slot", "Место в строю", "Смещение места [120, 0] · радиус 48"],
        ["waiting", "Нет позиции", "Нет подтверждённой позиции или остановки"],
    ]) {
        popup(key, title, commands, movement + " → " + title, [
            branch("Шаблон следования", "template-delete"),
            ...(key === "waiting" ? [] : ["Снять назначение движения"]),
            item(desc, null, false),
        ]);
    }
    popup("template-delete", "Шаблон · в строю", commands, movement + " → Шаблон следования", ["Удалить…"]);
    const formations = ["Собраться у…", "Следовать группой за…", "Кольцо вокруг…", "Линия вдоль оси X у…"];
    popup("no-anchor", "Ожидание построения", commands, group + " → ведущий недоступен", [
        item("Aster · 62 · проверьте видимость и назначения", null, false),
        "Vega",
    ]);
    const moves = ["gather", "follow", "ring", "line"];
    popup("group", "Команды группы", commands, group, [
        ...formations.map((name, i) => branch(name, moves[i])),
        "Готовность участников",
        "Удерживать позиции группы…",
        branch("По ролям · только выбор цели", "tasks"),
        "Пауза всех ботов группы",
        "Продолжить всех ботов группы",
    ]);
    popup("group-moving", "Группа в движении", commands, group + " → есть назначения", [
        ...formations.map((name, i) => branch(name, moves[i])),
        "Готовность участников",
        "Снять назначения движения…",
        branch("По ролям · только выбор цели", "tasks"),
        "Пауза всех ботов группы",
        "Продолжить всех ботов группы",
    ]);
    formations.forEach((name, i) =>
        popup(moves[i], name, commands, group + " → " + name, ["Aster · 62", "Vega"]),
    );
    popup("tasks", "По ролям", commands, group + " → По ролям · только выбор цели", [
        "Цель основного ассиста или резерва · Vega → #120",
        ...[30, 60, 90].map((n) => "Лечение · HP < " + n + "% · Vega → #203"),
        ...[30, 60, 90].map((n) => item("Восстановление · MP < " + n + "% · нет пары", null, false)),
    ]);
    popup("launch", "Вход по роли", commands, "Группа… → Вход по роли", roles);
    const notices = [
        [
            "delete",
            "Удаление профиля",
            "ПКМ → Удалить…",
            "Удалить профиль? Учётная запись останется в Windows.",
        ],
        [
            "forget",
            "Забыть логин",
            "Профиль → Забыть логин…",
            "Удалить выбранный логин и пароль из Windows? Игровой аккаунт сохранится.",
        ],
        [
            "forget-ls",
            "Забыть запись LS",
            "Профиль → общая запись → Забыть логин…",
            "Удалить из Windows логин и пароль сценария 4? Для входа из сценариев потребуется сохранить их заново.",
        ],
        [
            "password",
            "Замена пароля",
            "Профиль → Сменить пароль → Сохранить",
            "Заменить сохранённый в Windows пароль для всех профилей выбранной записи? Пароль на сервере останется прежним.",
        ],
        [
            "create",
            "Создание персонажа",
            "Бот → Создать и войти…",
            "Создать персонажа Mira на LS [x10] для аккаунта №4 и войти в мир? Человек, воин, мужчина, стандартная внешность. Будет занят один слот.",
        ],
        [
            "create-ls",
            "Создание на LS",
            "Сценарии → 302 → Пуск",
            "Создать персонажа Nova на общей записи LS?",
        ],
        ["stop", "Остановка сценария", "Закрытие во время сценария", "Остановить сценарий и закрыть окно?"],
        [
            "replace",
            "Замена регионов",
            "Подготовка карты → Продолжить",
            "Заменить существующий набор регионов после подготовки?",
        ],
        [
            "partial",
            "Частичная карта",
            "Геодата → доступны не все регионы",
            "Нет ресурсов для регионов 17_22. Подключить 2 готовых регионов вместо полной карты?",
        ],
        [
            "assign",
            "Значок класса",
            "Текстуры → Значок класса",
            "Назначить «skill0001» профессии Human Fighter?",
        ],
        [
            "discard",
            "Отмена изменений",
            "Группа… → сменить профиль или закрыть",
            "Отменить несохранённые изменения этого профиля?",
        ],
        [
            "exit",
            "Выход",
            "Бот → Выход при активных сессиях",
            "Остановить активные сессии и выйти из Eidolon?",
        ],
        [
            "restore",
            "Восстановление",
            "Запуск после сбоя",
            "Не подтверждено завершение попыток:\nMira\n\nПроверьте, что прежние окна игры закрыты. Подтвердить проверку и продолжить без автоматического запуска?",
        ],
        [
            "failure",
            "Ошибка",
            "Пример отказа · общий шаблон",
            "ERR-IG-022: состояние изменилось. Откройте меню заново.",
        ],
        ["info", "Уведомление", "Пример уведомления · общий шаблон", "Дождитесь окончания подготовки карты."],
    ];
    notices.push([
        "publish",
        "Публикация карты",
        "Сценарии → 11 → неполный набор",
        "Нет ресурсов для регионов 17_22. Опубликовать 2 готовых регионов и заменить базу в C:\\Bot\\data?\n«Нет» сохранит только черновик.",
    ]);
    for (const [key, title, route, message] of notices) {
        page(key, title, prompts, route, null, "notice", { message });
    }
    const index = Object.fromEntries(pages.map((p) => [p.key, p]));
    const esc = (s) =>
        String(s)
            .replaceAll("&", "&amp;")
            .replaceAll("<", "&lt;")
            .replaceAll(">", "&gt;")
            .replaceAll('"', "&quot;");
    const paper = "#faf4ec",
        ink = "#233244",
        muted = "#7c8792",
        line = "#afb9bf",
        selected = "#ccebd5";
    function rect(x, y, w, h, fill = "white", stroke = "none", r = 0) {
        return `<rect x="${x}" y="${y}" width="${w}" height="${h}" rx="${r}" fill="${fill}" stroke="${stroke}"/>`;
    }
    function text(x, y, value, size = 13, color = ink, align = "start", weight = 400) {
        return `<text x="${x}" y="${y}" font-size="${size}" text-anchor="${align}" font-weight="${weight}" fill="${color}">${esc(value)}</text>`;
    }
    function wrap(s, width) {
        return s.split("\n").flatMap((line) => {
            const lines = [""];
            for (const word of line.split(" ")) {
                if (lines.at(-1) && lines.at(-1).length + word.length + 1 > width) {
                    lines.push("");
                }
                lines[lines.length - 1] = (lines.at(-1) + " " + word).trim();
            }
            return lines;
        });
    }
    function hit(x, y, w, h, key, name) {
        return `<g data-action="${esc(key)}" role="button" aria-label="${esc(name)}" tabindex="0"><title>${esc(name)}</title>${rect(x, y, w, h, "transparent", "none", 3)}</g>`;
    }
    function frame(title, w, h, body) {
        return `<svg xmlns:xlink="http://www.w3.org/1999/xlink" xmlns="http://www.w3.org/2000/svg" width="${w}" height="${h}" viewBox="0 0 ${w} ${h}" font-family="Segoe UI, Arial, sans-serif" role="group" aria-label="${esc(title)}">
<title>${esc(title)}</title>
${body.join("\n")}
</svg>`;
    }

    function popupSvg(p, s) {
        const choices = (s.options ?? p.items).map((x) => (typeof x === "string" ? { name: x } : x));
        const columns = p.key === "classes" ? 4 : 1;
        const length = Math.ceil(choices.length / columns);
        const width =
            columns > 1 ? 226 : Math.max(164, Math.max(...choices.map((c) => c.name.length)) * 8 + 66);
        const height = columns > 1 ? 24 : 29;
        const body = [rect(1, 1, width * columns + 8, height * length + 8, "#fdfdfd", line, 6)];
        choices.forEach(({ name, enabled, checked, branch }, i) => {
            const x = 5 + Math.floor(i / length) * width,
                y = 5 + (i % length) * height;
            if (name === "-") {
                body.push(rect(x + 5, y + 14, width - 10, 1, line));
                return;
            }
            const active = p.field && (s.choice ?? p.selected) === i;
            if (active) {
                body.push(rect(x, y, width, height, selected, "none", 3));
            }
            if (checked) {
                body.push(text(x + 7, y + 19, "✓", 14));
            }
            body.push(text(x + 26, y + height / 2 + 4, name, 13, enabled === false ? muted : ink));
            if (branch) {
                body.push(text(x + width - 18, y + 20, "›", 20));
            }
            if (enabled !== false) {
                body.push(hit(x, y, width, height, "item:" + i, name));
            }
        });
        return frame(p.title, width * columns + 10, length * height + 10, body);
    }
    function noticeSvg(p, s) {
        const lines = wrap(s.message ?? p.message, 52);
        const h = 138 + lines.length * 19,
            ok = ["info", "failure"].includes(p.key);
        const box = [
            rect(1, 1, 438, h - 2, "white", line, 7),
            text(15, 23, "Eidolon"),
            text(413, 23, "×", 18),
            hit(401, 2, 35, 30, "back", "Закрыть"),
            rect(2, h - 58, 436, 56, "#f5f5f5"),
        ];
        if (!ok) {
            box.push(button(230, h - 44, 94, 30, "Да", "yes"));
        }
        box.push(button(332, h - 44, 94, 30, ok ? "ОК" : "Нет", "back", true));
        lines.forEach((v, i) => box.push(text(22, 61 + i * 19, v, 14)));
        return frame(p.title, 440, h, box);
    }
    function button(x, y, w, h, title, key, active = false, disabled = false) {
        return (
            rect(
                x,
                y,
                w,
                h,
                active ? selected : disabled ? "#f6f4f0" : "#fdfdfd",
                active ? "#528371" : line,
                3,
            ) +
            text(x + w / 2, y + h / 2 + 4, title, 13, disabled ? muted : ink, "middle") +
            (disabled ? "" : hit(x, y, w, h, key, title))
        );
    }
    const iconPaths = {
        120: "M4 12H20M12 4V20",
        123: "M6 4L19 12 6 20Z",
        124: "M5 5H19V19H5Z",
        129: "M8 5V19M16 5V19",
        126: "M3 5H5M9 5H21M3 12H5M9 12H21M3 19H5M9 19H21",
        125: "M2 5H9L12 8H22V19H2ZM3 10H21",
        170: "M12 2V5M12 19V22M2 12H5M19 12H22M5 5L7 7M17 17L19 19M5 19L7 17M17 7L19 5M5 12A7 7 0 1 1 19 12A7 7 0 1 1 5 12M9 12A3 3 0 1 0 15 12A3 3 0 1 0 9 12",
    };
    function resources(x, y, values) {
        return values
            .map((n, i) =>
                n === null
                    ? ""
                    : rect(x, y + i * 5, 46, 4, "#f7f6f3") +
                      rect(x, y + i * 5, (n * 46) / 100, 4, ["#f2b51c", "#da353e", "#2482ec"][i]),
            )
            .join("");
    }
    const symbols = `<defs><g id="markers">
  <title>Индикаторы сессии, игрок, смерть, разрыв связи и лидер</title>
  <defs>
    <radialGradient id="online" cx=".34" cy=".23" r=".8">
      <stop stop-color="#a5ffad"/><stop offset=".52" stop-color="#16dc64"/><stop offset="1" stop-color="#008336"/>
    </radialGradient>
    <radialGradient id="pause" cx=".34" cy=".23" r=".8">
      <stop stop-color="#c5f6ff"/><stop offset=".52" stop-color="#39baff"/><stop offset="1" stop-color="#0061cf"/>
    </radialGradient>
    <radialGradient id="error" cx=".34" cy=".23" r=".8">
      <stop stop-color="#ffb4a1"/><stop offset=".52" stop-color="#ff453f"/><stop offset="1" stop-color="#b70d29"/>
    </radialGradient>
    <radialGradient id="idle" cx=".34" cy=".23" r=".8">
      <stop stop-color="#e8eff5"/><stop offset=".52" stop-color="#a7b3bd"/><stop offset="1" stop-color="#647481"/>
    </radialGradient>
    <radialGradient id="pending" cx=".34" cy=".23" r=".8">
      <stop stop-color="#fff8ae"/><stop offset=".52" stop-color="#ffc231"/><stop offset="1" stop-color="#d05b00"/>
    </radialGradient>
    <linearGradient id="silver" x2=".28" y2="1">
      <stop stop-color="#fbfdff"/><stop offset=".48" stop-color="#c1cad4"/><stop offset="1" stop-color="#798595"/>
    </linearGradient>
    <linearGradient id="jacket" x2=".22" y2="1">
      <stop stop-color="#99c6eb"/><stop offset="1" stop-color="#355889"/>
    </linearGradient>
    <linearGradient id="gold" x2=".15" y2="1">
      <stop stop-color="#fff5a2"/><stop offset=".55" stop-color="#ffc62b"/><stop offset="1" stop-color="#ca6600"/>
    </linearGradient>
    <path id="chain" d="M11 14l-6 6a5 5 0 0 0 7 7l6-6M14 11l6-6a5 5 0 0 1 7 7l-6 6"/>
  </defs>
  <g transform="translate(0 0)">
    <ellipse cx="16" cy="24" rx="11" ry="5" fill="#17283c" opacity=".23"/>
    <circle cx="16" cy="15" r="11.5" stroke="#005329" stroke-width="2" fill="url(#online)"/>
    <path d="M9 13Q13 5 20 9" stroke="#fff" stroke-opacity=".73" stroke-width="2.4" stroke-linecap="round" fill="none"/>
  </g>
  <g transform="translate(32 0)">
    <ellipse cx="16" cy="24" rx="11" ry="5" fill="#17283c" opacity=".23"/>
    <circle cx="16" cy="15" r="11.5" stroke="#003976" stroke-width="2" fill="url(#pause)"/>
    <path d="M9 13Q13 5 20 9" stroke="#fff" stroke-opacity=".73" stroke-width="2.4" stroke-linecap="round" fill="none"/>
  </g>
  <g transform="translate(64 0)">
    <ellipse cx="16" cy="24" rx="11" ry="5" fill="#17283c" opacity=".23"/>
    <circle cx="16" cy="15" r="11.5" stroke="#861021" stroke-width="2" fill="url(#error)"/>
    <path d="M9 13Q13 5 20 9" stroke="#fff" stroke-opacity=".73" stroke-width="2.4" stroke-linecap="round" fill="none"/>
  </g>
  <g transform="translate(96 0)">
    <ellipse cx="16" cy="24" rx="11" ry="5" fill="#17283c" opacity=".23"/>
    <circle cx="16" cy="15" r="11.5" stroke="#425460" stroke-width="2" fill="url(#idle)"/>
    <path d="M9 13Q13 5 20 9" stroke="#fff" stroke-opacity=".73" stroke-width="2.4" stroke-linecap="round" fill="none"/>
  </g>
  <g transform="translate(128 0)">
    <ellipse cx="16" cy="24" rx="11" ry="5" fill="#17283c" opacity=".23"/>
    <circle cx="16" cy="15" r="11.5" stroke="#873c04" stroke-width="2" fill="url(#pending)"/>
    <path d="M9 13Q13 5 20 9" stroke="#fff" stroke-opacity=".73" stroke-width="2.4" stroke-linecap="round" fill="none"/>
  </g>
  <g transform="translate(160 0)" stroke="#364963" stroke-width="2">
    <path d="M3 27q1-11 13-11t13 11q-13 5-26 0Z" fill="url(#jacket)"/>
    <circle cx="16" cy="10" r="7.5" fill="url(#silver)"/>
    <path d="M11 19l5 6 5-6" fill="#f3f8ff" stroke-width="1.5"/>
  </g>
  <g transform="translate(192 0)">
    <path d="M9 23Q3 22 3 14C3-2 29-2 29 14Q29 22 23 23L22 29H10Z" fill="url(#silver)" stroke="#4e5969" stroke-width="2"/>
    <path d="M7 11Q10 4 19 6" fill="none" stroke="#fff" stroke-width="2" stroke-linecap="round"/>
    <g fill="#45505f">
      <ellipse cx="10.5" cy="15" rx="4" ry="3.8"/><ellipse cx="21.5" cy="15" rx="4" ry="3.8"/>
      <path d="M16 17l-2.5 5h5ZM12.5 24h2v5h-2ZM17.5 24h2v5h-2Z"/>
    </g>
  </g>
  <g transform="translate(224 0)" fill="none" stroke-linecap="round">
    <use xlink:href="#chain" stroke="#85152a" stroke-width="6"/>
    <use xlink:href="#chain" stroke="#ff453c" stroke-width="3.5"/>
    <use xlink:href="#chain" transform="translate(-.6 -.8)" stroke="#ffb5a2" stroke-width="1.2"/>
    <path d="M4 4l4 4m16 16 4 4M3 11h2m22 10h2M11 3v2m10 22v2" stroke="#dc1725" stroke-width="2.6"/>
  </g>
  <g transform="translate(256 0)" stroke="#874900" stroke-width="2" stroke-linejoin="round">
    <path d="M3 9l7 6 6-11 6 11 7-6-4 17H7Z" fill="url(#gold)"/>
    <rect x="6" y="23" width="20" height="5" rx="1.5" fill="url(#gold)"/>
    <g fill="#ffe677" stroke-width="1.5"><circle cx="3" cy="9" r="2"/><circle cx="29" cy="9" r="2"/><circle cx="16" cy="4" r="2"/></g>
    <path d="M16 12l3 5-3 4-3-4Z" fill="#c62632" stroke-width="1"/>
    <path d="M8 24h16" stroke="#fff6ae" stroke-width="1.4"/>
  </g>
</g></defs>
<defs>
<g id="class-Aster">
    <title>Silver Ranger</title>
    <rect width="16" height="16" fill="#141820"/><rect x="1" y="1" width="14" height="14" fill="#242c3a"/>
    <path d="M11 3h1v1h-1ZM12 3h1v1h-1ZM13 3h1v1h-1ZM10 4h1v1h-1ZM11 4h1v1h-1ZM12 4h1v1h-1ZM13 4h1v1h-1ZM11 5h1v1h-1ZM12 5h1v1h-1ZM13 5h1v1h-1ZM12 6h1v1h-1ZM13 6h1v1h-1ZM12 7h1v1h-1ZM13 7h1v1h-1ZM13 8h1v1h-1ZM5 9h1v1h-1ZM13 9h1v1h-1ZM4 10h1v1h-1ZM12 10h1v1h-1ZM13 10h1v1h-1ZM3 11h1v1h-1ZM12 11h1v1h-1ZM13 11h1v1h-1ZM2 12h1v1h-1ZM3 12h1v1h-1ZM10 12h1v1h-1ZM11 12h1v1h-1ZM2 13h1v1h-1ZM3 13h1v1h-1ZM4 13h1v1h-1ZM5 13h1v1h-1ZM6 13h1v1h-1ZM7 13h1v1h-1ZM8 13h1v1h-1ZM9 13h1v1h-1Z" fill="#71adff"/>
    <path d="M6 2h1v1h-1ZM7 2h1v1h-1ZM11 2h1v1h-1ZM12 2h1v1h-1ZM13 2h1v1h-1ZM8 3h1v1h-1ZM9 3h1v1h-1ZM10 3h1v1h-1ZM9 5h1v1h-1ZM8 6h1v1h-1ZM10 6h1v1h-1ZM7 7h1v1h-1ZM6 8h1v1h-1Z" fill="#fff9e0"/>
  </g>
<g id="class-Ken">
    <title>Paladin</title>
    <rect width="16" height="16" fill="#141820"/><rect x="1" y="1" width="14" height="14" fill="#242c3a"/>
    <path d="M7 3h1v1h-1ZM8 3h1v1h-1ZM5 4h1v1h-1ZM6 4h1v1h-1ZM7 4h1v1h-1ZM8 4h1v1h-1ZM9 4h1v1h-1ZM10 4h1v1h-1ZM3 5h1v1h-1ZM4 5h1v1h-1ZM8 5h1v1h-1ZM12 5h1v1h-1ZM3 6h1v1h-1ZM4 6h1v1h-1ZM8 6h1v1h-1ZM12 6h1v1h-1ZM3 7h1v1h-1ZM4 7h1v1h-1ZM8 7h1v1h-1ZM12 7h1v1h-1ZM3 8h1v1h-1ZM4 8h1v1h-1ZM8 8h1v1h-1ZM12 8h1v1h-1ZM4 9h1v1h-1ZM5 9h1v1h-1ZM8 9h1v1h-1ZM11 9h1v1h-1ZM4 10h1v1h-1ZM5 10h1v1h-1ZM8 10h1v1h-1ZM11 10h1v1h-1ZM5 11h1v1h-1ZM6 11h1v1h-1ZM8 11h1v1h-1ZM10 11h1v1h-1ZM6 12h1v1h-1ZM7 12h1v1h-1ZM8 12h1v1h-1ZM9 12h1v1h-1ZM7 13h1v1h-1ZM8 13h1v1h-1Z" fill="#ffca55"/>
    <path d="M7 2h1v1h-1ZM8 2h1v1h-1ZM5 3h1v1h-1ZM6 3h1v1h-1ZM9 3h1v1h-1ZM10 3h1v1h-1ZM3 4h1v1h-1ZM4 4h1v1h-1ZM11 4h1v1h-1ZM12 4h1v1h-1Z" fill="#fff9e0"/>
  </g>
<g id="class-Vega">
    <title>Bishop</title>
    <rect width="16" height="16" fill="#141820"/><rect x="1" y="1" width="14" height="14" fill="#242c3a"/>
    <path d="M7 4h1v1h-1ZM8 4h1v1h-1ZM7 5h1v1h-1ZM8 5h1v1h-1ZM7 6h1v1h-1ZM8 6h1v1h-1ZM3 7h1v1h-1ZM4 7h1v1h-1ZM5 7h1v1h-1ZM6 7h1v1h-1ZM7 7h1v1h-1ZM8 7h1v1h-1ZM9 7h1v1h-1ZM10 7h1v1h-1ZM11 7h1v1h-1ZM12 7h1v1h-1ZM3 8h1v1h-1ZM4 8h1v1h-1ZM5 8h1v1h-1ZM6 8h1v1h-1ZM7 8h1v1h-1ZM8 8h1v1h-1ZM9 8h1v1h-1ZM10 8h1v1h-1ZM11 8h1v1h-1ZM12 8h1v1h-1ZM7 9h1v1h-1ZM8 9h1v1h-1ZM7 10h1v1h-1ZM8 10h1v1h-1ZM7 11h1v1h-1ZM8 11h1v1h-1ZM7 12h1v1h-1ZM8 12h1v1h-1Z" fill="#ffca55"/>
    <path d="M7 3h1v1h-1ZM8 3h1v1h-1ZM3 6h1v1h-1ZM4 6h1v1h-1ZM5 6h1v1h-1ZM6 6h1v1h-1ZM9 6h1v1h-1ZM10 6h1v1h-1ZM11 6h1v1h-1ZM12 6h1v1h-1Z" fill="#fff9e0"/>
  </g>
</defs>`;
    function marker(x, y, id, dim = false) {
        return `<svg x="${x}" y="${y}" width="16" height="16" viewBox="${id * 32} 0 32 32" opacity="${dim ? 0.5 : 1}" overflow="hidden"><use xlink:href="#markers"/></svg>`;
    }
    function roster(s, x, y, w) {
        const result = [symbols];
        const rows = s.empty
            ? []
            : s.idle
              ? ["Не запущены", ...people]
              : ["Группа 1", "Aster", "Vega", "Ken", "Без группы", "Orion", "Не запущены", "Mira"];
        let hidden = false;
        for (const name of rows) {
            const header = !people.includes(name) && name !== "Ken";
            if (header) {
                hidden = s.collapsed?.includes(name);
                result.push(
                    text(x + 6, y + 17, (hidden ? "+  " : "−  ") + name, 13, ink, "start", 600),
                    hit(x, y, w, 23, "fold:" + name, name),
                );
            } else if (!hidden) {
                const off = s.idle || name === "Mira",
                    dead = !off && name === "Orion",
                    guest = name === "Ken";
                const status = guest ? 5 : off ? 3 : s.paused && s.name === name ? 1 : 0;
                result.push(
                    rect(x + 1, y, w - 2, 23, dead ? "#ffebe8" : s.name === name ? selected : "white"),
                );
                result.push(marker(x + 3, y + 4, status, off));
                if (!off && name === "Aster") {
                    result.push(marker(x + 25, y + 4, 8));
                }
                if (off || dead) {
                    result.push(marker(x + 22, y + 4, off ? 7 : 6, off));
                }
                if (!off && !dead) {
                    result.push(`<use x="${x + 44}" y="${y + 4}" xlink:href="#class-${name}"/>`);
                }
                result.push(text(x + 64, y + 17, name, 13, off ? "#b3b8bd" : dead ? "#bb3842" : ink));
                if (!off) {
                    result.push(
                        resources(
                            x + w - 52,
                            y + 5,
                            dead
                                ? [null, 0, 45]
                                : guest
                                  ? [47, 85, 27]
                                  : name === "Vega"
                                    ? [88, 65, 58]
                                    : [75, 100, 86],
                        ),
                    );
                }
                result.push(hit(x, y, w, 23, "person:" + name, name));
                if (!off) {
                    result.push(hit(x + w - 54, y, 52, 23, "bars:" + name, "CP / HP / MP"));
                }
            } else {
                continue;
            }
            y += 23;
        }
        return result.join("");
    }
    function defaults(p) {
        const s = {
            name: "Aster",
            party: "Vega",
            scenario: 302,
            tab: 190,
            links: ["Aster", "Orion"],
            link: 0,
            texture: 0,
            offset: 0,
            fields: {},
            checks: {},
            changed: false,
        };
        if (p.id === 101) {
            s.idle = p.key === "idle" || p.key === "empty";
            s.empty = p.key === "empty";
            if (p.key === "party-list") {
                s.tab = 192;
                s.tooltip = "Ken";
                s.name = "Vega";
            }
            if (s.idle) {
                s.name = "Mira";
            }
            s.fields[111] = "По имени";
        }
        if (p.key === "profile-edit") {
            s.fields = { 130: "demo04", 134: "Mira" };
        }
        if (p.key === "scenario-list") {
            s.scenario = 3;
        }
        if (p.key === "scenarios") {
            s.scroll = scenarios.length - 8;
        }
        if (p.id === 105) {
            s.fields = { 160: "C:\\Bot\\data", 162: "C:\\L2CAT", 163: "17_22 18_22" };
        }
        if (p.id === 106) {
            s.fields = {
                171: "C:\\L2CAT",
                161: hotkeys[0],
                146: "Общая база: C:\\Bot\\data\\interlude.geodata.db",
            };
        }
        if (p.id === 107) {
            s.fields = { 204: classes[0] };
        }
        if (p.id === 108) {
            s.plans = { Aster: ["Vega"], Mira: [] };
            if (p.key === "party-leader") {
                s.party = "Aster";
                s.links = [];
            }
            s.invited = [...(s.plans[s.party] ?? [])];
            s.fields = {
                354: people.filter((n) => n !== s.party).join(", "),
                338: ranges[2],
                339: "180",
                340: p.key === "joint" ? "Совместно" : "По приоритету",
                341: "1 с",
                342: "2 с",
            };
            s.checks = { [s.party === "Aster" ? 310 : 313]: true, 353: Boolean(s.plans[s.party]) };
        }
        return s;
    }
    function scenarioHint(n) {
        if (n === 4) {
            return "Сохранение меняет общую запись LS для сценариев и профилей, которые её используют.";
        }
        if (n === 6) {
            return "Клиент откроется без передачи реквизитов. Дождитесь повторной проверки стадии входа.";
        }
        if (n === 9) {
            return "Откроется папка последней игровой попытки.";
        }
        if (n === 11) {
            return "Укажите папку базы. Для подготовки новой карты потребуется папка клиента или L2J.";
        }
        if (n === 302) {
            return "Будет использована общая запись LS. Укажите имя до 16 символов. Новый персонаж останется на сервере.";
        }
        if ([7, 10, 12, 99].includes(n)) {
            return "Общая запись LS из действия 4. Сценарий может писать в общий чат. Кнопка «Стоп» завершает весь запуск.";
        }
        return "Используется общая запись LS из действия 4. Выбор строки на основной панели не меняет этот аккаунт.";
    }
    function textureNames(s) {
        return Array.from({ length: 32 }, (_, i) => "skill" + String(i + 1).padStart(4, "0")).filter((n) =>
            n.includes((s.fields[200] || "").toLowerCase()),
        );
    }
    function values(p, s) {
        const v = { ...s.fields };
        if (p.id === 101) {
            const state =
                s.idle || s.name === "Mira"
                    ? "Остановлен · Отключён"
                    : (s.name === "Orion" && !s.alive ? "Мёртв · " : "") +
                      "В мире · Подключён" +
                      (s.paused ? " · Пауза" : "");
            v[114] = s.empty
                ? "Нажмите +, чтобы добавить персонажа."
                : s.tab === 192
                  ? s.idle || s.name === "Mira"
                      ? "Данные сессии появятся после запуска бота."
                      : "Сессия 2 · PID 3140 · поколение 1 · объект 120\nЖурнал: C:\\Bot\\logs\\panel-3140"
                  : (s.idle || s.name === "Mira"
                        ? ""
                        : "Позиция [120, 640, 32] · Цель 0 · Игроки 2 · NPC 8\nНа земле 0 · Инвентарь 11 · Исключены 0 · Ревизия 75\n") +
                    s.name +
                    " · " +
                    state;
        }
        if (p.id === 102) {
            v[137] = s.fields[130]?.startsWith("demo")
                ? "Пароль сохранён в Windows. Его замена действует для всех профилей этой записи."
                : "Введите логин и пароль или выберите сохранённый логин.";
        }
        if (p.id === 103) {
            v[141] = scenarioHint(s.scenario);
        }
        if (p.id === 107) {
            const names = textureNames(s);
            v[203] = names[s.texture] ? "32 × 32\n" + names[s.texture] : "";
            v[209] = names.length
                ? s.offset + 1 + " – " + Math.min(s.offset + 16, names.length)
                : "Нет совпадений";
        }
        if (p.id === 108) {
            v[302] = "Роли · " + s.party;
            roles.forEach((role, i) => (v[i + 310] = role));
            const assigned = Object.keys(s.plans).find((n) => s.plans[n].includes(s.party));
            v[330] = s.checks[353] ? s.invited.join(", ") : "";
            v[361] = assigned
                ? "Занят в списке " + assigned + ". Сначала снимите назначение."
                : s.checks[353]
                  ? "Выбрано " + s.invited.length + " из 8 · повторный инвайт после выхода."
                  : "Лидер собирает свою группу по списку.";
            v[355] = !v[354].trim()
                ? "Список пуст. Приём вручную."
                : assigned &&
                    !v[354]
                        .toLowerCase()
                        .split(/[,;]+/)
                        .some((n) => n.trim() === assigned.toLowerCase())
                  ? "Лидер исключён. Приём вручную."
                  : "Свои по умолчанию · снимите лишние отметки.";
            v[343] =
                v[340] === "Совместно"
                    ? "Совместно · держать дистанцию до всех ведущих."
                    : "Верхний ведущий — основной, остальные в резерве.";
            v[301] =
                s.party === "Mira"
                    ? "Остановлен"
                    : s.party === "Orion"
                      ? "В мире\nВне группы"
                      : "В мире\n" +
                        (s.changed ? "Есть изменения · сохраните настройки\n" : "") +
                        "Автоприём · по сохранённому списку\nЛидер · Aster  /  В группе · 3\nДобыча · Нашедшему (0) · только просмотр\n" +
                        (s.moving ? "Ведущие · Aster" : "Без назначения движения") +
                        (s.plans[s.party]?.length ? "\nПлан · " + s.plans[s.party].join(", ") : "");
        }
        return v;
    }

    function list(c, s, x, y, w, h) {
        const key = Number(c.key);
        if (key === 113) {
            return roster(s, x, y, w);
        }
        let rows = [],
            active = -1,
            action = "row",
            offset = 0,
            step = 22;
        if (key === 300) {
            rows = [
                ["Aster", "Ассист", s.plans.Aster ? "Да" : "—", "—"],
                ["Vega", "Лечение", s.plans.Vega ? "Да" : "—", "Aster, Orion"],
                ["Orion", "Урон", s.plans.Orion ? "Да" : "—", "Vega"],
                ["Mira", "Бафы", s.plans.Mira ? "Да" : "—", "—"],
            ];
            active = people.indexOf(s.party);
            action = "party";
            step = 24;
        } else if (key === 140) {
            rows = scenarios;
            action = "scenario";
            active = rows.findIndex((r) => parseInt(r) === s.scenario);
            offset = s.scroll ?? Math.min(rows.length - 8, Math.max(0, active - 6));
            step = 21;
        } else if (key === 201) {
            rows = textureNames(s).map((n) => n + "  ·  Icon.utx");
            offset = s.offset;
            active = s.texture;
            step = 21;
            action = "texture";
        } else if (key === 337) {
            rows = s.links.map(
                (n, i) => n + " · " + (s.distances?.[n] ?? (n === "Aster" ? "60–180" : "Общий")),
            );
            active = s.link;
            action = "link";
        }
        const visible = Math.floor((h - 2) / step);
        const parts = [];
        rows.slice(offset, offset + visible).forEach((row, i) => {
            const top = y + 1 + i * step;
            const pos = offset + i;
            if (active === pos) {
                parts.push(rect(x + 1, top, w - 13, step, selected));
            }
            if (Array.isArray(row)) {
                row.forEach((v, k) => parts.push(text(x + [6, 110, 206, 300][k], top + 16, v)));
            } else {
                parts.push(text(x + 6, top + 15, row));
            }
            parts.push(hit(x + 1, top, w - 13, step, action + ":" + pos, Array.isArray(row) ? row[0] : row));
        });
        if (rows.length > visible) {
            const track = h - 35;
            parts.push(
                rect(x + w - 13, y + 1, 12, h - 2, "#f8f8f8"),
                rect(
                    x + w - 10,
                    y + 17 + (track * offset) / rows.length,
                    6,
                    (track * visible) / rows.length,
                    "#b6babe",
                    "none",
                    3,
                ),
            );
            if (key === 140) {
                for (const [direction, t] of [
                    ["up", y + 1],
                    ["down", y + h - 17],
                ]) {
                    parts.push(
                        text(x + w - 12, t + 12, direction === "up" ? "▴" : "▾"),
                        hit(x + w - 14, t, 14, 16, direction, "Прокрутить"),
                    );
                }
            }
        }
        return parts.join("");
    }
    function disabled(id, k, s) {
        if (id === 101) {
            const off = s.idle || s.name === "Mira";
            if ([126, 170].includes(k)) {
                return !s.idle;
            }
            if (k === 191) {
                return s.empty;
            }
            if (k === 123) {
                return s.empty || !off;
            }
            if ([124, 129].includes(k)) {
                return off;
            }
        }
        if (id === 102) {
            const saved = s.fields[130]?.startsWith("demo");
            if (k === 133) {
                return saved && !s.checks[135];
            }
            if ([135, 136].includes(k)) {
                return !saved;
            }
        }
        if (id === 103) {
            return k === 145 ? !s.running : k === 144 && s.running;
        }
        if (id === 107) {
            if (k === 207) {
                return !s.offset;
            }
            if (k === 208) {
                return textureNames(s).length <= s.offset + 16;
            }
            if (k === 205 || k === 206) {
                return !textureNames(s).length;
            }
        }
        if (id === 108) {
            if (k === 353) {
                return Object.values(s.plans).some((names) => names.includes(s.party));
            }
            if (k === 330 || k === 360) {
                return !s.checks[353];
            }
            if (k === 333) {
                return s.link <= 0;
            }
            if (k === 334) {
                return s.link >= s.links.length - 1;
            }
            if ([335, 338, 339, 340].includes(k)) {
                return !s.links.length;
            }
            if ([341, 342].includes(k)) {
                return !s.links.length || s.fields[340] === "Совместно";
            }
            if ([356, 357, 358].includes(k)) {
                return (
                    s.changed || (k === 357 && !groups.includes(s.party)) || (k === 356 && s.party === "Mira")
                );
            }
            if (k === 351) {
                return s.changed || !s.links.length || !groups.includes(s.party);
            }
            if (k === 352 || k === 336) {
                return !s.moving;
            }
        }
        return false;
    }
    function draw(key, state) {
        const p = index[key];
        const s = state ?? defaults(p);
        if (p.type === "menu") {
            return popupSvg(p, s);
        }
        if (p.type === "notice") {
            return noticeSvg(p, s);
        }
        const win = windows[p.id];
        const extra = p.id === 101 ? s.extra || 0 : 0;
        const w = win.w + extra,
            h = win.h + (p.id === 101 ? 60 : 36),
            top = h - win.h;
        const out = [
            rect(1, 1, w - 2, h - 2, paper, line, 8),
            rect(2, 2, w - 4, 31, "#f1f5f8", "none", 6),
            text(12, 23, win.caption, 14),
            text(w - 26, 23, "×", 18),
            hit(w - 42, 2, 40, 30, "back", "Закрыть"),
        ];
        if (p.id === 101) {
            out.push(
                text(w - 115, 22, "—      □", 14),
                rect(2, 34, w - 4, 24),
                text(11, 51, "Бот"),
                hit(2, 34, 48, 24, "bot", "Бот"),
            );
        }
        const fields = values(p, s);
        for (const c of win.controls) {
            const k = Number(c.key);
            if (p.id === 103 && [142, 143].includes(k) && s.scenario !== 302) {
                continue;
            }
            const x = c.x + (c.x >= 208 ? extra : 0),
                y = c.y + top,
                b = c.w + ([111, 113].includes(k) ? extra : 0),
                d = c.h;
            const action = "control:" + c.key;
            const label = fields[c.key] ?? c.label;
            const off = disabled(p.id, k, s);
            const color = off ? muted : ink;
            const hints = {
                120: "Добавить персонажа",
                123: "Войти в мир",
                129: "Пауза / продолжить",
                124: "Остановить бота",
            };
            const title = hints[k] ?? label;
            const touch = off ? "" : hit(x, y, b, d, action, title || "Поле " + c.key);
            switch (c.kind) {
                case "CONTROL":
                    if (k === 194) {
                        out.push(rect(x + 2, y, 1, d, line), touch);
                    } else if (k === 202) {
                        out.push(rect(x, y, b, d, "#f0ebe4", line, 2));
                        if (fields[203]) {
                            const cx = x + b / 2,
                                cy = y + d / 2;
                            out.push(
                                rect(
                                    cx - 36,
                                    cy - 36,
                                    72,
                                    72,
                                    ["#215574", "#744647", "#59467d"][s.texture % 3],
                                    "#373751",
                                    6,
                                ),
                                text(cx, cy + 18, ["✦", "✧", "❖"][s.texture % 3], 52, "#f8df98", "middle"),
                            );
                        }
                    } else if (k === -1) {
                        out.push(rect(x, y, 1, d, line));
                    } else {
                        out.push(
                            `<path transform="translate(${x + b / 2 - 12} ${y + d / 2 - 12})" d="${iconPaths[k === 129 && s.paused ? 123 : k]}" stroke="${color}" fill="none" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>`,
                            touch,
                        );
                    }
                    break;
                case "GROUPBOX":
                    out.push(
                        rect(x, y + 9, b, d - 9, "none", "#c6beb4", 3),
                        rect(x + 8, y, Math.min(label.length * 7.7 + 10, b - 16), 18, paper),
                        text(x + 12, y + 13, label, 13, ink, "start", 600),
                    );
                    break;
                case "AUTOCHECKBOX":
                    out.push(
                        rect(
                            x,
                            y + d / 2 - 7,
                            14,
                            14,
                            s.checks[k] ? "#446f88" : "white",
                            off ? "#c3c6c6" : "#66818a",
                            2,
                        ),
                        text(x + 20, y + d / 2 + 4, label, 13, color),
                        touch,
                    );
                    if (s.checks[k]) {
                        out.push(text(x + 1, y + d / 2 + 5, "✓", 14, "white"));
                    }
                    break;
                case "AUTORADIOBUTTON":
                case "PUSHBUTTON":
                case "DEFPUSHBUTTON":
                    out.push(
                        button(x, y, b, d, label, action, s.tab === k || c.kind === "DEFPUSHBUTTON", off),
                    );
                    break;
                case "COMBOBOX":
                    out.push(
                        rect(x, y, b, d, off ? "#f3efeb" : "white", line, 2),
                        text(x + 6, y + 18, label, 13, color),
                        text(x + b - 18, y + 18, "▾", 13, color),
                    );
                    if (k === 130) {
                        out.push(
                            hit(x, y, b - 27, d, "edit:130", "Логин"),
                            hit(x + b - 27, y, 27, d, action, "Список логинов"),
                        );
                    } else {
                        out.push(touch);
                    }
                    break;
                case "LISTBOX":
                    out.push(rect(x, y, b, d, "white", line), list(c, s, x, y, b, d));
                    break;
                case "EDITTEXT":
                case "LTEXT": {
                    const edit = c.kind === "EDITTEXT",
                        pad = edit ? 6 : 0;
                    if (edit) {
                        out.push(
                            rect(x, y, b, d, off ? "#f4f0ea" : c.readonly ? "#fffdf9" : "white", line, 2),
                        );
                    }
                    const lines = wrap(label, Math.max(2, Math.floor((b - 2 * pad) / 6.7)));
                    const content = lines
                        .slice(0, Math.max(1, Math.floor(d / 16)))
                        .map((l, i) => text(x + pad, y + (edit ? 18 : 14) + i * 17, l, 13, color))
                        .join("");
                    out.push(
                        `<svg x="${x}" y="${y}" width="${b}" height="${d}" viewBox="${x} ${y} ${b} ${d}" overflow="hidden">${content}</svg>`,
                    );
                    if (edit && !c.readonly && !off) {
                        out.push(hit(x, y, b, d, "edit:" + k, "Редактировать поле " + k));
                    }
                    break;
                }
                default:
                    throw Error(c.kind);
            }
        }
        if (s.tooltip && p.id === 101) {
            const hints = {
                Aster: ["CP 384/512", "HP 1250/1250", "MP 430/500"],
                Vega: ["CP 440/500", "HP 780/1200", "MP 290/500"],
                Ken: ["CP 241/510", "HP 952/1120", "MP 140/510"],
                Orion: ["HP 0/850", "MP 135/300"],
            };
            const rows = hints[s.tooltip] || [];
            const y = 130 + ["Aster", "Vega", "Ken", "", "Orion"].indexOf(s.tooltip) * 23;
            out.push(
                rect(201 + extra, y, 127, rows.length * 18 + 12, "#ffffed", "#827964", 4),
                ...rows.map((v, i) => text(211 + extra, y + 19 + i * 18, v)),
            );
        }
        return frame(p.title, w, h, out);
    }
    const sections = [...new Set(pages.map((page) => page.section))];
    pages.sort((a, b) => sections.indexOf(a.section) - sections.indexOf(b.section));
    return { pages, index, draw, defaults, people, textureNames, nameItems };
}
if (typeof module !== "undefined") {
    module.exports = atlas;
}
