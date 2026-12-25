// Изолированная демонстрация. Все изменения живут в текущей вкладке.
const { pages, index, draw, defaults, people, textureNames, nameItems } = atlas(model);
const $ = (q) => document.querySelector(q);
const canvas = $("#canvas");
const stack = [];
let p,
    s,
    zoom = 1;
function nav() {
    const filter = $("#search").value.trim().toLowerCase();
    const nav = $("nav");
    nav.replaceChildren();
    for (const section of new Set(pages.map((r) => r.section))) {
        const entries = pages.filter(
            (r) =>
                r.section === section &&
                [r.title, r.route, r.key, ...(r.items || []).map((v) => v.name || v)]
                    .join(" ")
                    .toLowerCase()
                    .includes(filter),
        );
        if (!entries.length) {
            continue;
        }
        const h = document.createElement("h2");
        h.textContent = section;
        nav.append(h);
        for (const entry of entries) {
            const b = document.createElement("button");
            b.dataset.key = entry.key;
            b.innerHTML = "<span>" + String(pages.indexOf(entry) + 1).padStart(2, "0") + "</span>";
            b.append(entry.title);
            b.onclick = () => openPage(entry.key, true);
            nav.append(b);
        }
    }
    highlight();
}
function highlight() {
    for (const b of document.querySelectorAll("nav button")) {
        b.setAttribute("aria-current", String(b.dataset.key === p?.key));
    }
}
function note(msg) {
    $("#note").textContent = msg;
}
function render() {
    canvas.innerHTML = draw(p.key, s);
    if (p.type === "menu" && stack.length) {
        layerMenus();
    }
    resize();
}

