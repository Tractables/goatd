"""Tests for the goatd extension module, run against an installed wheel."""

import math
from concurrent.futures import ThreadPoolExecutor

import pytest

import goatd

ORDERS = ["minfill", "mindegree", "nested-dissection", "flowcutter", "portfolio"]

# The 4-cycle with one chord: treewidth 2.
CHORDED_CYCLE = (4, [(0, 1), (1, 2), (2, 3), (3, 0), (0, 2)])


def grid(side):
    """The side x side grid graph, whose treewidth is `side`."""

    def vertex(row, column):
        return row * side + column

    edges = []
    for row in range(side):
        for column in range(side):
            if column + 1 < side:
                edges.append((vertex(row, column), vertex(row, column + 1)))
            if row + 1 < side:
                edges.append((vertex(row, column), vertex(row + 1, column)))
    return side * side, edges


def check(td, graph):
    """Check the tree-decomposition contract without asking goatd about it."""
    bags = td.bags
    tree_edges = td.edges
    num_vertices = graph.num_vertices
    assert td.num_vertices == num_vertices

    neighbours = {bag: set() for bag in range(len(bags))}
    for left, right in tree_edges:
        assert left < right < len(bags)
        neighbours[left].add(right)
        neighbours[right].add(left)

    # The bag graph is a forest: every component spans one more bag than it
    # has edges.
    components = 0
    seen = set()
    for start in range(len(bags)):
        if start in seen:
            continue
        components += 1
        stack = [start]
        seen.add(start)
        while stack:
            bag = stack.pop()
            for neighbour in neighbours[bag] - seen:
                seen.add(neighbour)
                stack.append(neighbour)
    assert len(tree_edges) == len(bags) - components

    # Every vertex is in a bag, and the bags holding it are connected.
    holders = {vertex: set() for vertex in range(num_vertices)}
    for position, bag in enumerate(bags):
        assert len(set(bag)) == len(bag)
        for vertex in bag:
            assert 0 <= vertex < num_vertices
            holders[vertex].add(position)
    for vertex, held in holders.items():
        assert held, f"vertex {vertex} is in no bag"
        stack = [next(iter(held))]
        reached = set(stack)
        while stack:
            bag = stack.pop()
            for neighbour in (neighbours[bag] & held) - reached:
                reached.add(neighbour)
                stack.append(neighbour)
        assert reached == held, f"the bags holding vertex {vertex} are not connected"

    # Every edge is inside a bag.
    for left, right in graph.edges:
        assert holders[left] & holders[right], f"edge ({left}, {right}) is in no bag"

    largest = max((len(bag) for bag in bags), default=0)
    assert td.treewidth == max(largest - 1, 0)
    assert td.total_bag_size == sum(len(bag) for bag in bags)

    if bags:
        direct = math.log2(sum(2 ** len(bag) for bag in bags))
        assert td.bag_mass == pytest.approx(direct, abs=1e-6)
    else:
        assert td.bag_mass == 0.0
    shared = max(
        (len(set(bags[left]) & set(bags[right])) for left, right in td.edges),
        default=0,
    )
    assert td.max_separator == shared


def test_module_surface():
    assert isinstance(goatd.__version__, str)
    assert issubclass(goatd.Error, Exception)
    assert set(goatd.__all__) == {
        "Error",
        "Graph",
        "TreeDecomposition",
        "__version__",
        "decompose",
        "refine_with_flowcutter",
    }


@pytest.mark.parametrize("order", ORDERS)
def test_chorded_cycle_has_width_two(order):
    graph = goatd.Graph(*CHORDED_CYCLE)
    td = goatd.decompose(graph, order=order, budget_ms=200)
    check(td, graph)
    td.validate(graph)
    assert td.treewidth == 2


@pytest.mark.parametrize("order", ORDERS)
def test_grid(order):
    graph = goatd.Graph(*grid(6))
    td = goatd.decompose(graph, order=order, budget_ms=2000)
    check(td, graph)
    # The 6x6 grid has treewidth 6, so no decomposition of it is narrower.
    assert 6 <= td.treewidth <= 12


def test_empty_graph():
    graph = goatd.Graph(0, [])
    td = goatd.decompose(graph)
    check(td, graph)
    assert td.treewidth == 0


