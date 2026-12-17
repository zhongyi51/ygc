// Check all precomputed comparisons and accessible case selectors with Node alone.
"use strict";
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const html = fs.readFileSync(process.argv[2] || path.resolve(__dirname, "../../docs/evolution.html"), "utf8");
const scripts = [...html.matchAll(/<script[^>]*>([\s\S]*?)<\/script>/g)];
assert.equal(scripts.length, 2);
const suites = JSON.parse(scripts[0][1]);
const elements = new Map();
const choices = {};
for (const [, id] of html.matchAll(/\sid="([^"]+)"/g)) {
  assert(!elements.has(id));
  elements.set(id, {
    textContent: "", innerHTML: "", listeners: {},
    addEventListener(event, handler) { this.listeners[event] = handler; },
  });
}
function get(id) {
  assert(elements.has(id), "Unknown element " + id);
  return elements.get(id);
}
for (const [, id, select] of html.matchAll(/<select id="([^"]+)">([\s\S]*?)<\/select>/g)) {
  choices[id] = [...select.matchAll(/<option value="([^"]+)"/g)].map(m => m[1]);
  get(id).value = choices[id][0];
}
get("measurements").textContent = scripts[0][1];
let active;
const document = {
  getElementById: get,
  querySelectorAll(selector) {
    assert.equal(selector, "button[data-name]");
    return [...get("rows").innerHTML.matchAll(/data-name="([^"]+)"/g)].map(([,name]) => ({
      dataset: { name },
      setAttribute(k, v) { if (k === "aria-pressed" && v === "true") active = name; },
      closest() { return { classList: { toggle() {} } }; },
    }));
  },
};
vm.runInNewContext(scripts[1][1], {document}, {timeout: 3000});
assert.equal(active, "graph-hot");
let tests = 0;
for (const group of choices.comparison) {
  get("comparison").value = group;
  get("comparison").listeners.change();
  const [id, a, b] = group.split(",");
  for (const metric of choices.metric) {
    get("metric").value = metric;
    get("metric").listeners.change();
    const rows = suites[id].contrasts.filter(p =>
      p.reference === a && p.candidate === b && p.metric === metric);
    assert(rows.length);
    const rendered = get("rows").innerHTML.split('<div class="chartrow">').slice(1);
    assert.equal(rendered.length, rows.length);
    for (const p of rows) {
      const line = rendered.find(row => row.includes('data-name="' + p.case + '"'));
      for (const [key, cls] of [["base", "old"], ["trial", "new"]]) {
        const v = p[key].toLocaleString("zh-CN", {maximumFractionDigits: 3});
        assert(line.includes('<span class="num ' + cls + '">' + v + '</span>'));
      }
      get("rows").listeners.click({target: {closest() {return {dataset: {name: p.case}};}}});
      assert.equal(active, p.case);
      assert.equal(get("details").innerHTML.split("<table>").length, 3);
      for (const name of ["title", "method", "rows", "details", "explain", "limit"]) {
        const item = get(name);
        const value = item.innerHTML + item.textContent;
        assert(value && !/NaN|undefined|Infinity|[+-]0%/.test(value), name);
      }
      tests++;
    }
  }
}
assert.equal(tests, Object.values(suites).reduce((n, suite) => n + suite.contrasts.length, 0));
console.log("Checked", tests, "measurements and detail selections.");
