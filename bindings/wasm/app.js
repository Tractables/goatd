"use strict";

// Page controls, zoom, hover cross-highlighting, URL state, and Web Worker lifecycle.

// A `.td` text past this many bytes is kept for Copy and Save but not put on
// the page, where a construction gone wrong on a large graph can return tens
// of megabytes.
const MAX_SHOWN_OUTPUT = 2 * 1024 * 1024;

// The host keeps the page's files in caches for a while, so the workflow
// stamps the references in index.html with the commit (app.js?v=<sha>), and
// the stamp goes on to every file the page loads: a new page never runs with
// an older file a browser still holds. Opened by hand there is no stamp and
// the names are plain.
const stamp = typeof document === "undefined" || document.currentScript === null
  ? ""
  : new URL(document.currentScript.src).search;

// A graph shipped as a file beside the page.
function fetched(file) {
  return fetch(file + stamp).then((response) => {
    if (!response.ok) throw new Error(`${response.status} for ${file}`);
    return response.text();
  });
}

// Reads an unsigned integer setting from an input or select element. An empty
// optional number field means zero, while unparseable text (`validity.badInput`)
// is rejected rather than falling through as blank.
function readUnsignedField(field, id, allowBlank = false) {
  if (field.validity?.badInput) {
    throw new Error(`${id} must be an integer from 0 to 4294967295`);
  }
  if (allowBlank && field.value === "") return 0;
  const runtime = typeof goatdRuntime !== "undefined" ? goatdRuntime : require("./runtime.js");
  return runtime.unsigned(field.value, id);
}

// --------------------------------------------------------------- the page

