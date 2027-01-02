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
    /// Collect `v`'s live neighbours, eliminate it, and return them.
    pub(super) fn eliminate(&mut self, v: u32) -> Vec<u32> {
        let neighbours = self.live_neighbours(v);
        self.eliminate_with_nbrs(v, &neighbours);
        neighbours
    }
}
