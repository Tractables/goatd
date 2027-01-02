//! The hypergraph used at every level of the hierarchy, stored in both
//! directions at once.
//!
//! Coarsening walks vertex -> hyperedges -> pins to find match candidates and
//! refinement walks hyperedge -> pins to update gains, so both incidence
//! directions are materialized rather than derived on demand. Only the finest
//! level has all-ones weights: coarsening sums what it merges.

use crate::Error;

/// A hypergraph with optional hyperedge weights.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hypergraph {
    pub(super) vertex_count: usize,
    /// Fine vertices collapsed into this one. Balance is measured in these
    /// units and cut cost in hyperedge-weight units; the two are not
    /// commensurate, which matters wherever a single quantity has to price both
    /// (see `refine_flow`).
    pub(super) vertex_weights: Vec<u32>,
    /// Default: all 1s when no weights given.
    pub(super) hyperedge_weights: Vec<u32>,
    /// `pins[hyperedge_offsets[e]..hyperedge_offsets[e + 1]]` is hyperedge
    /// `e`'s pin set.
    hyperedge_offsets: Vec<u32>,
    pins: Vec<u32>,
    /// `incident_hyperedges[vertex_hyperedge_offsets[v]..
    /// vertex_hyperedge_offsets[v + 1]]` is vertex `v`'s incidence list.
    vertex_hyperedge_offsets: Vec<u32>,
    incident_hyperedges: Vec<u32>,
}

impl Hypergraph {
    /// Build a hypergraph over vertices `0..num_vertices`.
    ///
    /// `hyperedge_weights`, when present, has one positive entry per
    /// hyperedge. Pins
    /// within each hyperedge must be unique. Singleton hyperedges are dropped;
    /// repeated hyperedges are merged by adding their weights.
    ///
    /// # Errors
    ///
    /// Returns an error for empty, repeated, or out-of-range pins; a zero
    /// weight; a weight count mismatch; or counts and total weight outside the
    /// implementation's integer ranges.
    pub fn new(
        num_vertices: u32,
        hyperedges: &[Vec<u32>],
        hyperedge_weights: Option<&[u32]>,
    ) -> Result<Self, Error> {
        let num_vertices = num_vertices as usize;
        if hyperedges.len() > u32::MAX as usize {
            return Err(Error::InvalidInput(format!(
                "hyperedge count {} does not fit in u32",
                hyperedges.len()
            )));
        }
        let total_pins = hyperedges
            .iter()
            .try_fold(0usize, |total, pins| total.checked_add(pins.len()))
            .ok_or_else(|| Error::InvalidInput("hypergraph pin count overflows usize".into()))?;
        if total_pins > u32::MAX as usize {
            return Err(Error::InvalidInput(format!(
                "hypergraph pin count {total_pins} does not fit in u32"
            )));
        }
        if let Some(hyperedge_weights) = hyperedge_weights
            && hyperedge_weights.len() != hyperedges.len()
        {
            return Err(Error::InvalidInput(format!(
                "hypergraph has {} hyperedges but {} hyperedge weights",
                hyperedges.len(),
                hyperedge_weights.len()
            )));
        }
        let mut raw_pins: Vec<u32> = Vec::with_capacity(total_pins);
        let mut spans: Vec<(u32, u32, u32)> = Vec::with_capacity(hyperedges.len());
        for (hyperedge, pins) in hyperedges.iter().enumerate() {
            let weight = hyperedge_weights.map_or(1, |weights| weights[hyperedge]);
            validate_and_push_hyperedge(
                hyperedge,
                pins,
                weight,
                num_vertices,
                &mut raw_pins,
                &mut spans,
            )?;
        }
        let (hyperedge_offsets, pins, canonical_weights) = merge_flat_hyperedges(&raw_pins, spans)
            .ok_or_else(|| {
                Error::InvalidInput("merged hyperedge weight does not fit in u32".into())
            })?;
        let total_hyperedge_weight: u64 = canonical_weights
            .iter()
            .map(|&weight| u64::from(weight))
            .sum();
        if total_hyperedge_weight > u32::MAX as u64 {
            return Err(Error::InvalidInput(format!(
                "total hyperedge weight {total_hyperedge_weight} does not fit in u32"
            )));
        }

        Ok(Self::from_csr(
            num_vertices,
            hyperedge_offsets,
            pins,
            canonical_weights,
        ))
    }

    /// Number of vertices in the hypergraph.
    pub fn num_vertices(&self) -> u32 {
        self.vertex_count as u32
    }

    /// Number of distinct non-singleton hyperedges after canonicalization.
    pub fn num_hyperedges(&self) -> usize {
        self.hyperedge_offsets.len() - 1
    }