if (typeof document !== "undefined") {
  const { parseGr, parseTd, EXAMPLES } = goatdPace;
  const {
    MAX_DRAWN_VERTICES,
    MAX_DRAWN_EDGES,
    MAX_DRAWN_BAGS,
    LAYOUT_WORK,
    MIN_LAYOUT_ROUNDS,
    layoutGraph,
    layoutByComponents,
    layoutGraphByPivots,
    layoutTree,
    graphSvg,
    treeSvg,
    summarise,
  } = goatdRender;

  const element = (id) => document.getElementById(id);
  const graphView = element("graph-view");
  const treeView = element("tree-view");
  let drawnGraph = "";
  // What hovering needs of the decomposition on show: the bags, which bags
  // are joined, and which bags hold each vertex. Null while none is drawn.
  let shown = null;
  // The `.td` text of the last run, whole, whether or not it is on the page.
  let result = "";
  // The graph in the box and the decomposition of the last run, read; either
  // is null when there is nothing to draw.
  let parsedGraph = null;
  let parsedTree = null;

  // A note in a panel, with a button to draw what was held back when there
  // is something to draw.
  const note = (text, anyway = false) =>
    `<p class="note">${text}${anyway ? ' <button type="button" class="anyway">Draw it anyway</button>' : ""}</p>`;

  function drawGraph(resetStatus = true) {
    const text = element("graph").value;
    if (text === drawnGraph) return;
    drawnGraph = text;
    activeRun = 0;
    clearHighlight();
    // Whatever is on show belongs to the graph that was there before.
    treeView.innerHTML = note("Press Decompose.");
    element("legend").hidden = true;
    element("zoom").hidden = true;
    shown = null;
    parsedTree = null;
    element("output").textContent = "";
    result = "";
    element("result-summary").textContent = "";
    element("result-summary").classList.remove("failed");
    element("raw").open = false;
    element("copy").disabled = true;
    element("save").disabled = true;
    if (resetStatus && ready && !running) element("status").textContent = "ready";

    parsedGraph = null;
    vertexElements = new Map();
    const graph = parseGr(text);
    if (graph.error !== undefined) {
      graphView.innerHTML = note(`Not drawn: ${graph.error}.`);
      return;
    }
    if (graph.count === 0) {
      graphView.innerHTML = note("Nothing to draw yet.");
      return;
    }
    parsedGraph = graph;
    if (graph.count > MAX_DRAWN_VERTICES || graph.edges.length > MAX_DRAWN_EDGES) {
      graphView.innerHTML = note(
        `Not drawn: ${graph.count} vertices and ${graph.edges.length} edges is` +
          " past what is readable here.",
        true,
      );
      return;
    }
    renderGraph(false);
  }

  function renderGraph(large) {
    const { count, edges } = parsedGraph;
    const rounds = large ? Math.min(300, Math.floor(LAYOUT_WORK / (count * count))) : 300;
    const layout = layoutByComponents(count, edges, (n, e) =>
      rounds >= MIN_LAYOUT_ROUNDS ? layoutGraph(n, e, rounds) : layoutGraphByPivots(n, e),
    );
    graphView.innerHTML = graphSvg(count, edges, layout, large);
    vertexElements = new Map();
    for (const vertex of graphView.querySelectorAll(".vertex")) {
      vertexElements.set(vertex.dataset.vertex, vertex);
    }
  }

  function drawTree() {
    element("legend").hidden = true;
    element("zoom").hidden = true;
    shown = null;
    if (parsedTree.bags.size > MAX_DRAWN_BAGS) {
      treeView.innerHTML = note(
        `Not drawn: ${parsedTree.bags.size} bags is past what is readable here.`,
        true,
      );
      return;
    }
    renderTree();
  }

  function renderTree() {
    const tree = layoutTree(parsedTree.bags, parsedTree.edges);
    treeView.innerHTML = treeSvg(tree);
    element("legend").hidden = treeView.querySelector(".bag.widest") === null;
    element("zoom").hidden = false;
    zoom = "auto";
    applyZoom();
    const holders = new Map();
    for (const [id, vertices] of parsedTree.bags) {
      for (const v of vertices) {
        if (!holders.has(v)) holders.set(v, []);
        holders.get(v).push(id);
      }
    }
    const bagElements = new Map();
    for (const bag of treeView.querySelectorAll(".bag")) bagElements.set(bag.dataset.bag, bag);
    shown = { bags: parsedTree.bags, neighbours: tree.neighbours, holders, bagElements };
  }

  // Runs `work` after the browser has had a frame to paint what was just put
  // on the page, since the work holds the tab. A tab in the background paints
  // no frame, so a timer starts it there instead; whichever comes first, once.
  function afterPaint(work) {
    let started = false;
    const start = () => {
      if (started) return;
      started = true;
      work();
    };
    requestAnimationFrame(() => setTimeout(start, 0));
    setTimeout(start, 250);
  }

  graphView.addEventListener("click", (event) => {
    if (event.target.closest(".anyway") === null) return;
    graphView.innerHTML = note("Laying out…");
    afterPaint(() => renderGraph(true));
  });
  treeView.addEventListener("click", (event) => {
    if (event.target.closest(".anyway") !== null) renderTree();
  });

  // The tree's zoom: a factor, "fit" for whatever fills the panel's width,
  // or "auto", which fits when that leaves the labels at least half their
  // size and otherwise draws at full size to scroll. The room is the panel's
  // box less border and padding, which a scrollbar coming or going does not
  // move, so the decision does not feed back on itself. The scroll starts
  // with the root, which sits over the middle of the drawing, in view.
  let zoom = "auto";
  function applyZoom() {
    const svg = treeView.querySelector("svg.tree");
    if (svg === null) return;
    const style = getComputedStyle(treeView);
    const room =
      treeView.getBoundingClientRect().width -
      parseFloat(style.borderLeftWidth) -
      parseFloat(style.borderRightWidth) -
      parseFloat(style.paddingLeft) -
      parseFloat(style.paddingRight);
    const natural = Number(svg.getAttribute("width"));
    const fit = Math.min(1, room / natural);
    const factor = zoom === "fit" ? fit : zoom === "auto" ? (fit >= 0.5 ? fit : 1) : zoom;
    svg.style.width = `${natural * factor}px`;
    svg.style.height = `${Number(svg.getAttribute("height")) * factor}px`;
    element("zoom-level").textContent = `${Math.round(factor * 100)}%`;
    treeView.scrollLeft = (treeView.scrollWidth - treeView.clientWidth) / 2;
  }
  element("zoom").addEventListener("click", (event) => {
    const button = event.target.closest("button");
    const svg = treeView.querySelector("svg.tree");
    if (button === null || svg === null) return;
    const current = parseFloat(svg.style.width) / Number(svg.getAttribute("width"));
    const asked = button.dataset.zoom;
    if (asked === "fit") zoom = "fit";
    else if (asked === "one") zoom = 1;
    else if (asked === "in") zoom = Math.min(4, current * 1.25);
    else zoom = Math.max(0.02, current / 1.25);
    applyZoom();
  });

  // The panel's width follows the window and the layout; a fit is decided
  // again whenever it changes.
  new ResizeObserver(applyZoom).observe(treeView);

  // The stylesheet has this many branch colours; a bag with more neighbours
  // reuses them.
  const SIDES = 6;
  const SIDE_CLASSES = Array.from({ length: SIDES }, (_, i) => `side-${i + 1}`);
  // Elements by vertex and by bag, mapped once per drawing: a lookup in the
  // DOM per bag would make a hover quadratic in the size of the tree.
  let vertexElements = new Map();
  const vertexElement = (v) => vertexElements.get(String(v));
  const bagElement = (id) => shown.bagElements.get(String(id));

  function clearHighlight() {
    for (const marked of document.querySelectorAll(".on, .side")) {
      marked.classList.remove("on", "side", ...SIDE_CLASSES);
    }
  }

  // Hovering a bag marks the vertices it holds, and the edges among them, in
  // the graph. Taking the bag out of the tree leaves one branch per
  // neighbour; the bags of each branch, and the vertices they hold beyond
  // the bag, get a colour of their own. No edge of the graph joins two
  // branches, so an edge is coloured only when both ends share a branch.
  function highlightBag(id) {
    clearHighlight();
    bagElement(id).classList.add("on");
    const held = new Set(shown.bags.get(id).map(String));
    for (const v of held) vertexElement(v)?.classList.add("on");
    const sideOf = new Map();
    shown.neighbours.get(id).forEach((branch, i) => {
      const side = SIDE_CLASSES[i % SIDES];
      const seen = new Set([id, branch]);
      for (let queue = [branch], at = 0; at < queue.length; at++) {
        const bag = queue[at];
        bagElement(bag).classList.add("side", side);
        for (const v of shown.bags.get(bag)) {
          if (!held.has(String(v))) sideOf.set(String(v), side);
        }
        for (const next of shown.neighbours.get(bag)) {
          if (seen.has(next)) continue;
          seen.add(next);
          queue.push(next);
        }
      }
    });
    for (const [v, side] of sideOf) vertexElement(v)?.classList.add("side", side);
    for (const edge of graphView.querySelectorAll(".edge")) {
      const { u, v } = edge.dataset;
      if (held.has(u) && held.has(v)) {
        edge.classList.add("on");
      } else if (sideOf.has(u) && sideOf.get(u) === sideOf.get(v)) {
        edge.classList.add("side", sideOf.get(u));
      }
    }
  }

  const holdersOf = (v) => shown.holders.get(Number(v)) ?? [];

  // Marks some bags and the tree edges among them.
  function markBags(ids) {
    const marked = new Set(ids.map(String));
    for (const id of marked) bagElement(id).classList.add("on");
    for (const edge of treeView.querySelectorAll(".tree-edges line")) {
      if (marked.has(edge.dataset.a) && marked.has(edge.dataset.b)) edge.classList.add("on");
    }
  }

  // Hovering a vertex marks the bags that hold it: a decomposition keeps them
  // a connected piece of the tree.
  function highlightVertex(v) {
    clearHighlight();
    vertexElement(v).classList.add("on");
    markBags(holdersOf(v));
  }

  // Hovering an edge marks the bags that hold both its ends: a decomposition
  // gives every edge at least one.
  function highlightEdge(edge) {
    clearHighlight();
    edge.classList.add("on");
    const { u, v } = edge.dataset;
    vertexElement(u).classList.add("on");
    vertexElement(v).classList.add("on");
    const ofV = new Set(holdersOf(v));
    markBags(holdersOf(u).filter((id) => ofV.has(id)));
  }

  treeView.addEventListener("pointerover", (event) => {
    const bag = event.target.closest(".bag");
    if (bag === null) clearHighlight();
    else highlightBag(Number(bag.dataset.bag));
  });
  treeView.addEventListener("pointerleave", clearHighlight);

  graphView.addEventListener("pointerover", (event) => {
    if (shown === null) return;
    const vertex = event.target.closest(".vertex");
    const edge = event.target.closest(".edge");
    if (vertex !== null) highlightVertex(vertex.dataset.vertex);
    else if (edge !== null) highlightEdge(edge);
    else clearHighlight();
  });
  graphView.addEventListener("pointerleave", clearHighlight);

  // A button per example; the one whose text is in the box is marked. (Not
  // with "on", which clearHighlight takes off everything on the page.)
  const examples = element("examples");
  EXAMPLES.forEach(({ name }, i) => {
    const chip = document.createElement("button");
    chip.type = "button";
    chip.textContent = name;
    chip.dataset.example = i;
    examples.append(chip);
  });
  const markExample = (i) => {
    for (const chip of examples.children) {
      chip.classList.toggle("chosen", chip.dataset.example === String(i));
    }
  };

  // Choosing an example runs it, once the solver is there: the point of the
  // buttons is to see what comes out. An example may come from a file next
  // to the page rather than a recipe, so the text may take a moment.
  let loading = 0;
  async function loadExample(i, autoRun = true) {
    markExample(i);
    const ticket = ++loading;
    let text;
    try {
      const example = EXAMPLES[i];
      text = example.file !== undefined ? await fetched(example.file) : example.make();
    } catch (failure) {
      element("status").textContent = `the example did not load: ${failure}`;
      return;
    }
    if (ticket !== loading) return;
    showFile(null);
    element("graph").value = text;
    clearTimeout(pending);
    drawGraph(autoRun);
    if (autoRun) requestRun();
  }
  examples.addEventListener("click", (event) => {
    const chip = event.target.closest("button");
    if (chip !== null) loadExample(Number(chip.dataset.example));
  });

  // Redrawing while someone types would be a layout run per keystroke. Once
  // edited, the text is no longer the example or the file it started from.
  let pending = 0;
  element("graph").addEventListener("input", () => {
    loading += 1;
    markExample(-1);
    showFile(null);
    element("link").hidden = true;
    activeRun = 0;
    runWhenReady = false;
    if (running) {
      stop();
      element("status").textContent = "stopped; loading the solver";
    }
    clearTimeout(pending);
    pending = setTimeout(drawGraph, 300);
  });

  // A file from the picker, or dropped anywhere on the page, goes in as the
  // text and runs like an example. Its name stays beside the label until the
  // text is edited; the address bar cannot carry a file, so there is no link.
  const fileName = element("file-name");
  function showFile(name) {
    fileName.textContent = name === null ? "" : name;
    fileName.hidden = name === null;
  }
  async function loadFile(file) {
    if (file === undefined) return;
    const ticket = ++loading;
    let text;
    try {
      text = await file.text();
    } catch (failure) {
      element("status").textContent = `the file did not load: ${failure}`;
      return;
    }
    if (ticket !== loading) return;
    markExample(-1);
    showFile(file.name);
    element("link").hidden = true;
    element("graph").value = text;
    clearTimeout(pending);
    drawGraph();
    requestRun();
  }
  const fileInput = element("file");
  element("open").addEventListener("click", () => fileInput.click());
  fileInput.addEventListener("change", () => {
    loadFile(fileInput.files[0]);
    // So that choosing the same file again counts as a change.
    fileInput.value = "";
  });

  // The whole page takes a drop. Dragging over child elements fires leave
  // and enter in pairs, so a count tells when the file has left the page.
  let dragging = 0;
  const hasFiles = (event) => event.dataTransfer !== null && Array.from(event.dataTransfer.types).includes("Files");
  document.addEventListener("dragenter", (event) => {
    if (!hasFiles(event)) return;
    event.preventDefault();
    dragging += 1;
    document.body.classList.add("dropping");
  });
  document.addEventListener("dragover", (event) => {
    if (!hasFiles(event)) return;
    event.preventDefault();
    event.dataTransfer.dropEffect = "copy";
  });
  document.addEventListener("dragleave", (event) => {
    if (!hasFiles(event)) return;
    dragging -= 1;
    if (dragging === 0) document.body.classList.remove("dropping");
  });
  document.addEventListener("drop", (event) => {
    if (!hasFiles(event)) return;
    event.preventDefault();
    dragging = 0;
    document.body.classList.remove("dropping");
    loadFile(event.dataTransfer.files[0]);
  });

  // The `.td` text to the clipboard or to a file. Ctrl+A in the output would
  // select the whole page.
  function flash(button, text) {
    const label = button.textContent;
    button.textContent = text;
    setTimeout(() => {
      button.textContent = label;
    }, 1500);
  }
  element("copy").addEventListener("click", (event) => {
    event.preventDefault();
    navigator.clipboard.writeText(result).then(
      () => flash(element("copy"), "Copied"),
      () => flash(element("copy"), "Not copied"),
    );
  });
  element("save").addEventListener("click", (event) => {
    event.preventDefault();
    const link = document.createElement("a");
    link.href = URL.createObjectURL(new Blob([result], { type: "text/plain" }));
    link.download = "decomposition.td";
    link.click();
    setTimeout(() => URL.revokeObjectURL(link.href), 1000);
  });

  // The address carries the choices, so a result can be linked to:
  // ?graph=<example>&order=<construction>&seed=<n>&budget=<ms>. It is read
  // once when the page opens, before the first run, and written at every
  // run. A graph typed in is not in the address, so a run on one clears it
  // and hides the button that copies it.
  const orderKey = (option) => option.textContent.toLowerCase().replace(/\s+/g, "-");
  function readAddress() {
    const params = new URLSearchParams(location.search);
    const order = [...element("order").options].find((option) => orderKey(option) === params.get("order"));
    if (order !== undefined) element("order").value = order.value;
    let error = null;
    for (const id of ["seed", "budget"]) {
      const value = params.get(id);
      if (value === null) continue;
      try {
        element(id).value = String(goatdRuntime.unsigned(value, id));
      } catch (failure) {
        if (error === null) error = failure.message;
      }
    }
    return {
      example: EXAMPLES.findIndex(({ key }) => key === params.get("graph")),
      error,
    };
  }
  function writeAddress() {
    const chosen = examples.querySelector(".chosen");
    element("link").hidden = chosen === null;
    if (chosen === null) {
      history.replaceState(null, "", location.pathname);
      return;
    }
    const params = new URLSearchParams();
    params.set("graph", EXAMPLES[Number(chosen.dataset.example)].key);
    params.set("order", orderKey(element("order").selectedOptions[0]));
    params.set("seed", String(setting("seed")));
    params.set("budget", String(setting("budget")));
    history.replaceState(null, "", `${location.pathname}?${params}`);
  }
  element("link").addEventListener("click", () => {
    navigator.clipboard.writeText(location.href).then(
      () => flash(element("link"), "Copied"),
      () => flash(element("link"), "Not copied"),
    );
  });

  // The solver runs in a worker, so the page stays live during a run, the
  // status can count the seconds, and a run can be stopped: Cancel ends the
  // worker and starts another, which takes a moment to load the module. A
  // run asked for before the worker is ready, or while another runs, starts
  // once the worker is.
  let worker = null;
  let ready = false;
  let running = false;
  let runWhenReady = false;
  let runId = 0;
  let activeRun = 0;
  let statusAfterReady = null;
  let ticking = 0;

  function startSolver(retainedStatus = null) {
    ready = false;
    statusAfterReady = retainedStatus;
    element("run").disabled = true;
    element("status").textContent =
      retainedStatus === null ? "loading the solver" : `${retainedStatus}; loading the solver`;
    const current = new Worker("worker.js" + stamp);
    worker = current;
    current.onmessage = (event) => {
      if (worker !== current) return;
      if (event.data.ready === true) {
        ready = true;
        element("run").disabled = false;
        const status = statusAfterReady ?? "ready";
        statusAfterReady = null;
        element("status").textContent = status;
        if (runWhenReady) {
          runWhenReady = false;
          run();
        }
      } else if (event.data.loadError !== undefined) {
        loadFailed(event.data.loadError);
      } else if (event.data.error !== undefined) {
        // A call that threw may have left the module aborted, and an aborted
        // module fails every call after it, so replace the worker as Cancel
        // does instead of running again in this one.
        runtimeFailed(event.data.error);
      } else {
        if (event.data.id !== activeRun) return;
        activeRun = 0;
        if (element("graph").value !== drawnGraph) {
          settle();
          return;
        }
        finish(event.data.td, event.data.elapsed);
      }
    };
    current.onerror = (event) => {
      if (worker !== current) return;
      if (!ready) loadFailed(event.message);
      else runtimeFailed(event.message);
    };
  }

  function runtimeFailed(message) {
    const detail = message ? `the solver failed: ${message}` : "the solver failed";
    stop(detail);
  }

  function loadFailed(message) {
    activeRun = 0;
    statusAfterReady = null;
    worker.terminate();
    ready = false;
    runWhenReady = false;
    settle();
    element("run").disabled = true;
    console.error("The solver did not load", message);
    element("status").textContent = "the solver did not load; reload the page to retry";
  }

  function requestRun() {
    if (running) {
      stop();
      runWhenReady = true;
    } else if (ready) {
      run();
    } else {
      runWhenReady = true;
    }
  }

  function stop(retainedStatus = null) {
    activeRun = 0;
    runWhenReady = false;
    worker.terminate();
    settle();
    startSolver(retainedStatus);
  }

  function settle() {
    running = false;
    clearInterval(ticking);
    document.body.classList.remove("busy");
    element("cancel").hidden = true;
    element("run").hidden = false;
  }

  const setting = (id) => readUnsignedField(element(id), id, id !== "order");

  function run() {
    let settings;
    try {
      settings = { order: setting("order"), seed: setting("seed"), budget: setting("budget") };
    } catch (failure) {
      element("status").textContent = failure.message;
      return;
    }
    clearTimeout(pending);
    drawGraph();
    writeAddress();
    const id = ++runId;
    activeRun = id;
    running = true;
    const started = performance.now();
    element("status").textContent = "running";
    ticking = setInterval(() => {
      element("status").textContent = `running, ${Math.round((performance.now() - started) / 1000)} s`;
    }, 1000);
    element("run").hidden = true;
    element("cancel").hidden = false;
    document.body.classList.add("busy");
    worker.postMessage({
      id,
      graph: element("graph").value,
      ...settings,
    });
  }

  element("run").addEventListener("click", requestRun);
  element("cancel").addEventListener("click", () => {
    if (!running) return;
    stop();
    element("status").textContent = "stopped; loading the solver";
  });

  function finish(text, elapsed) {
    settle();
    result = text;
    element("output").textContent =
      text.length <= MAX_SHOWN_OUTPUT
        ? text
        : `${text.split("\n", 1)[0]}\n... ${Math.round(text.length / 1048576)} MB of text; Save writes it to a file.`;

    const decomposition = parseTd(text);
    const failed = decomposition.error !== undefined;
    parsedTree = failed ? null : decomposition;
    element("copy").disabled = failed;
    element("save").disabled = failed;
    element("status").textContent = failed ? "failed" : "ready";
    const summary = element("result-summary");
    if (failed) summary.textContent = text.split("\n", 1)[0];
    else summary.innerHTML = summarise(decomposition.header, elapsed);
    summary.classList.toggle("failed", failed);
    element("raw").open = failed;
    if (failed) {
      treeView.innerHTML = note("No decomposition to draw.");
      element("legend").hidden = true;
      shown = null;
    } else {
      drawTree();
    }
  }

  // A browser that brings the text back on reload keeps it; otherwise the
  // page opens on the first example.
  const opening = readAddress();
  startSolver(opening.error);
  if (element("graph").value === "") {
    loadExample(opening.example === -1 ? 0 : opening.example, opening.error === null);
  } else {
    drawGraph(opening.error === null);
  }
}

if (typeof module !== "undefined") {
  module.exports = {
    readUnsignedField,
  };
}
