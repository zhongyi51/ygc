// Smoke-test all report controls offline without loading any browser session.
"use strict";
const fs = require("node:fs");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const path = require("node:path");
const html = fs.readFileSync(process.argv[2] || path.resolve(__dirname, "../../docs/profiling.html"), "utf8");
const elements = new Map();
for (const match of html.matchAll(/\sid="([^"]+)"/g)) {
  const id = match[1];
  assert(!elements.has(id));
  elements.set(id, {
    id, style:{}, textContent:"", innerHTML:"", listeners:{},
    addEventListener(event, handler) { this.listeners[event] = handler; },
    setAttribute(k, v) { this[k] = v; }
  });
}
const get = id => {
  assert(elements.has(id), "unknown id " + id);
  return elements.get(id);
};
const scripts = [...html.matchAll(/<script[^>]*>([\s\S]*?)<\/script>/g)];
assert.equal(scripts.length, 2);
get("measurements").textContent = scripts[0][1];
const data = JSON.parse(scripts[0][1]);
get("case").value = "graph";
get("metric").value = "median_ms";
vm.runInNewContext(scripts[1][1], { document: {getElementById:get} }, {timeout:3000});
let checked = 0;
for (const mode of data.repeat ? ["original","replication"] : ["original"]) {
  get(mode).listeners.click();
  for (const name of ["vm","graph","graph-hot","graph-cold"]) {
    get("case").value = name;
    get("case").listeners.change();
    for (const key of ["median_ms","batch_p99_us","batch_max_us","rss_mib","including_drain_ms"]) {
      get("metric").value = key;
      get("metric").listeners.change();
      assert.equal((get("bars").innerHTML.match(/class="bar /g) || []).length, 6);
      const expected = (mode === "original" ? data.auto : data.repeat).find(
        r => r.case === name && r.engine === "new"
      )[key].toLocaleString("zh-CN", {minimumFractionDigits:2,maximumFractionDigits:2});
      assert(get("bars").innerHTML.includes("<b>"+expected+"</b>"));
      for (const id of ["bars","rust","foreign","range","control","pause","phases","counts","degree","finding","budget"]) {
        const value = get(id).innerHTML + get(id).textContent;
        assert(value && !/NaN|undefined|Infinity/.test(value), id);
      }
      checked++;
    }
  }
}
console.log("Checked", checked, "combinations.");
