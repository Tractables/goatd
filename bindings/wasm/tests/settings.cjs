const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const { test } = require('node:test');

const root = path.join(__dirname, '..');
const runtime = require(path.join(root, 'runtime.js'));
const app = require(path.join(root, 'app.js'));

test('goatdRuntime.unsigned accepts uint32 numbers and decimal strings', () => {
  assert.equal(runtime.unsigned(0, 'seed'), 0);
  assert.ok(Object.is(runtime.unsigned(-0, 'seed'), 0));
  assert.equal(runtime.unsigned(4294967295, 'seed'), 4294967295);
  assert.equal(runtime.unsigned('0', 'budget'), 0);
  assert.equal(runtime.unsigned('42', 'budget'), 42);
  assert.equal(runtime.unsigned('4294967295', 'budget'), 4294967295);
});

test('goatdRuntime.unsigned rejects empty, whitespace, non-decimal, non-numeric, and out-of-range values', () => {
  const invalid = [
    '', '  ', ' 1', '1 ', '0x10', '1e3', '+1', '-1', '1.5', '4294967296',
    'Infinity', 'NaN', false, true, null, undefined, {}, [], -1, 1.5,
    4294967296, NaN, Infinity, -Infinity,
  ];
  for (const value of invalid) {
    assert.throws(() => runtime.unsigned(value, 'budget'), /budget/, `expected ${String(value)} to fail`);
  }
});

test('readUnsignedField retains endpoints, treats cleared optional fields as zero, and rejects badInput', () => {
  for (const value of ['', '0', '4294967295']) {
    assert.equal(app.readUnsignedField({ value, validity: { badInput: false } }, 'seed', true), Number(value));
  }
  assert.equal(app.readUnsignedField({ value: '' }, 'budget', true), 0);
  assert.throws(() => app.readUnsignedField({ value: '' }, 'order', false), /order/);
  assert.throws(
    () => app.readUnsignedField({ value: '', validity: { badInput: true } }, 'budget', true),
    /budget/,
  );
  for (const value of ['-1', '1.5', '4294967296', 'Infinity', 'NaN', '0x10', '1e3', '  ']) {
    assert.throws(() => app.readUnsignedField({ value, validity: { badInput: false } }, 'budget', true), /budget/);
  }
});

test('summarise clamps empty-graph width at 0 instead of -1', () => {
  const empty = app.parseTd('s td 1 0 0\nb 1\n');
  assert.equal(empty.error, undefined);
  const html = app.summarise(empty.header, 0.4);
  assert.match(html, /<b>0<\/b>width/);
  assert.doesNotMatch(html, /-1/);

  const single = app.parseTd('s td 1 1 1\nb 1 1\n');
  assert.match(app.summarise(single.header, 2), /<b>0<\/b>width/);

  const small = app.parseTd('s td 2 3 4\nb 1 1 2 3\nb 2 2 3 4\n1 2\n');
  assert.match(app.summarise(small.header, 12), /<b>2<\/b>width/);
});

test('layoutTree handles a 15,000-node path bag tree without stack overflow', () => {
  const count = 15000;
  const bags = new Map();
  const edges = [];
  bags.set(1, [1, 2]);
  for (let i = 2; i <= count; i++) {
    bags.set(i, [i]);
    edges.push([i - 1, i]);
  }
  const tree = app.layoutTree(bags, edges);
  assert.equal(tree.nodes.size, count);
  assert.equal(tree.largest, 2);
  assert.equal(tree.nodes.get(1).y, 0);
  assert.equal(tree.nodes.get(count).y, (count - 1) * 48);
  assert.equal(tree.height, (count - 1) * 48 + 24);
  assert.ok(tree.width > 0 && Number.isFinite(tree.nodes.get(count).x));
});

test('layoutTree centres branching trees and separates disconnected components', () => {
  const bags = new Map([
    [1, [1, 2, 3]],
    [2, [1, 2]],
    [3, [2, 3]],
    [4, [1]],
    [5, [2]],
    [6, [9]],
  ]);
  const edges = [[1, 2], [1, 3], [2, 4], [2, 5]];
  const tree = app.layoutTree(bags, edges);
  assert.equal(tree.nodes.get(1).y, 0);
  assert.equal(tree.nodes.get(2).y, 48);
  assert.equal(tree.nodes.get(3).y, 48);
  assert.equal(tree.nodes.get(4).y, 96);
  assert.equal(tree.nodes.get(5).y, 96);
  assert.equal(tree.nodes.get(6).y, 0);
  assert.ok(tree.nodes.get(4).x < tree.nodes.get(5).x);
  assert.ok(tree.nodes.get(2).x < tree.nodes.get(3).x);
  assert.ok(tree.nodes.get(6).x > tree.nodes.get(3).x);
  assert.equal(tree.height, 96 + 24);
});

