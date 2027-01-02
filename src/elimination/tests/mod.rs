mod end_to_end;
mod engine;
mod execution;
mod graph;
mod minimal_triangulation;
mod nested_dissection;
mod preprocess;
mod trace;
mod vertex_cover_separator;

impl crate::elimination::graph::EliminationGraph {
    /// Return a copy of `v`'s live neighbour list. In bitset mode this reads
    /// set bits directly and is correct even though `adj` itself goes stale.
    pub(super) fn live_neighbours(&self, v: u32) -> Vec<u32> {
        let mut neighbours = Vec::new();
        self.collect_live_nbrs_into(v, &mut neighbours);
        neighbours
    }

    /// Collect `v`'s live neighbours, eliminate it, and return them.
    pub(super) fn eliminate(&mut self, v: u32) -> Vec<u32> {
        let neighbours = self.live_neighbours(v);
        self.eliminate_with_nbrs(v, &neighbours);
        neighbours
    }
}
