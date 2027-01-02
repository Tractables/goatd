const assert = require('node:assert/strict');
const path = require('node:path');
const { test } = require('node:test');

const root = path.join(__dirname, '..');
const pace = require(path.join(root, 'pace.js'));
const render = require(path.join(root, 'render.js'));

function assertUnitCoords(layout, count) {
  assert.equal(layout.xs.length, count + 1);
  assert.equal(layout.ys.length, count + 1);
  for (let v = 1; v <= count; v++) {
    assert.ok(Number.isFinite(layout.xs[v]) && layout.xs[v] >= -1e-9 && layout.xs[v] <= 1 + 1e-9);
    assert.ok(Number.isFinite(layout.ys[v]) && layout.ys[v] >= -1e-9 && layout.ys[v] <= 1 + 1e-9);
  }
}

test('layoutGraph handles empty, singleton, and connected graphs deterministically', () => {
  const empty = render.layoutGraph(0, []);
  assert.equal(empty.xs.length, 1);

  const single = render.layoutGraph(1, []);
  assert.equal(single.xs[1], 0.5);
  assert.equal(single.ys[1], 0.5);

  const edges = [[1, 2], [2, 3], [3, 4], [4, 1], [1, 3]];
  const first = render.layoutGraph(4, edges, 40);
  const second = render.layoutGraph(4, edges, 40);
  assertUnitCoords(first, 4);
  assert.deepEqual([...first.xs], [...second.xs]);
  assert.deepEqual([...first.ys], [...second.ys]);
});

test('layoutByComponents lays out disconnected components and isolated vertices cleanly', () => {
  const edges = [[1, 2], [2, 3], [3, 1], [4, 5]];
  // Vertex 6 is isolated.
  const layout = render.layoutByComponents(6, edges, (n, e) => render.layoutGraph(n, e, 30));
  assertUnitCoords(layout, 6);

  // All-isolated graph also fits cleanly.
  const isolated = render.layoutByComponents(4, [], (n, e) => render.layoutGraph(n, e, 10));
  assertUnitCoords(isolated, 4);
});

test('layoutGraphByPivots handles grids and triggers stress separation on symmetric stars', () => {
  assert.deepEqual(render.layoutGraphByPivots(1, []).xs[1], 0.5);

  const grid = pace.parseGr(pace.grid(5, 5, '5x5'));
  const gridLayout = render.layoutGraphByPivots(grid.count, grid.edges, 12, 20);
  assertUnitCoords(gridLayout, grid.count);

  // Every leaf of a star shares identical pivot distances once pivots saturate,
  // exercising the post-MDS stress-separation branch.
  const starEdges = Array.from({ length: 30 }, (_, i) => [1, i + 2]);
  const starLayout = render.layoutGraphByPivots(31, starEdges, 6, 10);
  assertUnitCoords(starLayout, 31);
});

test('graphSvg renders vertices, edges, labels below cap, and large-mode dimensions', () => {
  const edges = [[1, 2], [2, 3], [3, 1]];
  const layout = render.layoutGraph(3, edges, 20);
  const small = render.graphSvg(3, edges, layout, false);
  assert.match(small, /^<svg class="drawing graph" viewBox="0 0 420 420"/);
  assert.match(small, /data-u="1" data-v="2"/);
  assert.match(small, /data-vertex="3"/);
  assert.match(small, /<text [^>]*>3<\/text>/);

  const large = render.graphSvg(3, edges, layout, true);
  assert.match(large, /^<svg class="drawing graph large"/);
  assert.match(large, / width="\d+" height="\d+"/);

  // Past LABELLED_VERTICES, vertex text labels are omitted.
  const manyCount = render.LABELLED_VERTICES + 1;
  const manyLayout = {
    xs: new Float64Array(manyCount + 1).fill(0.5),
    ys: new Float64Array(manyCount + 1).fill(0.5),
  };
  const unlabelled = render.graphSvg(manyCount, [], manyLayout, false);
  assert.doesNotMatch(unlabelled, /<text /);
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
  const tree = render.layoutTree(bags, edges);
  assert.equal(tree.nodes.size, count);
  assert.equal(tree.largest, 2);
  assert.equal(tree.nodes.get(1).y, 0);
  assert.equal(tree.nodes.get(count).y, (count - 1) * 48);
  assert.equal(tree.height, (count - 1) * 48 + 24);
  assert.ok(tree.width > 0 && Number.isFinite(tree.nodes.get(count).x));
});

test('layoutTree centres branching trees, ignores dangling edges, and separates disconnected components', () => {
  const bags = new Map([
    [1, [1, 2, 3]],
    [2, [1, 2]],
    [3, [2, 3]],
    [4, [1]],
    [5, [2]],
    [6, [9]],
  ]);
  const edges = [[1, 2], [1, 3], [2, 4], [2, 5], [1, 99]];
  const tree = render.layoutTree(bags, edges);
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

  const empty = render.layoutTree(new Map(), []);
  assert.equal(empty.width, 0);
  assert.equal(empty.height, 0);
  assert.equal(empty.largest, 0);
});

test('treeSvg marks widest bags only when bag sizes vary', () => {
  const mixed = render.layoutTree(
    new Map([[1, [1, 2, 3]], [2, [2, 3]]]),
    [[1, 2]],
  );
  const mixedSvg = render.treeSvg(mixed);
  assert.match(mixedSvg, /^<svg class="drawing tree"/);
  assert.match(mixedSvg, /class="bag widest" data-bag="1"/);
  assert.match(mixedSvg, /class="bag" data-bag="2"/);
  assert.match(mixedSvg, /data-a="1" data-b="2"/);

  const uniform = render.layoutTree(
    new Map([[1, [1, 2]], [2, [2, 3]]]),
    [[1, 2]],
  );
  assert.doesNotMatch(render.treeSvg(uniform), /widest/);
});

test('summarise clamps empty-graph width at 0 instead of -1 and formats elapsed time', () => {
  const empty = pace.parseTd('s td 1 0 0\nb 1\n');
  assert.equal(empty.error, undefined);
  const html = render.summarise(empty.header, 0.4);
  assert.match(html, /<b>0<\/b>width/);
  assert.match(html, /<b>&lt;1<\/b>ms/);
  assert.doesNotMatch(html, /-1/);

  const single = pace.parseTd('s td 1 1 1\nb 1 1\n');
  assert.match(render.summarise(single.header, 2), /<b>0<\/b>width/);

  const small = pace.parseTd('s td 2 3 4\nb 1 1 2 3\nb 2 2 3 4\n1 2\n');
  assert.match(render.summarise(small.header, 12.6), /<b>2<\/b>width/);
  assert.match(render.summarise(small.header, 12.6), /<b>2<\/b>bags/);
  assert.match(render.summarise(small.header, 12.6), /<b>13<\/b>ms/);
});
