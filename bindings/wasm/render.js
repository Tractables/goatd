"use strict";

// Pure 2D graph/tree layouts and SVG/summary markup (no DOM access).
const goatdRender = (() => {
  const { mulberry32 } = typeof goatdPace !== "undefined" ? goatdPace : require("./pace.js");

  // A drawing past these sizes is a grey smear, so the panel says so instead
  // and offers to draw it anyway.
  const MAX_DRAWN_VERTICES = 500;
  const MAX_DRAWN_EDGES = 1500;
  const MAX_DRAWN_BAGS = 200;
  // Up to this many vertices, each is drawn larger with its number on it.
  const LABELLED_VERTICES = 90;
  // A graph drawn anyway gets this many vertex-pair updates of the stress
  // layout, about three seconds' worth; when that buys fewer rounds than the
  // minimum, the pivot layout draws it instead.
  const LAYOUT_WORK = 4e8;
  const MIN_LAYOUT_ROUNDS = 80;

  // ------------------------------------------------------------ graph layout

  // The neighbours of every vertex in two flat arrays: those of `v` are
  // `neighbours[start[v]]` up to `neighbours[start[v + 1]]`.
  function neighbourLists(count, edges) {
    const degree = new Int32Array(count + 2);
    for (const [u, v] of edges) {
      degree[u]++;
      degree[v]++;
    }
    const start = new Int32Array(count + 2);
    let total = 0;
    for (let v = 1; v <= count; v++) {
      start[v] = total;
      total += degree[v];
    }
    start[count + 1] = total;
    const next = start.slice();
    const neighbours = new Int32Array(total);
    for (const [u, v] of edges) {
      neighbours[next[u]++] = v;
      neighbours[next[v]++] = u;
    }
    return { start, neighbours };
  }

  // The number of edges apart every pair of vertices is, by breadth-first search
  // from each of them in turn, as one row of `count` numbers per vertex. Two
  // vertices in different components are given a distance somewhat past the
  // longest path in the graph, which separates the components without letting
  // them drift arbitrarily far apart.
  function graphDistances(count, edges) {
    const { start, neighbours } = neighbourLists(count, edges);
    const distance = new Float64Array(count * count);
    const queue = new Int32Array(count);
    let longest = 1;
    for (let source = 1; source <= count; source++) {
      const row = (source - 1) * count;
      distance.fill(-1, row, row + count);
      distance[row + source - 1] = 0;
      queue[0] = source;
      for (let head = 0, tail = 1; head < tail; head++) {
        const at = queue[head];
        for (let i = start[at]; i < start[at + 1]; i++) {
          const to = neighbours[i];
          if (distance[row + to - 1] >= 0) continue;
          distance[row + to - 1] = distance[row + at - 1] + 1;
          longest = Math.max(longest, distance[row + to - 1]);
          queue[tail++] = to;
        }
      }
    }
    for (let i = 0; i < distance.length; i++) {
      if (distance[i] < 0) distance[i] = longest * 1.5;
    }
    return distance;
  }

  // Stress majorization: move each vertex to the place that best agrees with
  // where all the others would like it to be, given the number of edges between
  // them, weighting a pair by 1/distance^2 so short distances matter most. Every
  // round lowers the disagreement, and a few hundred rounds settle it.
  //
  // Vertices start on a circle, jittered so that a symmetric graph does not sit
  // in a perfectly balanced position that the update cannot leave. The jitter
  // comes from a fixed seed, so the same graph always draws the same way.
  //
  // Both the distances and the rounds are quadratic in the vertex count. Up to
  // MAX_DRAWN_VERTICES the layout runs its full rounds; past it, when the
  // drawing is asked for anyway, it gets LAYOUT_WORK pair updates in all, and
  // when that buys fewer than MIN_LAYOUT_ROUNDS rounds, layoutGraphByPivots.
  function layoutGraph(count, edges, rounds = 300) {
    const xs = new Float64Array(count + 1);
    const ys = new Float64Array(count + 1);
    if (count === 0) return { xs, ys };

    const random = mulberry32(0x9e3779b9);
    for (let v = 1; v <= count; v++) {
      const angle = (2 * Math.PI * (v - 1)) / count;
      xs[v] = Math.cos(angle) + 0.05 * (random() - 0.5);
      ys[v] = Math.sin(angle) + 0.05 * (random() - 0.5);
    }
    if (count === 1) {
      xs[1] = 0.5;
      ys[1] = 0.5;
      return { xs, ys };
    }

    const distance = graphDistances(count, edges);
    const weight = new Float64Array(count * count);
    const rowWeight = new Float64Array(count + 1);
    for (let i = 1; i <= count; i++) {
      const row = (i - 1) * count;
      let sum = 0;
      for (let j = 1; j <= count; j++) {
        if (i === j) continue;
        const target = distance[row + j - 1];
        weight[row + j - 1] = 1 / (target * target);
        sum += weight[row + j - 1];
      }
      rowWeight[i] = sum;
    }

    const nextX = new Float64Array(count + 1);
    const nextY = new Float64Array(count + 1);
    for (let round = 0; round < rounds; round++) {
      for (let i = 1; i <= count; i++) {
        const row = (i - 1) * count;
        const x = xs[i];
        const y = ys[i];
        let sumX = 0;
        let sumY = 0;
        for (let j = 1; j <= count; j++) {
          if (i === j) continue;
          const ex = x - xs[j];
          const ey = y - ys[j];
          let length = Math.sqrt(ex * ex + ey * ey);
          if (length < 1e-9) length = 1e-9;
          const pull = distance[row + j - 1] / length;
          sumX += weight[row + j - 1] * (xs[j] + ex * pull);
          sumY += weight[row + j - 1] * (ys[j] + ey * pull);
        }
        nextX[i] = sumX / rowWeight[i];
        nextY[i] = sumY / rowWeight[i];
      }
      xs.set(nextX);
      ys.set(nextY);
    }

    return squareUp(count, xs, ys);
  }

  // Neither layout fixes which way up the drawing is, and both usually land
  // askew. Turning the drawing so that its bounding box is as small as it can
  // be squares up a grid and lays a long graph flat; it is then fitted to the
  // unit square, both axes scaled alike, and centred.
  function squareUp(count, xs, ys) {
    let turn = 0;
    let smallest = Infinity;
    for (let degrees = 0; degrees < 90; degrees++) {
      const angle = (degrees * Math.PI) / 180;
      const cos = Math.cos(angle);
      const sin = Math.sin(angle);
      let lowX = Infinity;
      let highX = -Infinity;
      let lowY = Infinity;
      let highY = -Infinity;
      for (let v = 1; v <= count; v++) {
        const x = xs[v] * cos - ys[v] * sin;
        const y = xs[v] * sin + ys[v] * cos;
        lowX = Math.min(lowX, x);
        highX = Math.max(highX, x);
        lowY = Math.min(lowY, y);
        highY = Math.max(highY, y);
      }
      const area = (highX - lowX) * (highY - lowY);
      if (area < smallest - 1e-12) {
        smallest = area;
        turn = angle;
      }
    }
    const cos = Math.cos(turn);
    const sin = Math.sin(turn);
    for (let v = 1; v <= count; v++) {
      const x = xs[v] * cos - ys[v] * sin;
      ys[v] = xs[v] * sin + ys[v] * cos;
      xs[v] = x;
    }

    return fitUnit(count, xs, ys);
  }

  // Fit a drawing to the unit square, scaling both axes by the same factor so
  // it is not stretched, and centre what is left over.
  function fitUnit(count, xs, ys) {
    let minX = Infinity;
    let maxX = -Infinity;
    let minY = Infinity;
    let maxY = -Infinity;
    for (let v = 1; v <= count; v++) {
      minX = Math.min(minX, xs[v]);
      maxX = Math.max(maxX, xs[v]);
      minY = Math.min(minY, ys[v]);
      maxY = Math.max(maxY, ys[v]);
    }
    const extent = Math.max(maxX - minX, maxY - minY, 1e-9);
    const shiftX = (extent - (maxX - minX)) / 2;
    const shiftY = (extent - (maxY - minY)) / 2;
    for (let v = 1; v <= count; v++) {
      xs[v] = (xs[v] - minX + shiftX) / extent;
      ys[v] = (ys[v] - minY + shiftY) / extent;
    }
    return { xs, ys };
  }

  // A graph in several pieces is laid out a piece at a time. Laid out
  // together, the pieces would sit at one made-up distance from each other,
  // which puts the small ones on an arc that takes half the drawing or, in the
  // pivot layout, on top of each other far from the large one, which is then
  // squeezed into a corner. Here the largest piece fills the drawing, and the
  // rest, single vertices included, are packed in rows beneath it with their
  // edges drawn at the same length as its.
  function layoutByComponents(count, edges, lay) {
    const { start, neighbours } = neighbourLists(count, edges);
    const seen = new Uint8Array(count + 1);
    const pieces = [];
    for (let v = 1; v <= count; v++) {
      if (seen[v]) continue;
      const members = [v];
      seen[v] = 1;
      for (let i = 0; i < members.length; i++) {
        const u = members[i];
        for (let k = start[u]; k < start[u + 1]; k++) {
          const w = neighbours[k];
          if (!seen[w]) {
            seen[w] = 1;
            members.push(w);
          }
        }
      }
      pieces.push(members);
    }
    if (pieces.length === 1) return lay(count, edges);
    pieces.sort((a, b) => b.length - a.length);

    // Each piece is renumbered and laid out on its own; a small piece takes the
    // full stress layout whatever the large one gets.
    const piece = new Uint32Array(count + 1);
    const index = new Uint32Array(count + 1);
    pieces.forEach((members, p) => members.forEach((v, i) => {
      piece[v] = p;
      index[v] = i + 1;
    }));
    const own = pieces.map(() => []);
    for (const [u, v] of edges) own[piece[u]].push([index[u], index[v]]);
    const laid = pieces.map((members, p) => {
      if (members.length === 1) return null;
      const inner = members.length <= MAX_DRAWN_VERTICES ? layoutGraph(members.length, own[p]) : lay(members.length, own[p]);
      let minX = Infinity;
      let maxX = -Infinity;
      let minY = Infinity;
      let maxY = -Infinity;
      for (let i = 1; i <= members.length; i++) {
        minX = Math.min(minX, inner.xs[i]);
        maxX = Math.max(maxX, inner.xs[i]);
        minY = Math.min(minY, inner.ys[i]);
        maxY = Math.max(maxY, inner.ys[i]);
      }
      const lengths = own[p].map(([u, v]) => Math.hypot(inner.xs[u] - inner.xs[v], inner.ys[u] - inner.ys[v]));
      lengths.sort((a, b) => a - b);
      return { ...inner, minX, minY, width: maxX - minX, height: maxY - minY, edge: lengths[lengths.length >> 1] };
    });

    // The largest piece fills the unit square; every other piece is scaled so
    // that its edges match, never larger than the square, and the pieces go in
    // rows beneath, an edge length apart (a tenth of the square at most, for
    // when the largest piece is a single edge). When even the largest piece is
    // a single vertex, the rows start with it.
    const xs = new Float64Array(count + 1);
    const ys = new Float64Array(count + 1);
    const unit = laid[0] === null ? 0.05 : laid[0].edge;
    const gap = Math.min(Math.max(unit, 0.01), 0.1);
    const place = (p, x, y, scale) => {
      const members = pieces[p];
      const inner = laid[p];
      for (let i = 0; i < members.length; i++) {
        xs[members[i]] = x + (inner === null ? 0 : (inner.xs[i + 1] - inner.minX) * scale);
        ys[members[i]] = y + (inner === null ? 0 : (inner.ys[i + 1] - inner.minY) * scale);
      }
    };
    place(0, 0, 0, 1);
    let x = laid[0] === null ? gap : 0;
    let y = laid[0] === null ? 0 : 1 + 2 * gap;
    let rowHeight = 0;
    for (let p = 1; p < pieces.length; p++) {
      const inner = laid[p];
      const scale = inner === null ? 0 : Math.min(1, unit / Math.max(inner.edge, 1e-9));
      const width = inner === null ? 0 : inner.width * scale;
      const height = inner === null ? 0 : inner.height * scale;
      if (x > 0 && x + width > 1) {
        x = 0;
        y += rowHeight + gap;
        rowHeight = 0;
      }
      place(p, x, y, scale);
      x += width + gap;
      rowHeight = Math.max(rowHeight, height);
    }
    return fitUnit(count, xs, ys);
  }

  // Pivot MDS, for a graph too large for the stress layout: breadth-first
  // search from a few dozen pivots spread through the graph, each the vertex
  // farthest from the pivots before it, then the two leading directions of the
  // squared distances to them, which is classical scaling restricted to the
  // pivots. A grid comes out as a grid. A graph with less shape comes out
  // with vertices that have the same distances to every pivot on top of each
  // other; when that has happened to more than a few, some rounds of stress
  // majorization follow in which each vertex answers only to its neighbours
  // and to the pivots, which pulls them apart (and would only roughen a grid,
  // so a grid gets none). The cost is a search per pivot and a few passes over
  // the vertices, so ten thousand vertices take well under a second.
  function layoutGraphByPivots(count, edges, pivots = 60, rounds = 50) {
    const xs = new Float64Array(count + 1);
    const ys = new Float64Array(count + 1);
    if (count === 0) return { xs, ys };
    if (count === 1) {
      xs[1] = 0.5;
      ys[1] = 0.5;
      return { xs, ys };
    }
    const { start, neighbours } = neighbourLists(count, edges);
    const k = Math.min(pivots, count);
    // Row per vertex, column per pivot.
    const distance = new Float64Array(count * k).fill(-1);
    const nearest = new Float64Array(count + 1).fill(Infinity);
    const queue = new Int32Array(count);
    const pivotAt = new Int32Array(k);
    let longest = 1;
    let pivot = 1;
    for (let p = 0; p < k; p++) {
      pivotAt[p] = pivot;
      distance[(pivot - 1) * k + p] = 0;
      queue[0] = pivot;
      for (let head = 0, tail = 1; head < tail; head++) {
        const at = queue[head];
        const d = distance[(at - 1) * k + p] + 1;
        for (let i = start[at]; i < start[at + 1]; i++) {
          const to = neighbours[i];
          if (distance[(to - 1) * k + p] >= 0) continue;
          distance[(to - 1) * k + p] = d;
          longest = Math.max(longest, d);
          queue[tail++] = to;
        }
      }
      // The next pivot is the vertex farthest from all pivots so far; a vertex
      // no pivot has reached, in another component, comes first.
      let farthest = 0;
      for (let v = 1; v <= count; v++) {
        const d = distance[(v - 1) * k + p];
        if (d >= 0) nearest[v] = Math.min(nearest[v], d);
        if (farthest === 0 || nearest[v] > nearest[farthest]) farthest = v;
      }
      pivot = farthest;
    }
    for (let i = 0; i < distance.length; i++) {
      if (distance[i] < 0) distance[i] = longest * 1.5;
    }
    const raw = distance.slice();

    // Double-centre the squared distances, in place.
    const rowMean = new Float64Array(count + 1);
    const columnMean = new Float64Array(k);
    let mean = 0;
    for (let v = 1; v <= count; v++) {
      const row = (v - 1) * k;
      let sum = 0;
      for (let p = 0; p < k; p++) {
        const square = distance[row + p] * distance[row + p];
        distance[row + p] = square;
        sum += square;
        columnMean[p] += square;
      }
      rowMean[v] = sum / k;
      mean += sum;
    }
    mean /= count * k;
    for (let p = 0; p < k; p++) columnMean[p] /= count;
    for (let v = 1; v <= count; v++) {
      const row = (v - 1) * k;
      for (let p = 0; p < k; p++) {
        distance[row + p] = -0.5 * (distance[row + p] - rowMean[v] - columnMean[p] + mean);
      }
    }

    // The k-by-k product of the centred matrix with itself, then its two
    // leading eigenvectors by power iteration, the second kept orthogonal to
    // the first.
    const product = new Float64Array(k * k);
    for (let v = 1; v <= count; v++) {
      const row = (v - 1) * k;
      for (let a = 0; a < k; a++) {
        const left = distance[row + a];
        if (left === 0) continue;
        for (let b = a; b < k; b++) product[a * k + b] += left * distance[row + b];
      }
    }
    for (let a = 0; a < k; a++) {
      for (let b = a + 1; b < k; b++) product[b * k + a] = product[a * k + b];
    }
    const random = mulberry32(0x2545f491);
    const eigenvector = (avoid) => {
      let vector = Float64Array.from({ length: k }, () => random() - 0.5);
      const next = new Float64Array(k);
      for (let round = 0; round < 300; round++) {
        if (avoid !== null) {
          let dot = 0;
          for (let i = 0; i < k; i++) dot += vector[i] * avoid[i];
          for (let i = 0; i < k; i++) vector[i] -= dot * avoid[i];
        }
        let norm = 0;
        for (let a = 0; a < k; a++) {
          let sum = 0;
          for (let b = 0; b < k; b++) sum += product[a * k + b] * vector[b];
          next[a] = sum;
          norm += sum * sum;
        }
        norm = Math.sqrt(norm) || 1;
        for (let i = 0; i < k; i++) vector[i] = next[i] / norm;
      }
      return vector;
    };
    const first = eigenvector(null);
    const second = eigenvector(first);
    for (let v = 1; v <= count; v++) {
      const row = (v - 1) * k;
      let x = 0;
      let y = 0;
      for (let p = 0; p < k; p++) {
        x += distance[row + p] * first[p];
        y += distance[row + p] * second[p];
      }
      xs[v] = x;
      ys[v] = y;
    }

    // The coordinates are in edge lengths. The rounds are needed when more
    // than one vertex in twenty shares a spot, to a quarter of an edge.
    const spots = new Set();
    for (let v = 1; v <= count; v++) spots.add(`${Math.round(xs[v] * 4)},${Math.round(ys[v] * 4)}`);
    if (spots.size >= 0.95 * count) return squareUp(count, xs, ys);

    // The stress rounds, over neighbours (one edge apart) and pivots (their
    // searched distance apart), from a start jittered by a fixed seed so that
    // vertices on one spot can come apart.
    for (let v = 1; v <= count; v++) {
      xs[v] += 0.1 * (random() - 0.5);
      ys[v] += 0.1 * (random() - 0.5);
    }
    const nextX = new Float64Array(count + 1);
    const nextY = new Float64Array(count + 1);
    const pull = (i, j, target, weight, sums) => {
      const ex = xs[i] - xs[j];
      const ey = ys[i] - ys[j];
      let length = Math.sqrt(ex * ex + ey * ey);
      if (length < 1e-9) length = 1e-9;
      const stretch = target / length;
      sums[0] += weight * (xs[j] + ex * stretch);
      sums[1] += weight * (ys[j] + ey * stretch);
      sums[2] += weight;
    };
    const sums = [0, 0, 0];
    for (let round = 0; round < rounds; round++) {
      for (let i = 1; i <= count; i++) {
        sums[0] = sums[1] = sums[2] = 0;
        for (let n = start[i]; n < start[i + 1]; n++) pull(i, neighbours[n], 1, 1, sums);
        const row = (i - 1) * k;
        for (let p = 0; p < k; p++) {
          const target = raw[row + p];
          if (target === 0) continue;
          pull(i, pivotAt[p], target, 1 / (target * target), sums);
        }
        if (sums[2] === 0) {
          nextX[i] = xs[i];
          nextY[i] = ys[i];
        } else {
          nextX[i] = sums[0] / sums[2];
          nextY[i] = sums[1] / sums[2];
        }
      }
      xs.set(nextX);
      ys.set(nextY);
    }
    return squareUp(count, xs, ys);
  }

  // ------------------------------------------------------------- tree layout

  const BAG_HEIGHT = 24;
  const BAG_PADDING = 9;
  const BAG_GAP = 14;
  const ROW_HEIGHT = 48;
  // One character of the 11px monospace the bag labels are set in.
  const CHARACTER_WIDTH = 6.7;

  // Each bag to the bags joined to it. A tree edge naming a bag the file does
  // not list is dropped.
  function adjacency(bags, edges) {
    const neighbours = new Map();
    for (const id of bags.keys()) neighbours.set(id, []);
    for (const [a, b] of edges) {
      if (!neighbours.has(a) || !neighbours.has(b)) continue;
      neighbours.get(a).push(b);
      neighbours.get(b).push(a);
    }
    return neighbours;
  }

  // Bags become rows by depth. Each subtree is given a horizontal span wide
  // enough for its children side by side, and a bag is centred over its own
  // span, which puts it over the middle of its children.
  function layoutTree(bags, edges) {
    const neighbours = adjacency(bags, edges);
    const nodes = new Map();
    for (const [id, vertices] of bags) {
      const label = vertices.join(" ");
      nodes.set(id, {
        id,
        vertices,
        label,
        width: Math.max(30, label.length * CHARACTER_WIDTH + 2 * BAG_PADDING),
        children: [],
        x: 0,
        y: 0,
      });
    }

    // The largest bag roots the drawing. Anything the walk from it does not
    // reach gets its own root, so a `.td` that is not connected still draws.
    const bySize = [...nodes.keys()].sort(
      (a, b) => nodes.get(b).vertices.length - nodes.get(a).vertices.length || a - b,
    );
    const largest = bySize.length === 0 ? 0 : nodes.get(bySize[0]).vertices.length;
    const reached = new Set();
    const roots = [];
    for (const root of bySize) {
      if (reached.has(root)) continue;
      roots.push(root);
      reached.add(root);
      // Breadth-first, so every bag hangs off the neighbour nearest the root.
      for (let queue = [root], at = 0; at < queue.length; at++) {
        for (const next of neighbours.get(queue[at])) {
          if (reached.has(next)) continue;
          reached.add(next);
          nodes.get(queue[at]).children.push(next);
          queue.push(next);
        }
      }
    }

    const spans = new Map();
    const measure = (root) => {
      const order = [];
      const stack = [root];
      while (stack.length > 0) {
        const id = stack.pop();
        order.push(id);
        for (const child of nodes.get(id).children) stack.push(child);
      }
      for (let i = order.length - 1; i >= 0; i--) {
        const node = nodes.get(order[i]);
        let children = 0;
        for (const child of node.children) children += spans.get(child) + BAG_GAP;
        spans.set(node.id, Math.max(node.width, Math.max(0, children - BAG_GAP)));
      }
    };

    let depth = 0;
    const place = (root, startLeft, startRow) => {
      const stack = [[root, startLeft, startRow]];
      while (stack.length > 0) {
        const [id, left, row] = stack.pop();
        const node = nodes.get(id);
        node.y = row * ROW_HEIGHT;
        node.x = left + (spans.get(id) - node.width) / 2;
        depth = Math.max(depth, row);
        let children = 0;
        for (const child of node.children) children += spans.get(child) + BAG_GAP;
        let cursor = left + (spans.get(id) - Math.max(0, children - BAG_GAP)) / 2;
        for (const child of node.children) {
          stack.push([child, cursor, row + 1]);
          cursor += spans.get(child) + BAG_GAP;
        }
      }
    };

    let cursor = 0;
    for (const root of roots) {
      measure(root);
      place(root, cursor, 0);
      cursor += spans.get(root) + 3 * BAG_GAP;
    }

    return {
      nodes,
      neighbours,
      largest,
      width: Math.max(0, cursor - 3 * BAG_GAP),
      height: roots.length === 0 ? 0 : depth * ROW_HEIGHT + BAG_HEIGHT,
    };
  }

  // ------------------------------------------------------------------ drawing

  // Two decimals is finer than a pixel at these sizes and keeps the markup short.
  function round(value) {
    return Math.round(value * 100) / 100;
  }

  function graphSvg(count, edges, layout, large = false) {
    // The viewBox is about the width the panel gives the drawing, so the labels
    // come out near the size the stylesheet asks for. A large drawing, one past
    // the cap and asked for anyway, takes its natural size instead, about
    // twenty pixels a vertex, and scrolls.
    const size = large ? Math.round(Math.sqrt(count) * 21) : 420;
    const labelled = count <= LABELLED_VERTICES;
    const radius = labelled ? 8 : 4;
    const inset = radius + 6;
    const scale = size - 2 * inset;
    const at = (values, v) => round(inset + values[v] * scale);

    const parts = [
      `<svg class="drawing graph${large ? " large" : ""}" viewBox="0 0 ${size} ${size}"`,
      large ? ` width="${size}" height="${size}"` : "",
      ` role="img" aria-label="the input graph"><g class="edges">`,
    ];
    for (const [u, v] of edges) {
      const ends =
        ` x1="${at(layout.xs, u)}" y1="${at(layout.ys, u)}"` +
        ` x2="${at(layout.xs, v)}" y2="${at(layout.ys, v)}"`;
      // The drawn line has a wide transparent twin, so the edge can be hovered
      // without aiming at a hair line.
      parts.push(`<g class="edge" data-u="${u}" data-v="${v}">`);
      parts.push(`<title>edge ${u} ${v}</title>`);
      parts.push(`<line class="ink"${ends}/><line class="hit"${ends}/></g>`);
    }
    parts.push("</g>");
    for (let v = 1; v <= count; v++) {
      const x = at(layout.xs, v);
      const y = at(layout.ys, v);
      parts.push(`<g class="vertex" data-vertex="${v}">`);
      parts.push(`<title>vertex ${v}</title>`);
      parts.push(`<circle cx="${x}" cy="${y}" r="${radius}"/>`);
      if (labelled) parts.push(`<text x="${x}" y="${y}" dy=".33em">${v}</text>`);
      parts.push("</g>");
    }
    parts.push("</svg>");
    return parts.join("");
  }

  function treeSvg(tree) {
    const inset = 10;
    const width = round(tree.width + 2 * inset);
    const height = round(tree.height + 2 * inset);

    const parts = [
      `<svg class="drawing tree" width="${width}" height="${height}"`,
      ` viewBox="0 0 ${width} ${height}"`,
      ` role="img" aria-label="the tree decomposition"><g class="tree-edges">`,
    ];
    for (const node of tree.nodes.values()) {
      const x1 = round(inset + node.x + node.width / 2);
      const y1 = round(inset + node.y + BAG_HEIGHT);
      for (const id of node.children) {
        const child = tree.nodes.get(id);
        parts.push(
          `<line data-a="${node.id}" data-b="${id}" x1="${x1}" y1="${y1}"`,
          ` x2="${round(inset + child.x + child.width / 2)}"`,
          ` y2="${round(inset + child.y)}"/>`,
        );
      }
    }
    parts.push("</g>");
    // The bags of the largest size are the ones that set the width. When every
    // bag is that size there is nothing to single out.
    const singled = [...tree.nodes.values()].some((node) => node.vertices.length < tree.largest);
    for (const node of tree.nodes.values()) {
      const x = round(inset + node.x);
      const y = round(inset + node.y);
      const widest = singled && node.vertices.length === tree.largest;
      parts.push(`<g class="bag${widest ? " widest" : ""}" data-bag="${node.id}">`);
      parts.push(`<title>bag ${node.id}</title>`);
      parts.push(
        `<rect x="${x}" y="${y}" width="${round(node.width)}"`,
        ` height="${BAG_HEIGHT}" rx="5"/>`,
      );
      parts.push(
        `<text x="${round(inset + node.x + node.width / 2)}"`,
        ` y="${round(y + BAG_HEIGHT / 2)}" dy=".33em">${node.label}</text>`,
      );
      parts.push("</g>");
    }
    parts.push("</svg>");
    return parts.join("");
  }

  // "s td <bags> <largest bag> <vertices>"; the width is one less than the
  // largest bag, clamped at zero for an empty graph whose single bag is empty.
  // The three figures of a result, each a number with its word beside it.
  function summarise(header, elapsed) {
    const stat = (figure, word) => `<span class="stat"><b>${figure}</b>${word}</span>`;
    const ms = elapsed < 1 ? "&lt;1" : String(Math.round(elapsed));
    return stat(Math.max(header.largest - 1, 0), "width") + stat(header.bags, "bags") + stat(ms, "ms");
  }

  return {
    MAX_DRAWN_VERTICES,
    MAX_DRAWN_EDGES,
    MAX_DRAWN_BAGS,
    LABELLED_VERTICES,
    LAYOUT_WORK,
    MIN_LAYOUT_ROUNDS,
    layoutGraph,
    layoutByComponents,
    layoutGraphByPivots,
    layoutTree,
    graphSvg,
    treeSvg,
    summarise,
  };
})();

if (typeof module !== "undefined") module.exports = goatdRender;
