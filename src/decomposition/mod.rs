//! Tree-decomposition data, validation, projection, and refinement.
//!
//! Partition refinement changes a temporary two-way partition. This module
//! instead operates on complete tree decompositions: [`refine_with_flowcutter`]
//! finds separators and rewrites bags, [`minimalize_triangulation`] drops the
//! fill edges the bags do not need, and [`TreeDecomposition::project`]
//! restricts a decomposition to a vertex subset. [`FlowCutterSession`] is that
//! refinement one slice of work at a time, for a caller that holds the clock,
//! and [`decompose_by_merging`] builds a decomposition out of the bags of
//! several others.

mod minimal;
mod model;
mod ops;
mod pmc;
pub mod polishing;
mod refine;

pub(crate) use minimal::{completion_fits, minimalize_at, minimalize_fits};
pub use minimal::{minimalize_triangulation, vertex_rebuild};
pub use model::{TdBag, TreeDecomposition};
pub(crate) use ops::SubsumedBagCompaction;
pub use ops::{Projection, RootedForest};
pub use pmc::decompose_by_merging;
pub(crate) use pmc::{BagPool, Limits as BagPoolLimits, local_merge, merge_loop, recombine};
pub use refine::{
    Config as FlowCutterConfig, Session as FlowCutterSession, refine_with_flowcutter,
};
