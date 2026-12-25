// Exercise every view without a browser or any network dependency.
"use strict";
const fs = require("node:fs");
const vm = require("node:vm");
const assert = require("node:assert/strict");
const html = fs.readFileSync(process.argv[2] || "docs/ownership.html", "utf8");
const nodes = new Map();
for (const [, id] of html.matchAll(/ id="([^"]+)"/g)) {
    assert(!nodes.has(id), "repeated id " + id);
    nodes.set(id, { textContent: "", value: "", innerHTML: "" });
}
const get = k => {
    assert(nodes.has(k), "no element " + k);
    return nodes.get(k);
};
get("data").textContent = html.match(/<script id="data" type="application\/json">([^<]+)<\/script>/)[1];
const code = html.match(/<script>\n([\s\S]*?)<\/script>/)[1];
vm.runInNewContext(code, { document: { getElementById: get } }, { timeout: 5000 });
function check(...fields) {
    for (const key of fields) {
        const body = get(key).innerHTML;
        assert(body.length, "empty " + key);
        assert(!/NaN|undefined|Infinity|null/.test(body), "missing data in " + key);
    }
}
function all(id, f) {
    const el = get(id);
    const values = [...el.innerHTML.matchAll(/<option value="([^"]+)"/g)].map(m => m[1]);
    assert(values.includes(el.value), "bad default for " + id);
    for (const value of values) {
        el.value = value;
        el.onchange();
        f();
    }
}
check("counters", "probe", "cooperate", "layout", "handles", "operations");
let comparisons = 0, profiles = 0;
all("group", () => all("scenario", () => all("pair", () => {
    check("cards", "matrix", "desc");
    assert.equal((get("matrix").innerHTML.match(/class="(?:ref|trial)"/g)||[]).length, 2);
    comparisons++;
})));
all("prof", () => all("profcase", () => {
    check("profiles");
    profiles++;
}));
let ablations = 0;
all("isolated", () => {
    check("lockdata", "diagnostic");
    assert.equal((get("lockdata").innerHTML.match(/<th scope="row"/g)||[]).length, 7);
    assert.equal((get("diagnostic").innerHTML.match(/<th scope="row"/g)||[]).length, 6);
    ablations++;
});
assert.equal(ablations, 8);
let transfers=0;
all("packcase", () => {
    check("packdata");
    assert.equal((get("packdata").innerHTML.match(/<th scope="row"/g)||[]).length, 3);
    transfers++;
});
assert.equal(transfers, 9);
const [, packed] = JSON.parse(get("data").textContent);
let schedules=0;
all("pacecase", () => all("pacepair", () => {
    check("pacedata", "pacecards");
    assert.equal((get("pacedata").innerHTML.match(/class="(?:ref|trial)"/g)||[]).length, 2);
    schedules++;
}));
const [fields,...rates] = packed["pacing-paired"];
assert.equal(schedules, rates.filter(r=>r[fields.indexOf("metric")]==="rate").length);
const [keys,...rows] = packed.paired;
const expected = rows.filter(r => r[keys.indexOf("metric")] === "mops" &&
    r[keys.indexOf("group")] !== "sharing");
assert.equal(comparisons, expected.length);
assert.equal(profiles, 16);
console.log("Checked", comparisons, "comparisons,", profiles, "profiles and", ablations, "lock experiments and", schedules, "pacing comparisons,", transfers, "transfer experiments");