function makeClassList() {
  const set = new Set();
  return {
    add: (...names) => names.forEach(n => set.add(n)),
    remove: (...names) => names.forEach(n => set.delete(n)),
    toggle: (name, force) => (force ? set.add(name) : set.delete(name)),
    contains: name => set.has(name),
  };
}

function makeElement(id = '') {
  const listeners = new Map();
  const el = {
    id,
    value: '',
    textContent: '',
    innerHTML: '',
    hidden: false,
    disabled: false,
    open: false,
    dataset: {},
    children: [],
    style: {},
    validity: { badInput: false },
    classList: makeClassList(),
    append(...items) { this.children.push(...items); },
    addEventListener(type, fn) {
      if (!listeners.has(type)) listeners.set(type, []);
      listeners.get(type).push(fn);
    },
    dispatch(type, event = {}) {
      for (const fn of listeners.get(type) ?? []) fn(event);
    },
    querySelector(selector) {
      if (selector === '.chosen') return this.children.find(c => c.classList.contains('chosen')) ?? null;
      return null;
    },
    querySelectorAll() { return []; },
    getBoundingClientRect() { return { width: 400 }; },
  };
  return el;
}

function mountPage(search = '') {
  const ids = [
    'graph-view', 'tree-view', 'graph', 'order', 'budget', 'seed', 'run',
    'cancel', 'status', 'link', 'result-summary', 'legend', 'zoom',
    'zoom-level', 'output', 'raw', 'copy', 'save', 'examples',
    'file-name', 'file', 'open',
  ];
  const elements = new Map(ids.map(id => [id, makeElement(id)]));
  elements.get('budget').value = '1000';
  elements.get('seed').value = '0';
  const order = elements.get('order');
  const orderOptions = [
    { value: '0', textContent: 'min-fill' },
    { value: '1', textContent: 'min-degree' },
    { value: '2', textContent: 'nested dissection' },
    { value: '3', textContent: 'FlowCutter' },
    { value: '4', textContent: 'portfolio' },
  ];
  order.options = orderOptions;
  order.value = '4';
  Object.defineProperty(order, 'selectedOptions', {
    get() { return [orderOptions.find(o => o.value === order.value) ?? orderOptions[4]]; },
  });

  const workers = [];
  class MockWorker {
    constructor(url) {
      this.url = url;
      this.posted = [];
      this.terminated = false;
      this.onmessage = null;
      this.onerror = null;
      workers.push(this);
    }
    postMessage(data) { this.posted.push(data); }
    terminate() { this.terminated = true; }
  }

  let nextTimer = 1;
  const timers = new Map();
  const context = vm.createContext({
    URL,
    URLSearchParams,
    performance,
    console: { error() {} },
    location: { search, pathname: '/', href: `http://localhost/${search}` },
    history: { replaceState() {} },
    ResizeObserver: class { observe() {} },
    getComputedStyle: () => ({
      borderLeftWidth: '0px', borderRightWidth: '0px',
      paddingLeft: '0px', paddingRight: '0px',
    }),
    Worker: MockWorker,
    setTimeout(fn) { const id = nextTimer++; timers.set(id, fn); return id; },
    clearTimeout(id) { timers.delete(id); },
    setInterval() { return nextTimer++; },
    clearInterval() {},
    requestAnimationFrame() {},
    document: {
      currentScript: null,
      body: { classList: makeClassList() },
      getElementById: id => elements.get(id),
      createElement: () => makeElement(),
      querySelectorAll: () => [],
      addEventListener() {},
    },
  });

  vm.runInContext(fs.readFileSync(path.join(root, 'runtime.js'), 'utf8'), context);
  vm.runInContext(fs.readFileSync(path.join(root, 'app.js'), 'utf8'), context);
  return { elements, workers, timers };
}

test('invalid URL budget parameter reports an error instead of running budget 0', async () => {
  const { elements, workers } = mountPage('?graph=grid6&budget=abc');
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(elements.get('budget').value, '1000');
  assert.match(elements.get('status').textContent, /budget/);

  workers[0].onmessage({ data: { ready: true } });
  assert.equal(workers[0].posted.length, 0);
  assert.equal(elements.get('run').disabled, false);
  assert.match(elements.get('status').textContent, /budget/);
});

