// C FFI wrapper for meelgroup/treedecomp (in-process FlowCutter).
#include <algorithm>
#include <chrono>
#include <cstddef>  // goatd: size_t — not guaranteed transitively on all stdlibs
#include <cstdint>  // goatd: int64_t
#include <memory>
#include <numeric>
#include <ratio>
#include <utility>
#include <vector>
#include "ffi.h"
#include "TreeDecomposition.hpp"
#include "IFlowCutter.hpp"

struct TdResult {
    TWD::TreeDecomposition td;
    // Cache adjacency as vectors since TWD::Graph stores adj_list as protected
    std::vector<std::vector<int>> adj;
};

// Pairs oriented u < v and strictly increasing, which is what the Rust side
// passes; such a list cannot repeat an edge.
static bool is_canonical(int num_edges, const int* edges) {
    for (int i = 0; i < num_edges; i++) {
        const int u = edges[2 * i];
        const int v = edges[2 * i + 1];
        if (u >= v) return false;
        if (i > 0) {
            const int pu = edges[2 * i - 2];
            const int pv = edges[2 * i - 1];
            if (pu > u || (pu == u && pv >= v)) return false;
        }
    }
    return true;
}

// TWD::Graph::addEdge appends unchecked, so a repeated edge, in either
// orientation, is dropped here. Each unordered pair is added at its first
// occurrence, so the adjacency lists, and the search, follow the input order.
static void add_edges(TWD::Graph& graph, int num_edges, const int* edges) {
    if (is_canonical(num_edges, edges)) {
        for (int i = 0; i < num_edges; i++) {
            graph.addEdge(edges[2 * i], edges[2 * i + 1]);
        }
        return;
    }
    auto key = [edges](int i) {
        return std::minmax(edges[2 * i], edges[2 * i + 1]);
    };
    std::vector<int> by_pair(num_edges);
    std::iota(by_pair.begin(), by_pair.end(), 0);
    std::stable_sort(by_pair.begin(), by_pair.end(),
                     [&](int a, int b) { return key(a) < key(b); });
    std::vector<bool> first(num_edges, false);
    for (int k = 0; k < num_edges; k++) {
        first[by_pair[k]] = k == 0 || key(by_pair[k]) != key(by_pair[k - 1]);
    }
    for (int i = 0; i < num_edges; i++) {
        if (first[i]) graph.addEdge(edges[2 * i], edges[2 * i + 1]);
    }
}

// The edges importGraph will write, which is what the arc arrays have to hold.
// add_edges drops a repeated edge and importGraph skips a self-loop, so the
// caller's count is an upper bound; sizing from it would leave the tail of the
// arc arrays uninitialized for input that repeats an edge.
static int imported_edge_count(const TWD::Graph& g) {
    int count = 0;
    for (int i = 0; i < g.numNodes(); i++) {
        for (int j : g.Neighbors(i)) {
            if (i < j) count++;
        }
    }
    return count;
}

// Build the graph the backend imports from, and release it again: importGraph
// copies it into its own arc arrays and keeps no reference to it.
static std::unique_ptr<TWD::IFlowCutter> import_graph(int num_nodes, int num_edges,
                                                      const int* edges) {
    TWD::Graph g(num_nodes);
    add_edges(g, num_edges, edges);
    auto fc = std::make_unique<TWD::IFlowCutter>(num_nodes, imported_edge_count(g),
                                                 /*verb=*/0);
    fc->importGraph(g);
    return fc;
}

// Clamp a positive millisecond offset so `start + milliseconds(ms)` in the
// backend cannot overflow `steady_clock::duration` (signed 64-bit nanoseconds
// on common standard libraries, ~292 years) or `steady_clock::time_point::max()`.
// Halving the remaining headroom leaves over a century while absorbing any clock
// advance between here and `start` inside `constructTD_timed_patience`.
static int64_t clamp_deadline_ms(std::chrono::steady_clock::time_point now,
                                 int64_t ms) {
    if (ms <= 0) return 0;
    using clock = std::chrono::steady_clock;
    using ms_t = std::chrono::milliseconds;
    const auto headroom =
        clock::time_point::max() - std::max(now, clock::time_point{});
    int64_t max_ms;
    if constexpr (std::ratio_less_equal_v<clock::period, std::milli>) {
        max_ms = std::chrono::duration_cast<ms_t>(headroom).count();
    } else {
        const auto max_in_clock =
            std::chrono::duration_cast<clock::duration>(ms_t::max());
        max_ms = headroom >= max_in_clock
            ? ms_t::max().count()
            : std::chrono::duration_cast<ms_t>(headroom).count();
    }
    const int64_t safe_ms = std::max<int64_t>(1, max_ms / 2);
    return std::min(ms, safe_ms);
}

