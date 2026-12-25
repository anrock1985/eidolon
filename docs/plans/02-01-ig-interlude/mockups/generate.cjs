// Из корня проекта путь не важен. Только --write меняет производные файлы.
const fs = require("node:fs");
const path = require("node:path");
const assert = require("node:assert/strict");
const read = (file) => fs.readFileSync(path.resolve(__dirname, "../../../../ig", file), "utf8");
const windows = {};
const resource = read("eidolon.rc");
for (const [, id, w, h, caption, body] of resource.matchAll(
    /^(\d+) DIALOGEX 0, 0, (\d+), (\d+)\nSTYLE [^\n]*\nCAPTION "([^"]*)"\n.*?^BEGIN\n(.*?)^END/gmsu,
)) {
    const controls = [];
    for (const line of body.trim().split("\n")) {
        const match = line
            .trim()
            .match(
                /^(\w+) (?:"([^"]*)", )?(\d+|-1|IDOK|IDCANCEL), (?:"\w+", [^,]+, )?(\d+), (\d+), (\d+), (\d+)(?:, .*)?$/,
            );
        assert(match, "Неизвестный формат контрола: " + line);
        const [, kind, label = "", key, x, y, width, height] = match;
        controls.push({
            kind,
            label,
            key,
            x: +x * 2,
            y: +y * 2,
            w: +width * 2,
            h: kind === "COMBOBOX" ? 28 : +height * 2,
            readonly: line.includes("ES_READONLY"),
        });
    }
    windows[id] = { w: +w * 2, h: +h * 2, caption, controls };
}
assert.equal(Object.keys(windows).length, resource.match(/ DIALOGEX /g).length);
const panel = (file) => read("src/panel/" + file + ".rs");
const scenarioSource = panel("scenarios").split("impl Action")[0];
const scenarios = Array.from(scenarioSource.matchAll(/"(\d+\. [^"]+)"/g), (m) => m[1]);
const roles = Array.from(
    read("src/sessions/team.rs")
        .split("pub fn profile_roles")[0]
        .matchAll(/\("\w+", "([^"]+)"\)/g),
    (m) => m[1],
);
const classes = Array.from(
    panel("profession").matchAll(/tile\("([^"]+)".*\/\/ (\d+)/g),
    (m) => m[2] + " · " + m[1],
);
const hotkeys = Array.from(panel("tools").matchAll(/"(Без сочетаний|Ctrl \+ Alt \+ [^"]+)"/g), (m) => m[1]);
const follow = panel("following");
function values(name) {
    return follow
        .match(new RegExp(name + String.raw`: \[.+?\] = \[([^\]]+)\]`))[1]
        .split(", ")
        .map((v) => v.trim());
}
const ranges = [
    "Общий",
    ...Array.from(follow.matchAll(/Some\(\((\d+), (\d+)\)\),/g), (m) => m[1] + "–" + m[2]),
];
const delays = values("DELAYS").map((v) => v + " с");
const radii = values("RADII");
const bot = Array.from(resource.matchAll(/MENUITEM "(.*?)",/g), (m) => m[1].replace("&", ""));
assert.deepEqual(bot, ["Создать и войти…", "Выход"]);
assert.deepEqual(
    [classes.length, roles.length, hotkeys.length, scenarios.length, ranges.length],
    [89, 12, 4, 15, 6],
);
const model = { windows, roles, classes, scenarios, hotkeys, ranges, delays, radii, bot };
const { pages, draw } = require("./render.js")(model);
assert.deepEqual(
    Object.keys(windows),
    pages
        .filter((p) => p.type === "window")
        .map((p) => String(p.id))
        .sort(),
);
const files = new Map([
    [
        "layout.js",
        "// Из ресурсов Eidolon. Обновляется командой node generate.cjs --write\nconst model = " +
            JSON.stringify(model) +
            ";\n",
    ],
]);
const visibleActions = new Set();
const references = read("../docs/plans/02-01-ig-interlude/mockups/README.md");
for (const page of pages) {
    for (const row of page.items ?? []) {
        if (row.to) {
            assert(
                pages.some((candidate) => candidate.key === row.to),
                "Нет перехода " + row.to,
            );
        }
    }
    for (const control of windows[page.id]?.controls ?? []) {
        if (control.kind === "COMBOBOX") {
            assert(
                pages.some((candidate) => String(candidate.field) === control.key),
                "Нет списка " + control.key,
            );
        }
    }
    const svg = draw(page.key);
    const filename = "svg/" + page.key + ".svg";
    for (const match of svg.matchAll(/data-action="scenario:(\d+)"/g)) {
        visibleActions.add(Number(match[1]));
    }
    if (process.argv[2] !== "--write") {
        assert(references.includes("](" + filename + ")"), "Нет ссылки в README: " + page.key);
    }
    assert(!files.has(filename) && !/NaN|undefined/.test(svg), page.key);
    files.set(filename, svg + "\n");
}
assert.equal(visibleActions.size, scenarios.length, "В SVG видны не все сценарии");
const svgDir = path.join(__dirname, "svg");
if (process.argv[2] === "--write") {
    fs.mkdirSync(svgDir, { recursive: true });
}
const unexpected = fs.readdirSync(__dirname).filter((name) => name.endsWith(".svg"));
for (const name of fs.readdirSync(svgDir)) {
    if (name.endsWith(".svg") && !files.has("svg/" + name)) {
        unexpected.push("svg/" + name);
    }
}
assert.deepEqual(unexpected, [], "Проверьте лишние SVG: " + unexpected);
for (const [name, source] of files) {
    const file = path.join(__dirname, name);
    if (process.argv[2] === "--write") {
        fs.writeFileSync(file, source);
    } else if (!fs.existsSync(file) || fs.readFileSync(file, "utf8") !== source) {
        console.error("Требуется обновить " + name);
        process.exitCode = 1;
    }
}
console.log("Окон: " + Object.keys(windows).length + ", макетов: " + pages.length);
