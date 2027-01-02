const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { test } = require('node:test');

const root = path.join(__dirname, '..');
const pace = require(path.join(root, 'pace.js'));

test('parseGr reads comments, deduplicates undirected edges, drops self-loops, and tracks vertex count', () => {
  const parsed = pace.parseGr([
    'c chorded 4-cycle plus isolated vertex 5',
    '',
    'p tw 5 6',
    '1 2',
    '2 1',
    '2 3',
    '3 3',
    '3 4',
    '4 1',
    '1 3',
  ].join('\n'));
  assert.equal(parsed.error, undefined);
  assert.equal(parsed.count, 5);
  assert.deepEqual(parsed.edges, [[1, 2], [2, 3], [3, 4], [4, 1], [1, 3]]);
});

test('parseGr handles empty graphs and endpoints past the declared p line', () => {
  const empty = pace.parseGr('p tw 0 0\n');
  assert.deepEqual(empty, { count: 0, edges: [] });

  const grown = pace.parseGr('p tw 2 1\n1 6\n');
  assert.deepEqual(grown, { count: 6, edges: [[1, 6]] });
});

test('parseGr rejects malformed p lines and invalid edge lines', () => {
  for (const bad of [
    'p tw -1 0\n',
    'p tw nope 0\n',
    'p tw 1.5 0\n',
    'p tw 3 1\n0 2\n',
    'p tw 3 1\n1 2 3\n',
    'p tw 3 1\n1\n',
    'p tw 3 1\n1 two\n',
    'p tw 3 1\n1.5 2\n',
  ]) {
    const parsed = pace.parseGr(bad);
    assert.equal(typeof parsed.error, 'string', `expected error for ${JSON.stringify(bad)}`);
  }
});

test('parseTd reads headers, empty and non-empty bags, and tree edges', () => {
  const parsed = pace.parseTd([
    'c decomposition',
    's td 3 3 4',
    'b 1 1 2 3',
    'b 2 2 3 4',
    'b 3',
    '1 2',
    '2 3',
  ].join('\n'));
  assert.equal(parsed.error, undefined);
  assert.deepEqual(parsed.header, { bags: 3, largest: 3, vertices: 4 });
  assert.deepEqual([...parsed.bags.entries()], [[1, [1, 2, 3]], [2, [2, 3, 4]], [3, []]]);
  assert.deepEqual(parsed.edges, [[1, 2], [2, 3]]);
});

test('parseTd rejects missing s lines, malformed bags, and malformed tree edges', () => {
  assert.match(pace.parseTd('b 1 1 2\n').error, /no s line/);
  for (const bad of [
    's td 1 1 1\nb 0 1\n',
    's td 1 1 1\nb 1 0\n',
    's td 1 1 1\nb 1 foo\n',
    's td 1 1 1\nb nope 1\n',
    's td 2 1 1\nb 1 1\nb 2 1\n1 0\n',
    's td 2 1 1\nb 1 1\nb 2 1\n1 2 3\n',
    's td 2 1 1\nb 1 1\nb 2 1\n1\n',
    'error: bad graph\n',
  ]) {
    const parsed = pace.parseTd(bad);
    assert.equal(typeof parsed.error, 'string', `expected error for ${JSON.stringify(bad)}`);
  }
});

test('EXAMPLES have unique keys and every generator produces parseable PACE .gr text', () => {
  const keys = new Set();
  for (const example of pace.EXAMPLES) {
    assert.ok(example.key && !keys.has(example.key), `duplicate or empty key: ${example.key}`);
    keys.add(example.key);
    assert.ok(example.name.length > 0);
    if (example.file !== undefined) {
      assert.ok(fs.existsSync(path.join(root, example.file)), `missing example file ${example.file}`);
    } else {
      assert.equal(typeof example.make, 'function');
    }
  }

  const expectedCounts = [
    ['grid6', 36, 60],
    ['petersen', 10, 15],
    ['3-tree', 40, 3 * 40 - 6],
    ['hypercube5', 32, 80],
    ['grid20', 400, 760],
    ['cube7', 343, 3 * 7 * 7 * 6],
  ];
  for (const [key, vertices, edges] of expectedCounts) {
    const example = pace.EXAMPLES.find(item => item.key === key);
    const parsed = pace.parseGr(example.make());
    assert.equal(parsed.error, undefined, `${key}: ${parsed.error}`);
    assert.equal(parsed.count, vertices, `${key} vertex count`);
    assert.equal(parsed.edges.length, edges, `${key} edge count`);
  }

  // Deterministic PRNG produces identical random graphs across calls.
  assert.equal(pace.kTree(3, 20, 7), pace.kTree(3, 20, 7));
  assert.equal(pace.randomGraph(30, 45, 7), pace.randomGraph(30, 45, 7));
});
