//! Elimination-order choices.

/// Which elimination order to run after preprocessing.
///
/// The sampling orders carry one weight per graph vertex. Within a set of
/// vertices tied on the order's score, a smaller weight makes a vertex more
/// likely to be drawn and therefore eliminated earlier. Equal weights give
/// uniform sampling.
///
/// A vertex in the tie set is drawn with mass `u32::MAX - weight + 1`, so the
/// odds are linear in the weight: weight 0 is the likeliest, and `u32::MAX` is
/// drawn about once in four billion against it, which excludes a vertex rather
/// than disfavouring it. Weights within a small factor of each other give a
/// mild bias.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Order<'a> {
    /// Preprocess, then repeatedly eliminate a minimum-fill vertex.
    MinFill,
    /// Min-fill with the ties on fill and degree broken by a rank the caller
    /// gives each vertex, the smaller first, in place of the seeded salt: the
    /// order is the same for every seed. A caller whose vertex numbering
    /// carries structure, such as the order a program was written in, keeps
    /// it through the ties.
    MinFillRanked {
        /// Per-vertex ranks, one entry per input graph vertex.
        ranks: &'a [u32],
    },
    /// [`Order::MinFillRanked`] on a graph whose vertices weigh: a fill edge
    /// counts the product of its ends' weights, so that where a vertex is a
    /// variable and its weight the number of values it takes, a vertex's fill
    /// is the entries of the tables its elimination would add. Ties on weighted
    /// fill go by unweighted degree, then by rank. At weight one each it is
    /// [`Order::MinFillRanked`].
    MinFillWeighted {
        /// Per-vertex ranks, one entry per input graph vertex.
        ranks: &'a [u32],
        /// Per-vertex weights, one entry per input graph vertex, each at
        /// least 1 and summing to less than 2^32.
        weights: &'a [u64],
    },
    /// Eliminate in the caller's order: by rank, the smaller first, ties by
    /// vertex number. On a handle without the reductions
    /// ([`Prepared::unreduced`](super::Prepared::unreduced)) every vertex
    /// goes in that order; otherwise the reductions go first.
    Ranked {
        /// Per-vertex ranks, one entry per input graph vertex.
        ranks: &'a [u32],
    },
    /// Preprocess, then minimize added fill edges per removed incident edge.
    RelativeFill,
    /// Preprocess, then repeatedly eliminate a minimum-degree vertex.
    MinDegree,
    /// Preprocess, then recursively bisect the graph and eliminate each
    /// separator after its two sides.
    NestedDissection,
    /// Preprocess, then eliminate along an MCS-M numbering, which fills the
    /// residual to a minimal triangulation.
    MinimalTriangulation,
    /// Preprocess, then eliminate along a maximum cardinality search numbering.
    /// The numbering adds no fill on a chordal residual and is a cheaper
    /// relative of [`Order::MinimalTriangulation`] on any other.
    MaximumCardinality,
    /// Min-fill with weighted sampling from the full minimum-fill tie set.
    MinFillSampled {
        /// Per-vertex weights, one entry per input graph vertex.
        weights: &'a [u32],
    },
    /// Min-degree with weighted sampling from the current minimum-degree bucket.
    /// Lazy degree updates can leave other equally good vertices outside it.
    MinDegreeSampled {
        /// Per-vertex weights, one entry per input graph vertex.
        weights: &'a [u32],
    },
    /// Fill plus `degree_coefficient * degree`, with weighted sampling from
    /// the full minimum-score tie set.
    FillDegreeSampled {
        /// Per-vertex weights, one entry per input graph vertex.
        weights: &'a [u32],
        /// Signed coefficient of the current vertex degree.
        degree_coefficient: i8,
    },
}