// В каталоге меню открывается отдельно, в сценарии — возле вызвавшей его команды.
function layerMenus() {
    let start = stack.length - 1;
    while (start > 0 && stack[start].p.type === "menu") {
        start--;
    }
    const active = canvas.firstElementChild;
    const layers = stack.slice(start).map(({ p: page, s: state, anchor }) => {
        const box = document.createElement("div");
        box.innerHTML = draw(page.key, state);
        const svg = box.firstElementChild;
        const button = [...svg.querySelectorAll("[data-action]")].find(
            (node) => node.dataset.action === anchor,
        );
        const rect = button?.querySelector("rect");
        const pos = (attr) => Number(rect?.getAttribute(attr) || 0);
        svg.setAttribute("pointer-events", "none");
        svg.setAttribute("aria-hidden", "true");
        for (const control of svg.querySelectorAll("[data-action]")) {
            control.removeAttribute("data-action");
            control.removeAttribute("tabindex");
        }
        return {
            svg,
            menu: page.type === "menu",
            x: pos("x"),
            y: pos("y"),
            w: pos("width"),
            h: pos("height"),
        };
    });
    const root = document.createElementNS("http://www.w3.org/2000/svg", "svg");
    const base = layers[0].svg.viewBox.baseVal;
    let width = base.width;
    let height = base.height;
    let x = 0;
    let y = 0;
    layers.push({ svg: active, menu: true });
    layers.forEach((layer, i) => {
        const prior = layers[i - 1];
        const size = layer.svg.viewBox.baseVal;
        if (prior) {
            const left = x + prior.x;
            const top = y + prior.y;
            x = prior.menu ? left + prior.w : Math.min(left, Math.max(0, width - size.width));
            y = prior.menu ? top : top + prior.h;
            if (!prior.menu && y + size.height > height && top >= size.height) {
                y = top - size.height;
            }
            y = Math.min(y, Math.max(0, height - size.height));
            layer.svg.style.filter = "drop-shadow(0 3px 6px #15324935)";
        }
        layer.svg.setAttribute("x", x);
        layer.svg.setAttribute("y", y);
        root.append(layer.svg);
        width = Math.max(width, x + size.width);
        height = Math.max(height, y + size.height);
    });
    root.setAttribute("viewBox", [0, 0, width, height].join(" "));
    canvas.replaceChildren(root);
}
function resize() {
    const w = canvas.querySelector("svg").viewBox.baseVal.width;
    const available = Math.max(300, $("#stage").clientWidth - 46);
    const scale = Math.min(1, available / w) * zoom;
    canvas.style.width = w * scale + "px";
    $("#scale").textContent = Math.round(100 * scale) + "%";
}
function show() {
    $(".overline").textContent =
        p.section + "   /   " + String(pages.indexOf(p) + 1).padStart(2, "0") + " из " + pages.length;
    $("h1").textContent = p.title;
    $("#route").textContent = p.route;
    $("#raw").href = "svg/" + p.key + ".svg";
    document.title = p.title + " · Eidolon";
    try {
        history.replaceState(null, "", "#" + p.key);
    } catch {
        // Некоторые браузеры запрещают изменение адреса локального файла.
    }
    highlight();
    render();
    note(
        p.id === 101
            ? "ПКМ по имени открывает меню. Для доступа к настройкам и сценариям выберите «До запуска»."
            : p.id === 102 || p.id === 104
              ? "Только вымышленные данные. Ввод реального пароля отключён."
              : "Демонстрационные данные · Esc для возврата. Команды не отправляются в игру.",
    );
}
function openPage(key, direct = false, init = {}) {
    if (!Object.hasOwn(index, key)) {
        return;
    }
    if (direct) {
        stack.length = 0;
    } else if (p) {
        stack.push({ p, s, anchor: lastAction });
    }
    p = index[key];
    s = Object.assign(defaults(p), init);
    show();
}
function back() {
    const previous = stack.pop();
    if (previous) {
        ({ p, s } = previous);
        show();
    } else if (p.owner) {
        openPage(p.owner, true);
    } else if (p.section === "Команды") {
        openPage("party-settings", true);
    } else {
        openPage("account-list", true);
    }
}
function closeWindow() {
    if (p.id === 108 && s.changed) {
        return openPage("discard");
    }
    if (p.id === 101 && !s.idle) {
        return openPage("exit");
    }
    if (p.id === 103 && s.running) {
        return openPage("stop");
    }
    back();
}
function selectItem(i) {
    const row = (s.options || p.items)[i];
    if (row.enabled === false) {
        return;
    }
    if (row.to) {
        return openPage(row.to);
    }
    if (row.person) {
        const key = p.key;
        back();
        const name = row.person;
        if (key === "anchors") {
            if (!s.links.includes(name)) {
                s.links.push(name);
                s.changed = true;
            }
            s.link = s.links.indexOf(name);
            refreshLeaders();
        } else {
            const values =
                key === "whitelist"
                    ? s.fields[354]
                          .split(/[,;]+/)
                          .map((n) => n.trim())
                          .filter(Boolean)
                    : s.invited;
            const updated = row.checked
                ? values.filter((n) => n.toLowerCase() !== name.toLowerCase())
                : [...values, name];
            if (key === "whitelist") {
                s.fields[354] = updated.join(", ");
            } else {
                s.invited = updated;
            }
            s.changed = true;
        }
        render();
        return;
    }
    if (p.field) {
        const field = p.field;
        const value = row.name || row;
        back();
        s.fields[field] = value;
        if (field === 338) {
            s.distances ??= {};
            s.distances[s.links[s.link]] = value;
        }
        if (field === 130) {
            s.checks[135] = false;
        }
        s.changed = p.id === 108;
        render();
        return;
    }
    note("Выбрано «" + (row.name || row) + "». Действие показано без выполнения.");
}
function edit(group, key) {
    if (key === 133 || key === 151) {
        s.fields[key] = "••••••••";
        render();
        note("Подставлен условный пароль. Макет не запрашивает реквизиты.");
        return;
    }
    const input = document.createElement("input");
    const r = group.getBoundingClientRect(),
        base = canvas.getBoundingClientRect();
    Object.assign(input.style, {
        left: r.left - base.left + "px",
        top: r.top - base.top + "px",
        width: r.width + "px",
        height: r.height + "px",
    });
    input.value = s.fields[key] || "";
    input.autocomplete = "off";
    input.maxLength = key === 143 ? 16 : 128;
    input.setAttribute("aria-label", group.getAttribute("aria-label"));
    canvas.append(input);
    input.focus();
    input.select();
    let cancel = false;
    input.onkeydown = (e) => {
        e.stopPropagation();
        if (["Enter", "Escape"].includes(e.key)) {
            cancel = e.key === "Escape";
            input.blur();
        }
    };
    input.onblur = () => {
        if (!cancel) {
            s.fields[key] = input.value;
            if (key === 200) {
                s.texture = s.offset = 0;
            }
            if (key === 354) {
                s.changed = true;
            }
            if (key === 130) {
                s.checks[135] = false;
            }
        }
        input.remove();
        render();
    };
}
function toggleCheck(k) {
    s.checks[k] = !s.checks[k];
    if (p.id === 108) {
        s.changed = true;
    }
    if (k === 135) {
        delete s.fields[133];
    }
    render();
}
function partyRow(i) {
    const name = people[i];
    if (s.party === name) {
        return;
    }
    if (s.changed) {
        return openPage("discard", false, { next: i });
    }
    const plans = s.plans;
    const saved = s.saved || {};
    s = saved[name] ? structuredClone(saved[name]) : defaults({ id: 108, key: "party-settings" });
    s.plans = plans;
    s.saved = saved;
    if (name !== "Vega" && !saved[name]) {
        s.party = name;
        s.links = name === "Orion" ? ["Vega"] : [];
        s.fields[354] = people.filter((n) => n !== name).join(", ");
        s.checks = { [{ Aster: 310, Orion: 312, Mira: 315 }[name]]: true };
    }
    s.checks[353] = Boolean(plans[name]);
    s.invited = [...(plans[name] ?? [])];
    refreshLeaders();
    render();
}
function refreshLeaders() {
    s.link = Math.max(0, Math.min(s.link, s.links.length - 1));
    const name = s.links[s.link];
    s.fields[338] = s.distances?.[name] ?? (name === "Aster" ? "60–180" : "Общий");
}
function partyAction(k) {
    const picker = { 359: "whitelist", 360: "invitees", 331: "anchors" }[k];
    if (picker) {
        return openPage(picker, false, { options: nameItems(s, picker) });
    }
    if (k === 356) {
        return openPage({ Vega: "member", Aster: "actor", Orion: "solo" }[s.party]);
    }
    if (k === 357) {
        return openPage(s.moving ? "group-moving" : "group");
    }
    if (k === 358) {
        return openPage("launch");
    }
    if (k === 350) {
        if (s.checks[353]) {
            s.plans[s.party] = s.invited.slice();
        } else {
            delete s.plans[s.party];
            s.invited = [];
        }
        s.changed = false;
        s.saved ??= {};
        const { saved, ...current } = s;
        saved[s.party] = structuredClone(current);
        note("Изменения сохранены в этом окне макета до выхода из него.");
    } else if ([351, 352].includes(k)) {
        s.moving = k === 351;
    } else if ([333, 334, 335, 336].includes(k)) {
        if (k === 335) {
            s.links.splice(s.link, 1);
        } else if (k === 336) {
            s.links = ["Aster"];
        } else {
            const next = s.link + (k === 333 ? -1 : 1);
            [s.links[s.link], s.links[next]] = [s.links[next], s.links[s.link]];
            s.link = next;
        }
        s.changed = true;
        refreshLeaders();
    }
    render();
}
function launchScenario() {
    if (s.scenario === 4) {
        return openPage("account");
    }
    if (s.scenario === 11) {
        return openPage("map");
    }
    if (s.scenario === 302) {
        return openPage("create-ls", false, { message: presetName() });
    }
    if (s.scenario === 9) {
        return note("Открытие папки журналов доступно в приложении Windows.");
    }
    s.running = true;
    s.fields[146] = "Демонстрация · выбран сценарий " + s.scenario + ". Игра не запущена.";
    render();
}
function presetName() {
    return index["create-ls"].message.replace("Nova", () => s.fields[143] || "Nova");
}
function control(key) {
    if (key === "IDCANCEL") {
        return closeWindow();
    }
    if (key === "IDOK") {
        if (p.id === 102 && s.checks[135]) {
            return openPage("password");
        }
        if (p.id === 105 && s.checks[161]) {
            return openPage("replace");
        }
        back();
        note("Демонстрация завершена. Файлы и профили не менялись.");
        return;
    }
    const k = Number(key);
    const c = model.windows[p.id].controls.find((c) => c.key === key);
    if (c.kind === "AUTOCHECKBOX") {
        return toggleCheck(k);
    }
    if (c.kind === "COMBOBOX") {
        const menu = pages.find((r) => r.field === k);
        const items = menu.items;
        return openPage(menu.key, false, { choice: items.indexOf(s.fields[k]), options: items });
    }
    if (p.id === 108) {
        return partyAction(k);
    }
    const dest = {
        120: "profile",
        126: "scenario-list",
        170: "settings",
        191: "party-settings",
        176: "textures",
        136: "forget",
        205: "assign",
    };
    if (k === 205) {
        return openPage("assign", false, {
            message:
                "Назначить «" +
                textureNames(s)[s.texture] +
                "» профессии " +
                s.fields[204].split(" · ")[1] +
                "?",
        });
    }
    if (dest[k]) {
        return openPage(dest[k]);
    }
    if (k === 144 && p.id === 103) {
        return launchScenario();
    }
    if (k === 123 || k === 124) {
        openPage(k === 123 ? "account-list" : "idle", true);
        note("Переключён пример панели целиком. Сессии игры не запускаются.");
        return;
    }
    if (k === 129) {
        s.paused = !s.paused;
    } else if (k === 190 || k === 192) {
        s.tab = k;
    } else if (k === 207 || k === 208) {
        s.texture = s.offset = k === 207 ? 0 : 16;
    } else if (k === 145) {
        s.running = false;
        s.fields[146] = "Сценарий завершён.";
    } else if ([173, 144, 175].includes(k)) {
        s.fields[146] = "Демонстрация · " + c.label + ". Файлы и настройки не изменены.";
    } else if (k === 172) {
        return note("Системный выбор папки доступен в Windows. В макете можно изменить путь в поле.");
    } else if (k === 194) {
        return;
    } else {
        return note("«" + c.label + "» доступно в Windows. Макет не открывает и не записывает файлы.");
    }
    render();
}
function activate(group) {
    lastAction = group.dataset.action;
    const [action, value] = group.dataset.action.split(":");
    const i = Number(value);
    if (action === "control") {
        return control(value);
    }
    if (action === "edit") {
        return edit(group, i);
    }
    if (action === "item") {
        return selectItem(i);
    }
    if (action === "back") {
        return closeWindow();
    }
    if (action === "yes") {
        const { key } = p;
        const next = s.next;
        back();
        if (key === "discard" && p.id === 108) {
            s.changed = false;
            return next === undefined ? back() : partyRow(next);
        }
        if (key === "exit") {
            return openPage("idle", true);
        }
        if (key === "stop" && p.id === 103) {
            return back();
        }
        note("Ответ принят в макете. Внешних действий нет.");
        return;
    }
    if (action === "bot") {
        return openPage(s.idle || s.name === "Mira" ? "bot" : "bot-live");
    }
    if (action === "party") {
        return partyRow(i);
    }
    if (action === "link") {
        s.link = i;
        refreshLeaders();
    }
    if (action === "texture") {
        s.texture = i;
    }
    if (action === "person" || action === "bars") {
        if (value === "Ken") {
            return note("Внешний участник. Профиля в панели нет.");
        }
        s.name = value;
        s.tooltip = null;
    }
    if (action === "fold") {
        const hidden = new Set(s.collapsed);
        if (hidden.has(value)) {
            hidden.delete(value);
        } else {
            hidden.add(value);
        }
        s.collapsed = [...hidden];
    }
    if (action === "scenario") {
        s.scenario = parseInt(model.scenarios[i]);
        s.scroll ??= 0;
    }
    if (action === "up" || action === "down") {
        scrollList(action === "up" ? -1 : 1);
    }
    render();
}
function scrollList(delta) {
    const current = s.scroll ?? Math.max(0, model.scenarios.findIndex((l) => parseInt(l) === s.scenario) - 6);
    s.scroll = Math.max(0, Math.min(model.scenarios.length - 8, current + delta));
}