def test_refinement():
    graph = goatd.Graph(*grid(6))
    td = goatd.decompose(graph, order="minfill", budget_ms=2000, refine=True)
    check(td, graph)
    again = goatd.refine_with_flowcutter(td, graph, budget_ms=500)
    check(again, graph)
    # A portfolio without a budget, or with a hard window under 50 ms
    # (`budget_ms < 25`), runs no FlowCutter candidate of its own, so refine
    # is still allowed.
    small = goatd.Graph(*CHORDED_CYCLE)
    check(goatd.decompose(small, order="portfolio", refine=True), small)
    check(goatd.decompose(small, order="portfolio", budget_ms=10, refine=True), small)
    check(goatd.decompose(small, order="portfolio", budget_ms=24, refine=True), small)
    with pytest.raises(ValueError, match="refine"):
        goatd.decompose(small, order="portfolio", budget_ms=25, refine=True)
    with pytest.raises(ValueError, match="budget_ms"):
        goatd.refine_with_flowcutter(td, graph, budget_ms=0)


def test_refine_with_flowcutter_rejects_mismatched_graph():
    chorded = goatd.Graph(*CHORDED_CYCLE)
    td = goatd.TreeDecomposition(chorded, [[0, 1, 2], [0, 2, 3]], [(0, 1)])
    k4 = goatd.Graph(4, CHORDED_CYCLE[1] + [(1, 3)])
    with pytest.raises(goatd.Error):
        goatd.refine_with_flowcutter(td, k4, budget_ms=200)

    k3 = goatd.Graph(3, [(0, 1), (1, 2), (0, 2)])
    with pytest.raises(goatd.Error):
        goatd.refine_with_flowcutter(td, k3, budget_ms=200)


def test_graph_canonicalizes_self_loops_orientation_and_duplicates():
    graph = goatd.Graph(4, [(2, 1), (1, 1), (1, 2), (3, 0), (0, 3), (0, 0)])
    assert graph.num_vertices == 4
    assert graph.edges == [(0, 3), (1, 2)]


def test_repr():
    graph = goatd.Graph(*CHORDED_CYCLE)
    assert repr(graph) == "<goatd.Graph: 4 vertices, 5 edges>"
    td = goatd.TreeDecomposition(graph, [[0, 1, 2], [0, 2, 3]], [(0, 1)])
    assert repr(td) == "<goatd.TreeDecomposition: 2 bags, width 2>"


def test_weighted_ties():
    num_vertices, edges = grid(5)
    graph = goatd.Graph(num_vertices, edges)
    td = goatd.decompose(
        graph,
        order="minfill",
        ties="sample",
        weights=list(range(1, num_vertices + 1)),
        seed=7,
    )
    check(td, graph)


@pytest.mark.parametrize("order", ["minfill", "mindegree"])
def test_uniform_sampled_ties(order):
    graph = goatd.Graph(*grid(5))
    td = goatd.decompose(graph, order=order, ties="sample", seed=7)
    check(td, graph)


@pytest.mark.parametrize("order", ["minfill", "mindegree"])
def test_wrong_length_weights_raises_goatd_error(order):
    graph = goatd.Graph(*CHORDED_CYCLE)
    with pytest.raises(goatd.Error):
        goatd.decompose(graph, order=order, ties="sample", weights=[1, 2])


def test_step_budget_repeats():
    graph = goatd.Graph(*grid(6))
    first = goatd.decompose(graph, order="flowcutter", steps=20_000)
    second = goatd.decompose(graph, order="flowcutter", steps=20_000)
    check(first, graph)
    assert first.to_td() == second.to_td()


def test_pace_round_trip():
    graph = goatd.Graph(*grid(4))
    reread = goatd.Graph.from_gr(graph.to_gr())
    assert reread.num_vertices == graph.num_vertices
    assert reread.edges == graph.edges

    td = goatd.decompose(graph, order="portfolio", budget_ms=500)
    assert td.to_td().startswith("s td ")
    parsed = goatd.TreeDecomposition.from_td(td.to_td())
    parsed.validate(graph)
    assert parsed.treewidth == td.treewidth


