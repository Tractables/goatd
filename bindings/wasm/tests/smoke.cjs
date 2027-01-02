const assert = require('node:assert/strict');
const path = require('node:path');
const pace = require('../pace.js');
const runtime = require('../runtime.js');
const createGoatd = require(path.resolve(process.argv[2]));

(async () => {
  const solver = await createGoatd();
  const graph = 'p tw 4 5\n1 2\n2 3\n3 4\n4 1\n1 3\n';

  // Exceeds the module stack while retaining a small graph.
  const largeComment = 'c ' + 'x'.repeat(9 * 1024 * 1024) + '\n' + graph;
  const fromLarge = pace.parseTd(runtime.decompose(solver, largeComment, 0, 0, 0));
  assert.equal(fromLarge.error, undefined);
  assert.equal(fromLarge.header.largest - 1, 2);

  // Exercise all five construction orders, including C++ FlowCutter (Wasm EH)
  // and the page's default portfolio.
  const cases = [
    { name: 'minfill', order: 0, seed: 0, budget: 0 },
    { name: 'mindegree', order: 1, seed: 0, budget: 0 },
    { name: 'nested-dissection', order: 2, seed: 0, budget: 0 },
    { name: 'flowcutter', order: 3, seed: 0, budget: 200 },
    { name: 'portfolio', order: 4, seed: 0, budget: 200 },
  ];
  for (const { name, order, seed, budget } of cases) {
    const td = runtime.decompose(solver, graph, order, seed, budget);
    const parsed = pace.parseTd(td);
    assert.equal(parsed.error, undefined, `${name}: ${td}`);
    assert.equal(parsed.header.largest - 1, 2, `${name}: unexpected width`);
    assert.equal(parsed.header.vertices, 4, `${name}: unexpected vertex count`);
    assert.equal(parsed.bags.size, parsed.header.bags, `${name}: bag count mismatch`);
  }

  // Invalid inputs and rejected option combinations return `error: ...`.
  const badGraph = runtime.decompose(solver, 'not a graph\n', 0, 0, 0);
  assert.match(badGraph, /^error: /);

  const badOrder = runtime.decompose(solver, graph, 99, 0, 0);
  assert.match(badOrder, /^error: .*99/);

  const badSeed = runtime.decompose(solver, graph, 3, 1, 200);
  assert.match(badSeed, /^error: .*seed/i);
})().catch(error => { console.error(error); process.exitCode = 1; });