test('editing the graph stops the running worker and ignores stale worker results', async () => {
  const { elements, workers, timers } = mountPage('');
  await new Promise(resolve => setImmediate(resolve));
  workers[0].onmessage({ data: { ready: true } });
  assert.equal(workers[0].posted.length, 1);
  const firstId = workers[0].posted[0].id;

  // User edits the graph while the first solve is in flight.
  elements.get('graph').value = 'p tw 2 1\n1 2\n';
  elements.get('graph').dispatch('input');
  assert.equal(workers[0].terminated, true);
  assert.equal(workers.length, 2);
  assert.equal(elements.get('cancel').hidden, true);
  assert.equal(elements.get('run').hidden, false);

  // Flush debounced drawGraph() for the edited graph.
  for (const fn of [...timers.values()]) fn();
  timers.clear();

  // Late message from the terminated worker must not overwrite the edited graph's view.
  workers[0].onmessage({ data: { id: firstId, td: 's td 1 2 2\nb 1 1 2\n', elapsed: 5 } });
  assert.equal(elements.get('output').textContent, '');
  assert.equal(elements.get('result-summary').innerHTML, '');

  // Replacement worker becomes ready and runs the new graph; a mismatched id is ignored.
  workers[1].onmessage({ data: { ready: true } });
  elements.get('run').dispatch('click');
  assert.equal(workers[1].posted.length, 1);
  const secondId = workers[1].posted[0].id;
  assert.ok(secondId > firstId);

  workers[1].onmessage({ data: { id: firstId, td: 's td 1 2 2\nb 1 1 2\n', elapsed: 5 } });
  assert.equal(elements.get('output').textContent, '');
  assert.equal(elements.get('cancel').hidden, false);

  workers[1].onmessage({ data: { id: secondId, td: 's td 1 2 2\nb 1 1 2\n', elapsed: 5 } });
  assert.equal(elements.get('output').textContent, 's td 1 2 2\nb 1 1 2\n');
  assert.equal(elements.get('cancel').hidden, true);
});

test('badInput on budget rejects run instead of posting budget 0', async () => {
  const { elements, workers } = mountPage('?graph=grid6&budget=abc');
  await new Promise(resolve => setImmediate(resolve));
  workers[0].onmessage({ data: { ready: true } });
  elements.get('budget').value = '';
  elements.get('budget').validity = { badInput: true };
  elements.get('run').dispatch('click');
  assert.equal(workers[0].posted.length, 0);
  assert.match(elements.get('status').textContent, /budget/);
});

test('worker crash message survives replacement worker ready event', async () => {
  const { elements, workers } = mountPage('');
  await new Promise(resolve => setImmediate(resolve));
  workers[0].onmessage({ data: { ready: true } });
  const id = workers[0].posted[0].id;

  workers[0].onmessage({ data: { id, error: 'RuntimeError: memory access out of bounds' } });
  assert.equal(workers[0].terminated, true);
  assert.equal(workers.length, 2);
  assert.match(elements.get('status').textContent, /memory access out of bounds/);
  assert.equal(elements.get('run').disabled, true);

  workers[1].onmessage({ data: { ready: true } });
  assert.equal(elements.get('run').disabled, false);
  assert.match(elements.get('status').textContent, /memory access out of bounds/);
});

test('post-load worker.onerror respawns without permanently disabling run, while pre-load failure disables run', async () => {
  const runtimePage = mountPage('');
  await new Promise(resolve => setImmediate(resolve));
  runtimePage.workers[0].onmessage({ data: { ready: true } });

  runtimePage.workers[0].onerror({ message: 'Uncaught RuntimeError: unreachable' });
  assert.equal(runtimePage.workers[0].terminated, true);
  assert.equal(runtimePage.workers.length, 2);
  assert.match(runtimePage.elements.get('status').textContent, /unreachable/);

  runtimePage.workers[1].onmessage({ data: { ready: true } });
  assert.equal(runtimePage.elements.get('run').disabled, false);
  assert.match(runtimePage.elements.get('status').textContent, /unreachable/);

  const loadPage = mountPage('');
  loadPage.workers[0].onerror({ message: 'script failed to load' });
  assert.equal(loadPage.workers[0].terminated, true);
  assert.equal(loadPage.workers.length, 1);
  assert.equal(loadPage.elements.get('run').disabled, true);
  assert.match(loadPage.elements.get('status').textContent, /did not load/);
});