def test_decomposition_from_parts():
    graph = goatd.Graph(*CHORDED_CYCLE)
    td = goatd.TreeDecomposition(graph, [[0, 1, 2], [0, 2, 3]], [(0, 1)])
    check(td, graph)
    assert td.treewidth == 2
    with pytest.raises(goatd.Error):
        goatd.TreeDecomposition(graph, [[0, 1, 2], [0, 2]], [(0, 1)])


def test_library_errors_raise_goatd_error():
    with pytest.raises(goatd.Error):
        goatd.Graph(2, [(0, 5)])
    with pytest.raises(goatd.Error):
        goatd.Graph.from_gr("p tw 2 1\n1 9\n")
    with pytest.raises(goatd.Error):
        goatd.TreeDecomposition.from_td("not a decomposition")


def test_validate_rejects_invalid_decomposition():
    chorded = goatd.Graph(*CHORDED_CYCLE)
    td = goatd.TreeDecomposition(chorded, [[0, 1, 2], [0, 2, 3]], [(0, 1)])
    # Edge (1, 3) is missing from both bags.
    k4 = goatd.Graph(4, CHORDED_CYCLE[1] + [(1, 3)])
    with pytest.raises(goatd.Error):
        td.validate(k4)

    # A valid 2-vertex decomposition fails validation against a 3-vertex graph.
    two_vertex_td = goatd.TreeDecomposition.from_td("s td 1 2 2\nb 1 1 2\n")
    k3 = goatd.Graph(3, [(0, 1), (1, 2), (0, 2)])
    with pytest.raises(goatd.Error):
        two_vertex_td.validate(k3)

    # Graph-independent violations (like a disconnected vertex) are rejected
    # when parsing `.td` text.
    with pytest.raises(goatd.Error):
        goatd.TreeDecomposition.from_td(
            "s td 3 2 3\nb 1 1 2\nb 2 2 3\nb 3 1 3\n1 2\n2 3\n"
        )


@pytest.mark.parametrize(
    ("arguments", "expected"),
    [
        ({"order": "flowcutter", "seed": 1}, ("seed", "flowcutter")),
        ({"order": "portfolio", "ties": "sample"}, ("ties", "portfolio")),
        ({"order": "minfill", "steps": 10}, ("steps", "minfill")),
        ({"order": "minfill", "weights": [1, 1, 1, 1]}, ("weights", "sample")),
        ({"order": "flowcutter", "steps": 10, "budget_ms": 10}, ("steps", "budget_ms")),
        ({"order": "flowcutter", "steps": 0}, ("steps",)),
        ({"order": "minfill", "ties": "salt"}, ("ties", "sample")),
        ({"order": "chordal"}, ("order", "minfill")),
        ({"budget_ms": 0}, ("budget_ms",)),
        (
            {"order": "portfolio", "budget_ms": 100, "refine": True},
            ("refine", "portfolio"),
        ),
    ],
)
def test_arguments_the_order_cannot_act_on(arguments, expected):
    graph = goatd.Graph(*CHORDED_CYCLE)
    with pytest.raises(ValueError) as raised:
        goatd.decompose(graph, **arguments)
    message = str(raised.value)
    for word in expected:
        assert word in message


def test_threads_decompose_concurrently():
    graph = goatd.Graph(*grid(8))
    with ThreadPoolExecutor(max_workers=4) as pool:
        results = [
            pool.submit(goatd.decompose, graph, order="minfill", seed=seed)
            for seed in range(8)
        ]
        decompositions = [result.result() for result in results]
    for td in decompositions:
        check(td, graph)
        assert td.treewidth >= 8


