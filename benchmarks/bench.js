"use strict";
const N = 16384, MASK = N - 1, INITIAL = 0x243f6a88;
const now = process.hrtime.bigint;
const rotate = (x, bits) => (x << bits) | (x >>> (32 - bits));

class Frame {
  constructor(binding, parent) {
    this.binding = binding;
    this.parent = parent;
    this.closure = null;
  }
}

class Node {
  constructor(id, edges) {
    this.id = id;
    this.edges = edges;
  }
}

function execute(code, env, arg, stack) {
  let top = 0;
  for (let pc = 0; pc < code.length; pc++) {
    let op = code[pc], v;
    switch (op) {
      case 0: v = env.binding; break;
      case 1: v = env.parent.binding; break;
      case 2: v = arg; break;
      case 3: case 4: case 5: {
        top -= 2;
        const a = stack[top], b = stack[top + 1];
        v = op === 3 ? a + b : op === 4 ? Math.imul(a, b) : a ^ b;
        break;
      }
      case 6: return stack[top - 1];
      default: throw Error("bad opcode");
    }
    stack[top++] = v;
  }
  throw Error("no return");
}

function vm(count, batch, times) {
  const code = new Uint8Array([0, 1, 3, 2, 4, 1, 2, 5, 3, 6]);
  const slots = Array(256).fill(null);
  const stack = new Int32Array(8);
  let r = 0x12345678, sum = INITIAL;
  for (let base = 0; base < count; base += batch) {
    const start = now();
    for (let i = base; i < base + batch; i++) {
      r = (Math.imul(r, 1664525) + 1013904223) | 0;
      const parent = new Frame(r, null);
      parent.closure = new Frame(r ^ i, parent);
      if ((i & 15) === 0) slots[(r >>> 8) & 255] = parent.closure;
      sum = rotate(sum + execute(code, parent.closure, (sum + i) | 0, stack), 7);
      if ((i & 31) === 0) {
        const env = slots[(r >>> 16) & 255];
        if (env) sum ^= execute(code, env, i, stack);
      }
    }
    times[base / batch] = Number(now() - start);
  }
  for (const env of slots) if (env) sum ^= env.binding;
  return sum >>> 0;
}

function walk(v, state, hops) {
  const value = (rotate(state, 5) + v.id) | 0;
  return hops === 0 ? value : walk(v.edges[value >>> 30], value, hops - 1);
}

function graph(count, batch, times, writeMask) {
  const table = new Array(N);
  for (let i = 0; i < N; i++) table[i] = new Node(i, null);
  for (let i = 0; i < N; i++) {
    table[i].edges = [table[(i + 1) & MASK], table[(i * 37 + 11) & MASK],
                      table[i ^ 1234], table[(i + MASK) & MASK]];
  }
  let r = 0x12345678, sum = INITIAL;
  for (let base = 0; base < count; base += batch) {
    const start = now();
    for (let i = base; i < base + batch; i++) {
      r = (Math.imul(r, 1664525) + 1013904223) | 0;
      const a = table[(r >>> 8) & MASK], b = table[(r >>> 17) & MASK];
      const id = N + 2 * i;
      const left = new Node(id, [a, b, a, b]);
      const right = new Node(id + 1, [left, b, a, b]);
      left.edges[2] = right;
      if ((i & writeMask) === 0) a.edges[3] = left;
      if ((i & 63) === 0) b.edges[1] = a;
      sum = rotate(sum + walk(right, r, 6), 3);
    }
    times[base / batch] = Number(now() - start);
  }
  for (const v of table) sum ^= v.edges[3].id;
  return sum >>> 0;
}

function run(name, count, batch, times) {
  switch (name) {
    case "vm": return vm(count, batch, times);
    case "graph": return graph(count, batch, times, 7);
    case "graph-hot": return graph(count, batch, times, 0);
    case "graph-cold": return graph(count, batch, times, -1);
    default: throw Error(name);
  }
}

const name = process.argv[2];
const [count, batch, warm] = process.argv.slice(3, 6).map(Number);
for (let j = 0; warm && j < 3; j++) {
  globalThis.sink = run(name, warm, batch, new Float64Array(warm / batch));
  global.gc();
}
const times = new Float64Array(count / batch);
if (process.env.PROBES) console.log("BEGIN");
let start = now();
const sum = run(name, count, batch, times);
const elapsed = now() - start;
if (process.env.PROBES) console.log("END");
const heap = process.memoryUsage().heapUsed;
start = now();
global.gc();
const drain = now() - start;
console.log("RESULT", sum, Number(elapsed), Number(drain), -1, heap);
console.log("BATCH", times.join(" "));