// The caller's wall cutoff counts from its call, and importing the graph has
// already spent part of it; the search counts from its own start. A cutoff that
// the import used up stays armed at one millisecond, since zero would mean none.
static int64_t wall_stop_after_import(std::chrono::steady_clock::time_point called,
                                      std::chrono::steady_clock::time_point now,
                                      int64_t wall_stop_ms) {
    if (wall_stop_ms <= 0) return 0;
    const int64_t spent = std::max<int64_t>(
        0,
        std::chrono::duration_cast<std::chrono::milliseconds>(now - called).count());
    return clamp_deadline_ms(now, std::max<int64_t>(1, wall_stop_ms - spent));
}

static TdResult* store_result(TWD::TreeDecomposition td) {
    auto result = std::make_unique<TdResult>();
    result->td = std::move(td);
    const int num_bags = result->td.numNodes();
    result->adj.resize(num_bags);
    for (int bag = 0; bag < num_bags; bag++) {
        result->adj[bag] = result->td.Neighbors(bag);
    }
    return result.release();
}

extern "C" {

TdResult* td_compute(int num_nodes, int num_edges,
                     const int* edges, int64_t steps, int iters,
                     int64_t* iters_done, int64_t* greedy_touches,
                     int64_t unit_budget, int64_t units_per_iter,
                     int64_t wall_stop_ms) {
    const auto called = std::chrono::steady_clock::now();
    try {
        auto fc = import_graph(num_nodes, num_edges, edges);
        const auto now = std::chrono::steady_clock::now();
        return store_result(fc->constructTD(steps, iters, iters_done,
                                            greedy_touches, unit_budget,
                                            units_per_iter,
                                            wall_stop_after_import(called, now, wall_stop_ms)));
    } catch (...) {
        return nullptr;
    }
}

TdResult* td_compute_timed_patience(int num_nodes, int num_edges,
                                    const int* edges, int64_t steps, int iters,
                                    int64_t timeout_ms, int64_t patience_ms,
                                    int64_t patience_unit_budget,
                                    int tight_gates, int64_t* iters_done,
                                    int64_t* greedy_touches,
                                    int64_t unit_budget, int64_t units_per_iter,
                                    int64_t wall_stop_ms) {
    const auto called = std::chrono::steady_clock::now();
    try {
        auto fc = import_graph(num_nodes, num_edges, edges);
        const auto now = std::chrono::steady_clock::now();
        return store_result(fc->constructTD_timed_patience(
            steps, iters, clamp_deadline_ms(now, timeout_ms), patience_ms,
            patience_unit_budget, tight_gates != 0,
            iters_done, greedy_touches, unit_budget, units_per_iter,
            wall_stop_after_import(called, now, wall_stop_ms)));
    } catch (...) {
        return nullptr;
    }
}

int td_num_bags(const TdResult* td) {
    return td->td.numNodes();
}

int td_bag_size(const TdResult* td, int bag_idx) {
    // Bags() is non-const in TWD, but we stored the result — cast away const
    auto& bags = const_cast<TWD::TreeDecomposition&>(td->td).Bags();
    return static_cast<int>(bags[bag_idx].size());
}

void td_bag_vertices(const TdResult* td, int bag_idx, int* out) {
    auto& bags = const_cast<TWD::TreeDecomposition&>(td->td).Bags();
    const auto& bag = bags[bag_idx];
    for (size_t i = 0; i < bag.size(); i++) {
        out[i] = bag[i];
    }
}

int td_bag_num_neighbors(const TdResult* td, int bag_idx) {
    return static_cast<int>(td->adj[bag_idx].size());
}

void td_bag_neighbors(const TdResult* td, int bag_idx, int* out) {
    const auto& nb = td->adj[bag_idx];
    for (size_t i = 0; i < nb.size(); i++) {
        out[i] = nb[i];
    }
}

void td_free(TdResult* td) {
    delete td;
}

void td_set_stop_flag(const unsigned char* flag) {
    TWD::g_external_stop = flag;
}

} // extern "C"