let lastAction;
const target = (e) => e.target.closest("[data-action]");
canvas.onclick = (e) => {
    if (target(e)) {
        activate(target(e));
    } else if (p.type === "menu" && stack.length && e.target === canvas.firstElementChild) {
        back();
    }
};
canvas.oncontextmenu = (e) => {
    const action = target(e)?.dataset.action || "";
    if (!/^(person|bars):/.test(action)) {
        return;
    }
    e.preventDefault();
    lastAction = action;
    const name = action.split(":")[1];
    if (name === "Ken") {
        return note("У внешнего участника нет контекстного меню.");
    }
    s.name = name;
    openPage(s.idle || name === "Mira" ? "context" : name === "Orion" ? "context-dead" : "context-live");
};
canvas.addEventListener(
    "wheel",
    (e) => {
        if (p.id !== 103 || !e.deltaY || e.ctrlKey) {
            return;
        }
        e.preventDefault();
        scrollList(Math.sign(e.deltaY));
        render();
    },
    { passive: false },
);
let drag;
canvas.onpointerdown = (e) => {
    if (target(e)?.dataset.action === "control:194") {
        drag = { origin: e.clientX, extra: s.extra || 0 };
        canvas.setPointerCapture(e.pointerId);
    }
};
canvas.onlostpointercapture = () => {
    drag = null;
};
canvas.onpointermove = (e) => {
    if (p.id !== 101) {
        return;
    }
    if (drag) {
        s.extra = Math.max(0, Math.min(220, drag.extra + e.clientX - drag.origin));
        return render();
    }
    const a = target(e)?.dataset.action || "";
    const name = a.startsWith("bars:") ? a.split(":")[1] : null;
    if ((s.tooltip ?? null) !== name) {
        s.tooltip = name;
        render();
    }
};
canvas.onpointerleave = () => {
    if (s.tooltip) {
        s.tooltip = null;
        render();
    }
};
canvas.ondblclick = (e) => {
    if (target(e)?.dataset.action === "control:194") {
        s.extra = 0;
        render();
    }
};
document.onkeydown = (e) => {
    if (e.key === "Escape") {
        closeWindow();
    }
    if (target(e) && ["Enter", " "].includes(e.key)) {
        e.preventDefault();
        activate(target(e));
    }
};
$("#search").oninput = nav;
$("#back").onclick = back;
$("#home").onclick = () => openPage("account-list", true);
$("#reset").onclick = () => openPage(p.key, true);
$("#zoomOut").onclick = () => {
    zoom = Math.max(0.5, zoom - 0.15);
    resize();
};
$("#zoomIn").onclick = () => {
    zoom = Math.min(2.5, zoom + 0.15);
    resize();
};
$("#scale").onclick = () => {
    zoom = 1;
    resize();
};
window.onresize = resize;
window.onhashchange = () => openPage(index[location.hash.slice(1)]?.key || "account-list", true);
nav();
window.onhashchange();