    /// Canonical non-singleton hyperedges and their positive weights.
    ///
    /// Pins within an edge are sorted. Equal input hyperedges appear once with
    /// their weights added.
    pub fn hyperedges(&self) -> impl ExactSizeIterator<Item = (&[u32], u32)> + '_ {
        (0..self.num_hyperedges()).map(|hyperedge| {
            (
                self.hyperedge_pins_unmetered(hyperedge),
                self.hyperedge_weights[hyperedge],
            )
        })
    }

    /// Total pin entries across all hyperedges.
    pub(super) fn num_pins(&self) -> usize {
        self.pins.len()
    }

    /// Build a hypergraph directly from pre-flattened hyperedge CSR arrays.
    /// Each hyperedge's pins must already be deduplicated; see
    /// `from_hyperedges`.
    pub(super) fn from_csr(
        num_vertices: usize,
        hyperedge_offsets: Vec<u32>,
        pins: Vec<u32>,
        hyperedge_weights: Vec<u32>,
    ) -> Self {
        let num_hyperedges = hyperedge_offsets.len() - 1;
        // Count vertex degrees and scatter hyperedge indices directly into flat
        // CSR arrays rather than allocating a `Vec` per vertex.
        let mut vertex_hyperedge_offsets = vec![0u32; num_vertices + 1];
        for &v in &pins {
            vertex_hyperedge_offsets[v as usize + 1] += 1;
        }
        for v in 0..num_vertices {
            vertex_hyperedge_offsets[v + 1] += vertex_hyperedge_offsets[v];
        }
        let mut incident_hyperedges = vec![0u32; pins.len()];
        let mut cursor = vertex_hyperedge_offsets[..num_vertices].to_vec();
        for hei in 0..num_hyperedges {
            let start = hyperedge_offsets[hei] as usize;
            let end = hyperedge_offsets[hei + 1] as usize;
            let hei = hei as u32;
            for &v in &pins[start..end] {
                let slot = &mut cursor[v as usize];
                incident_hyperedges[*slot as usize] = hei;
                *slot += 1;
            }
        }

        Hypergraph {
            vertex_count: num_vertices,
            vertex_weights: vec![1; num_vertices],
            hyperedge_weights,
            hyperedge_offsets,
            pins,
            vertex_hyperedge_offsets,
            incident_hyperedges,
        }
    }

    /// Pins are stored exactly as given: each hyperedge must already be
    /// deduplicated, since `greedy_growing` and the FM passes compare a
    /// running count of pins on one side against the hyperedge's pin count,
    /// and a repeated pin makes a fully-contained hyperedge never reach its own
    /// pin count. `weights` is parallel to `hyperedges`.
    #[cfg(test)]
    pub(super) fn from_hyperedges(
        num_vertices: usize,
        hyperedges: &[Vec<u32>],
        weights: Option<&[u32]>,
    ) -> Self {
        let total_pins: usize = hyperedges.iter().map(Vec::len).sum();
        let mut hyperedge_offsets = Vec::with_capacity(hyperedges.len() + 1);
        let mut pins = Vec::with_capacity(total_pins);
        hyperedge_offsets.push(0);
        for hyperedge in hyperedges {
            pins.extend_from_slice(hyperedge);
            hyperedge_offsets.push(pins.len() as u32);
        }

        let hyperedge_weights = match weights {
            Some(w) => w.to_vec(),
            None => vec![1; hyperedges.len()],
        };

        Self::from_csr(num_vertices, hyperedge_offsets, pins, hyperedge_weights)
    }

    /// One of the two ways into the pin structure, and therefore one of the two
    /// places this family's work is charged.
    ///
    /// Every coarsening, partitioning and refinement loop here reaches its data
    /// through this accessor or through [`Hypergraph::vertex_hyperedges`], so
    /// charging the length of the slice each hands back prices all of them from
    /// one place rather than from a charge in every loop. A caller that takes a
    /// slice only to read its length is charged for pins it never visits, which
    /// is the safe direction for a clock whose job is to stop a build before a
    /// wall does.
    pub(super) fn charged_hyperedge_pins(&self, hei: usize) -> &[u32] {
        let pins = self.hyperedge_pins_unmetered(hei);
        crate::meter::charge(pins.len() as u64);
        pins
    }

    fn hyperedge_pins_unmetered(&self, hei: usize) -> &[u32] {
        let start = self.hyperedge_offsets[hei] as usize;
        let end = self.hyperedge_offsets[hei + 1] as usize;
        &self.pins[start..end]
    }

    /// How many pins hyperedge `hei` has.
    ///
    /// A length is a subtraction on the offset array rather than a walk of the
    /// pins, so unlike [`Hypergraph::charged_hyperedge_pins`] it costs the
    /// meter nothing.
    #[inline]
    pub(super) fn hyperedge_size(&self, hei: usize) -> u32 {
        self.hyperedge_offsets[hei + 1] - self.hyperedge_offsets[hei]
    }

    /// How many pins each hyperedge has on each side of `part`.
    ///
    /// The whole hypergraph gain model is a statement about these two numbers
    /// reaching 0, 1 or 2, so every refiner starts by building them and then
    /// maintains them across its own moves.
    /// The counts go into a buffer the caller keeps: every caller rebuilds them
    /// at least once a pass and runs ten passes a level.
    pub(super) fn fill_pin_counts(&self, part: &[u8], counts: &mut Vec<[u32; 2]>) {
        counts.clear();
        counts.resize(self.num_hyperedges(), [0u32; 2]);
        for (hei, he_counts) in counts.iter_mut().enumerate() {
            for &v in self.charged_hyperedge_pins(hei) {
                he_counts[part[v as usize] as usize] += 1;
            }
        }
    }

    /// The other charged incidence direction.
    pub(super) fn vertex_hyperedges(&self, v: usize) -> &[u32] {
        let start = self.vertex_hyperedge_offsets[v] as usize;
        let end = self.vertex_hyperedge_offsets[v + 1] as usize;
        crate::meter::charge((end - start) as u64);
        &self.incident_hyperedges[start..end]
    }

    /// How many hyperedges vertex `v` is a pin of. Uncharged for the reason
    /// [`Hypergraph::hyperedge_size`] gives.
    #[inline]
    pub(super) fn vertex_degree(&self, v: usize) -> u32 {
        self.vertex_hyperedge_offsets[v + 1] - self.vertex_hyperedge_offsets[v]
    }
}