impl<'a> Order<'a> {
    /// The sampling weights carried by this order, if any.
    pub(crate) fn tie_weights(self) -> Option<&'a [u32]> {
        match self {
            Order::MinFillSampled { weights }
            | Order::MinDegreeSampled { weights }
            | Order::FillDegreeSampled { weights, .. } => Some(weights),
            Order::MinFill
            | Order::MinFillRanked { .. }
            | Order::MinFillWeighted { .. }
            | Order::Ranked { .. }
            | Order::RelativeFill
            | Order::MinDegree
            | Order::NestedDissection
            | Order::MinimalTriangulation
            | Order::MaximumCardinality => None,
        }
    }

    /// Replace the sampling weights after a graph has been reindexed.
    pub(super) fn with_tie_weights<'b>(self, weights: &'b [u32]) -> Order<'b>
    where
        'a: 'b,
    {
        match self {
            // A ranked order has no weights; its ranks travel as the salt.
            Order::MinFill => Order::MinFill,
            Order::MinFillRanked { ranks } => Order::MinFillRanked { ranks },
            Order::MinFillWeighted { ranks, weights } => Order::MinFillWeighted { ranks, weights },
            Order::Ranked { ranks } => Order::Ranked { ranks },
            Order::RelativeFill => Order::RelativeFill,
            Order::MinDegree => Order::MinDegree,
            Order::NestedDissection => Order::NestedDissection,
            Order::MinimalTriangulation => Order::MinimalTriangulation,
            Order::MaximumCardinality => Order::MaximumCardinality,
            Order::MinFillSampled { .. } => Order::MinFillSampled { weights },
            Order::MinDegreeSampled { .. } => Order::MinDegreeSampled { weights },
            Order::FillDegreeSampled {
                degree_coefficient, ..
            } => Order::FillDegreeSampled {
                weights,
                degree_coefficient,
            },
        }
    }

    /// Whether the order breaks ties with the per-vertex salt; a sampled
    /// order draws its ties from its own stream instead. A ranked order's
    /// salt is the caller's ranks.
    pub(super) fn uses_salt(self) -> bool {
        matches!(
            self,
            Order::MinFill
                | Order::MinFillRanked { .. }
                | Order::MinFillWeighted { .. }
                | Order::Ranked { .. }
                | Order::RelativeFill
                | Order::MinDegree
                | Order::NestedDissection
        )
    }

    /// The caller's tie ranks, for a ranked order.
    pub(super) fn tie_ranks(self) -> Option<&'a [u32]> {
        match self {
            Order::MinFillRanked { ranks }
            | Order::MinFillWeighted { ranks, .. }
            | Order::Ranked { ranks } => Some(ranks),
            _ => None,
        }
    }

    /// The vertex weights a weighted min-fill counts its fill by.
    pub(super) fn vertex_weights(self) -> Option<&'a [u64]> {
        match self {
            Order::MinFillWeighted { weights, .. } => Some(weights),
            _ => None,
        }
    }

    /// Replace the vertex weights after a graph has been reindexed.
    pub(super) fn with_vertex_weights<'b>(self, weights: &'b [u64]) -> Order<'b>
    where
        'a: 'b,
    {
        match self {
            Order::MinFillWeighted { ranks, .. } => Order::MinFillWeighted { ranks, weights },
            other => other,
        }
    }

    /// Whether the vertices a min-fill finds left as one clique go by rank,
    /// as its ties do, rather than in whatever order their stale scores pop.
    pub(super) fn ranks_its_tail(self) -> bool {
        matches!(
            self,
            Order::MinFillRanked { .. } | Order::MinFillWeighted { .. }
        )
    }

    /// Whether repeated runs can reuse the residual's initial fill counts.
    pub(super) fn uses_initial_fill_cache(self) -> bool {
        matches!(
            self,
            Order::MinFillSampled { .. } | Order::FillDegreeSampled { .. }
        )
    }

    /// Whether this order's elimination core promotes a dense sparse residual
    /// to bitset mode before reading adjacency rows.
    pub(super) fn promotes_bitset_at_start(self) -> bool {
        match self {
            Order::MinFill
            | Order::MinFillRanked { .. }
            | Order::MinFillWeighted { .. }
            | Order::RelativeFill
            | Order::MinDegree
            | Order::MinFillSampled { .. }
            | Order::FillDegreeSampled { .. } => true,
            Order::Ranked { .. }
            | Order::NestedDissection
            | Order::MinimalTriangulation
            | Order::MaximumCardinality
            | Order::MinDegreeSampled { .. } => false,
        }
    }
}