def test_threads_flowcutter_portfolio_and_io_concurrently():
    num_vertices, edges = grid(6)
    graph = goatd.Graph(num_vertices, edges)
    gr_text = graph.to_gr()

    def run_flowcutter():
        g = goatd.Graph.from_gr(gr_text)
        td = goatd.decompose(g, order="flowcutter", steps=5_000)
        td_text = td.to_td()
        reread = goatd.TreeDecomposition.from_td(td_text)
        reread.validate(g)
        return td, td_text

    def run_portfolio(seed):
        g = goatd.Graph(num_vertices, edges)
        td = goatd.decompose(g, order="portfolio", seed=seed, budget_ms=100)
        rebuilt = goatd.TreeDecomposition(g, td.bags, td.edges)
        rebuilt.validate(g)
        return rebuilt

    with ThreadPoolExecutor(max_workers=4) as pool:
        fc_futures = [pool.submit(run_flowcutter) for _ in range(4)]
        pf_futures = [pool.submit(run_portfolio, seed) for seed in range(4)]
        fc_results = [future.result() for future in fc_futures]
        pf_results = [future.result() for future in pf_futures]

    td_texts = [text for _, text in fc_results]
    for td, _ in fc_results:
        check(td, graph)
        assert td.treewidth >= 6
    assert len(set(td_texts)) == 1

    for td in pf_results:
        check(td, graph)
        assert td.treewidth >= 6


def test_stub_matches_runtime_surface():
    import ast
    import inspect
    from pathlib import Path

    def stub_parameters(func, *, drop_self=False):
        args = func.args
        assert args.vararg is None and args.kwarg is None
        positional = list(args.posonlyargs) + list(args.args)
        kinds = (
            [inspect.Parameter.POSITIONAL_ONLY] * len(args.posonlyargs)
            + [inspect.Parameter.POSITIONAL_OR_KEYWORD] * len(args.args)
        )
        no_default = len(positional) - len(args.defaults)
        defaults = [inspect.Parameter.empty] * no_default + [
            ast.literal_eval(node) for node in args.defaults
        ]
        params = [
            (arg.arg, kind, default, type(default))
            for arg, kind, default in zip(positional, kinds, defaults, strict=True)
        ]
        if drop_self:
            assert params and params[0][0] == "self"
            assert params[0][2] is inspect.Parameter.empty
            params = params[1:]
        for arg, default in zip(args.kwonlyargs, args.kw_defaults, strict=True):
            value = inspect.Parameter.empty if default is None else ast.literal_eval(default)
            params.append((arg.arg, inspect.Parameter.KEYWORD_ONLY, value, type(value)))
        return params

    def runtime_parameters(obj, *, drop_self=False):
        params = list(inspect.signature(obj).parameters.values())
        if drop_self:
            assert params and params[0].name == "self"
            assert params[0].default is inspect.Parameter.empty
            params = params[1:]
        return [(p.name, p.kind, p.default, type(p.default)) for p in params]

    def decorator_names(func):
        return {
            dec.id if isinstance(dec, ast.Name) else ast.unparse(dec)
            for dec in func.decorator_list
        }

    stub = ast.parse((Path(__file__).parents[1] / "goatd.pyi").read_text())

    top_level = set()
    functions = {}
    classes = {}
    for node in stub.body:
        if isinstance(node, ast.FunctionDef):
            top_level.add(node.name)
            functions[node.name] = node
        elif isinstance(node, ast.ClassDef):
            top_level.add(node.name)
            classes[node.name] = node
        elif isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Name):
            top_level.add(node.target.id)

    assert top_level == set(goatd.__all__)
    assert set(functions) == {"decompose", "refine_with_flowcutter"}
    assert set(classes) == {"Error", "Graph", "TreeDecomposition"}

    for name, func in functions.items():
        assert stub_parameters(func) == runtime_parameters(getattr(goatd, name))

    for class_name in ("Graph", "TreeDecomposition"):
        cls = getattr(goatd, class_name)
        class_def = classes[class_name]
        public_members = set()
        for item in class_def.body:
            if not isinstance(item, ast.FunctionDef):
                continue
            decorators = decorator_names(item)
            if item.name == "__init__":
                assert stub_parameters(item, drop_self=True) == runtime_parameters(cls)
            elif "property" in decorators:
                public_members.add(item.name)
                assert hasattr(cls, item.name)
                assert not callable(getattr(cls, item.name))
            elif "staticmethod" in decorators:
                public_members.add(item.name)
                assert stub_parameters(item) == runtime_parameters(getattr(cls, item.name))
            else:
                public_members.add(item.name)
                assert stub_parameters(item, drop_self=True) == runtime_parameters(
                    getattr(cls, item.name), drop_self=True
                )
        runtime_members = {name for name in dir(cls) if not name.startswith("_")}
        assert public_members == runtime_members