/// Sort `(start, end, weight)` spans into `raw_pins` by pin slice and merge
/// identical pin sets into flat `(hyperedge_offsets, pins, weights)` CSR
/// arrays, returning `None` if a merged weight overflows `u32`.
pub(super) fn merge_flat_hyperedges(
    raw_pins: &[u32],
    mut spans: Vec<(u32, u32, u32)>,
) -> Option<(Vec<u32>, Vec<u32>, Vec<u32>)> {
    spans.sort_unstable_by(|left, right| {
        raw_pins[left.0 as usize..left.1 as usize]
            .cmp(&raw_pins[right.0 as usize..right.1 as usize])
    });
    let mut hyperedge_offsets = Vec::with_capacity(spans.len() + 1);
    let mut pins = Vec::with_capacity(raw_pins.len());
    let mut canonical_weights: Vec<u32> = Vec::with_capacity(spans.len());
    hyperedge_offsets.push(0u32);
    let mut prev_start = 0usize;
    let mut prev_end = 0usize;
    for (start, end, weight) in spans {
        let slice = &raw_pins[start as usize..end as usize];
        if !canonical_weights.is_empty() && &pins[prev_start..prev_end] == slice {
            let combined = canonical_weights
                .last_mut()
                .expect("a repeated hyperedge has a previous weight");
            *combined = combined.checked_add(weight)?;
        } else {
            prev_start = pins.len();
            pins.extend_from_slice(slice);
            prev_end = pins.len();
            hyperedge_offsets.push(prev_end as u32);
            canonical_weights.push(weight);
        }
    }
    Some((hyperedge_offsets, pins, canonical_weights))
}

fn validate_and_push_hyperedge(
    hyperedge: usize,
    pins: &[u32],
    weight: u32,
    num_vertices: usize,
    raw_pins: &mut Vec<u32>,
    spans: &mut Vec<(u32, u32, u32)>,
) -> Result<(), Error> {
    if pins.is_empty() {
        return Err(Error::InvalidInput(format!(
            "hyperedge {hyperedge} has no pins"
        )));
    }
    if weight == 0 {
        return Err(Error::InvalidInput(format!(
            "hyperedge {hyperedge} has weight 0; weights must be positive"
        )));
    }
    let start = raw_pins.len();
    raw_pins.extend_from_slice(pins);
    let slice = &mut raw_pins[start..];
    slice.sort_unstable();
    if let Some(&vertex) = slice
        .iter()
        .find(|&&vertex| vertex as usize >= num_vertices)
    {
        return Err(Error::InvalidInput(format!(
            "hyperedge {hyperedge} contains vertex {vertex}, outside 0..{num_vertices}"
        )));
    }
    if let Some(vertex) = slice
        .windows(2)
        .find(|pair| pair[0] == pair[1])
        .map(|pair| pair[0])
    {
        return Err(Error::InvalidInput(format!(
            "hyperedge {hyperedge} contains vertex {vertex} more than once"
        )));
    }
    if raw_pins.len() - start < 2 {
        raw_pins.truncate(start);
        return Ok(());
    }
    spans.push((start as u32, raw_pins.len() as u32, weight));
    Ok(())
}
