"use strict";

// PACE `.gr`/`.td` parsers and built-in example graph generators.
const goatdPace = (() => {
  // Deterministic generator for repeatable example graphs and layout jitter.
  function mulberry32(seed) {
    let state = seed >>> 0;
    return () => {
      state = (state + 0x6d2b79f5) >>> 0;
      let t = Math.imul(state ^ (state >>> 15), 1 | state);
      t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
      return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
    };
  }

  function isPositiveInteger(value) {
    return Number.isInteger(value) && value >= 1;
  }

  // A PACE `.gr` graph: `c` comment lines, a `p tw <vertices> <edges>` line, and
  // one edge per line as a pair of 1-based vertex numbers.
  function parseGr(text) {
    const edges = [];
    const seen = new Set();
    let count = 0;
    const lines = text.split("\n");
    for (let i = 0; i < lines.length; i++) {
      const line = lines[i].trim();
      if (line === "" || line.startsWith("c")) continue;
      const fields = line.split(/\s+/);
      if (fields[0] === "p") {
        const declared = Number(fields[2]);
        if (!Number.isInteger(declared) || declared < 0) {
          return { error: `line ${i + 1} has no vertex count` };
        }
        count = Math.max(count, declared);
        continue;
      }
      const u = Number(fields[0]);
      const v = Number(fields[1]);
      if (fields.length !== 2 || !isPositiveInteger(u) || !isPositiveInteger(v)) {
        return { error: `line ${i + 1} is not a comment, a p line or an edge` };
      }
      count = Math.max(count, u, v);
      // A self-loop or a repeat draws nothing new.
      const key = u < v ? `${u}:${v}` : `${v}:${u}`;
      if (u !== v && !seen.has(key)) {
        seen.add(key);
        edges.push([u, v]);
      }
    }
    return { count, edges };
  }

  // A PACE `.td`: `s td <bags> <largest bag> <vertices>`, then `b <i> <v>...` per
  // bag, then one tree edge per line as a pair of bag numbers.
  function parseTd(text) {
    const bags = new Map();
    const edges = [];
    let header = null;
    const lines = text.split("\n");
    for (let i = 0; i < lines.length; i++) {
      const line = lines[i].trim();
      if (line === "" || line.startsWith("c")) continue;
      const fields = line.split(/\s+/);
      if (fields[0] === "s") {
        header = {
          bags: Number(fields[2]),
          largest: Number(fields[3]),
          vertices: Number(fields[4]),
        };
        continue;
      }
      if (fields[0] === "b") {
        const id = Number(fields[1]);
        const vertices = fields.slice(2).map(Number);
        if (!isPositiveInteger(id) || !vertices.every(isPositiveInteger)) {
          return { error: `line ${i + 1} is not a bag` };
        }
        bags.set(id, vertices);
        continue;
      }
      const a = Number(fields[0]);
      const b = Number(fields[1]);
      if (fields.length !== 2 || !isPositiveInteger(a) || !isPositiveInteger(b)) {
        return { error: `line ${i + 1} is not a bag or a tree edge` };
      }
      edges.push([a, b]);
    }
    if (header === null) return { error: "there is no s line" };
    return { header, bags, edges };
  }

  // The `.gr` text of a graph: a comment naming it, the problem line, then an
  // edge per line with the smaller vertex first.
  function gr(comment, count, edges) {
    const lines = [`c ${comment}`, `p tw ${count} ${edges.length}`];
    for (const [u, v] of edges) lines.push(u < v ? `${u} ${v}` : `${v} ${u}`);
    return lines.join("\n") + "\n";
  }

  // Vertices row by row, each joined to the one on its right and the one below.
  function grid(rows, columns, comment) {
    const edges = [];
    for (let r = 0; r < rows; r++) {
      for (let c = 0; c < columns; c++) {
        const v = r * columns + c + 1;
        if (c + 1 < columns) edges.push([v, v + 1]);
        if (r + 1 < rows) edges.push([v, v + columns]);
      }
    }
    return gr(comment, rows * columns, edges);
  }

  // An n×n×n grid: each vertex joined to the next one along each axis.
  function cubeGrid(n) {
    const at = (x, y, z) => (x * n + y) * n + z + 1;
    const edges = [];
    for (let x = 0; x < n; x++) {
      for (let y = 0; y < n; y++) {
        for (let z = 0; z < n; z++) {
          if (x + 1 < n) edges.push([at(x, y, z), at(x + 1, y, z)]);
          if (y + 1 < n) edges.push([at(x, y, z), at(x, y + 1, z)]);
          if (z + 1 < n) edges.push([at(x, y, z), at(x, y, z + 1)]);
        }
      }
    }
    return gr(`a ${n}x${n}x${n} grid, ${n * n * n} vertices`, n * n * n, edges);
  }

  // The d-dimensional hypercube: the vertices are the d-bit numbers, joined
  // when they differ in one bit.
  function hypercube(d) {
    const count = 1 << d;
    const edges = [];
    for (let u = 0; u < count; u++) {
      for (let b = 0; b < d; b++) {
        const v = u ^ (1 << b);
        if (u < v) edges.push([u + 1, v + 1]);
      }
    }
    return gr(`the ${d}-dimensional hypercube, ${count} vertices`, count, edges);
  }

  // The outer 5-cycle, the inner pentagram, and a spoke between each pair.
  function petersen() {
    const edges = [];
    for (let i = 0; i < 5; i++) {
      edges.push([i + 1, ((i + 1) % 5) + 1]);
      edges.push([i + 6, ((i + 2) % 5) + 6]);
      edges.push([i + 1, i + 6]);
    }
    return gr("the Petersen graph; its treewidth is 4", 10, edges);
  }

  // A random k-tree: a clique of k + 1 vertices, then each further vertex
  // joined to every vertex of a k-clique already there, chosen at random. Its
  // treewidth is exactly k, so the answer is known however large it gets.
  function kTree(k, count, seed) {
    const random = mulberry32(seed);
    const edges = [];
    const cliques = [];
    const first = Array.from({ length: k + 1 }, (_, i) => i + 1);
    for (let i = 0; i <= k; i++) {
      for (let j = i + 1; j <= k; j++) edges.push([first[i], first[j]]);
      cliques.push(first.filter((_, at) => at !== i));
    }
    for (let v = k + 2; v <= count; v++) {
      const clique = cliques[Math.floor(random() * cliques.length)];
      for (const u of clique) {
        edges.push([u, v]);
        cliques.push([...clique.filter((w) => w !== u), v]);
      }
    }
    const comment = `a random ${k}-tree on ${count} vertices; its treewidth is exactly ${k}`;
    return gr(comment, count, edges);
  }

  // A random graph with the given number of edges, no two alike and none a
  // loop. A vertex may be left with no edge at all.
  function randomGraph(count, size, seed) {
    const random = mulberry32(seed);
    const taken = new Set();
    const edges = [];
    while (edges.length < size) {
      const u = 1 + Math.floor(random() * count);
      const v = 1 + Math.floor(random() * count);
      if (u === v) continue;
      const key = Math.min(u, v) * (count + 1) + Math.max(u, v);
      if (taken.has(key)) continue;
      taken.add(key);
      edges.push([u, v]);
    }
    const comment = `a random graph on ${count} vertices with ${size} edges, seed ${seed}`;
    return gr(comment, count, edges);
  }

  // The row of example graphs: each has a key for the address bar, the name on
  // its button, and either a generator (`make`) or a file fetched beside the
  // page (`file`). The first is what the page opens with unless the address
  // names another.
  const EXAMPLES = [
    { key: "grid6", name: "6×6 grid", make: () => grid(6, 6, "a 6x6 grid; its treewidth is 6") },
    { key: "petersen", name: "Petersen graph", make: petersen },
    { key: "3-tree", name: "random 3-tree, 40 vertices", make: () => kTree(3, 40, 1) },
    { key: "hypercube5", name: "5-dimensional hypercube", make: () => hypercube(5) },
    { key: "grid20", name: "20×20 grid", make: () => grid(20, 20, "a 20x20 grid; its treewidth is 20") },
    { key: "cube7", name: "7×7×7 grid", make: () => cubeGrid(7) },
    { key: "mcc2025-093", name: "Model Counting Competition CNF, 1,843 vertices", file: "mcc2025-track1-093.gr" },
    { key: "4-tree", name: "random 4-tree, 2,000 vertices", make: () => kTree(4, 2000, 1) },
    { key: "sparse3000", name: "random sparse graph, 3,000 vertices", make: () => randomGraph(3000, 4500, 1) },
    { key: "grid100", name: "100×100 grid, 10,000 vertices", make: () => grid(100, 100, "a 100x100 grid; its treewidth is 100") },
  ];

  return {
    mulberry32,
    parseGr,
    parseTd,
    gr,
    grid,
    cubeGrid,
    hypercube,
    petersen,
    kTree,
    randomGraph,
    EXAMPLES,
  };
})();

if (typeof module !== "undefined") module.exports = goatdPace;
