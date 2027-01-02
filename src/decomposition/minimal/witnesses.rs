//! Failed common-neighbourhood clique witnesses shared across vertex rebuilds.

use super::RowView;

/// What a sweep knows about an edge before testing it.
pub(super) enum Known {
    Nothing,
    /// A pair that failed an earlier test of the edge, worth looking at first.
    Hint((usize, usize)),
    /// The test fails, and its common neighbourhood has this many members:
    /// nothing that could have changed the answer has changed.
    Fails(u64),
}

/// Where a sweep keeps what its failed clique tests found, so that later
/// tests of the same edge can start from it.
pub(super) trait Witnesses {
    /// The sweep is about to test the edges out of `vertex`, in ascending
    /// order of the other endpoint.
    fn start_row(&mut self, vertex: usize);
    /// What is known about the edge `vertex`–`other`. `untouched` says that
    /// no removal of this sweep has touched either endpoint, so its
    /// neighbourhoods are as they were when the sweep began.
    fn lookup(&mut self, vertex: usize, other: usize, untouched: bool) -> Known;
    /// The edge last looked up failed on `pair`, with `size` common
    /// neighbours; neither endpoint nor either of the pair has been touched
    /// by a removal of this sweep.
    fn record(&mut self, size: u64, pair: (usize, usize));
}

/// The plain pass keeps nothing: it tests each edge once per sweep.
pub(super) struct NoWitnesses;

impl Witnesses for NoWitnesses {
    fn start_row(&mut self, _vertex: usize) {}
    fn lookup(&mut self, _vertex: usize, _other: usize, _untouched: bool) -> Known {
        Known::Nothing
    }
    fn record(&mut self, _size: u64, _pair: (usize, usize)) {}
}

pub(super) const NO_PAIR: (u32, u32) = (u32::MAX, u32::MAX);

/// One failed clique test per fill edge of a round's completion, in the
/// graph's own ids, shared by the rebuilds of the round.
///
/// Each rebuild sweeps that completion less one vertex. While a sweep has
/// removed nothing at either endpoint of a fill edge, the edge's common
/// neighbourhood is the round's less the dropped vertex, and a pair of its
/// members that the round's completion does not join is still not joined:
/// the test fails, on that pair, with one member fewer when the dropped
/// vertex was one. So one full test of the edge, in whichever rebuild comes
/// first, answers it for every later rebuild of the round that drops
/// neither vertex of the pair, and the sweep is charged as if it had read
/// the rows.
#[derive(Default)]
pub(super) struct FillWitnesses {
    /// Row starts into the three lists, one per vertex and a sentinel.
    pub(super) starts: Vec<usize>,
    /// The higher endpoint of each fill edge, by lower endpoint, ascending.
    pub(super) others: Vec<u32>,
    /// Members of the edge's common neighbourhood in the round's completion,
    /// `u32::MAX` until a test has counted them.
    pub(super) sizes: Vec<u32>,
    pub(super) pairs: Vec<(u32, u32)>,
}

impl FillWitnesses {
    pub(super) fn finish(&mut self) {
        self.starts.push(self.others.len());
        self.sizes.clear();
        self.sizes.resize(self.others.len(), u32::MAX);
        self.pairs.clear();
        self.pairs.resize(self.others.len(), NO_PAIR);
    }
}

/// [`FillWitnesses`] read from a sweep over `completion` less `vertex`,
/// whose ids above it sit one lower.
pub(super) struct RebuildWitnesses<'a, R> {
    store: &'a mut FillWitnesses,
    /// The dropped vertex's row of the round's completion.
    dropped: R,
    vertex: usize,
    /// The row being swept, in the graph's ids, and the cursor over its
    /// entries.
    left: usize,
    cursor: usize,
    end: usize,
    /// The store entry of the edge last looked up, when it has one.
    slot: Option<usize>,
}

impl<'a, R> RebuildWitnesses<'a, R> {
    pub(super) fn new(store: &'a mut FillWitnesses, dropped: R, vertex: usize) -> Self {
        Self {
            store,
            dropped,
            vertex,
            left: 0,
            cursor: 0,
            end: 0,
            slot: None,
        }
    }
}

impl<R: RowView> RebuildWitnesses<'_, R> {
    fn raise(&self, v: usize) -> usize {
        v + usize::from(v >= self.vertex)
    }

    /// Whether the dropped vertex is a common neighbour of `left` and
    /// `right` in the round's completion, in the graph's ids.
    fn drops_member(&self, left: usize, right: usize) -> u64 {
        u64::from(self.dropped.has(left) && self.dropped.has(right))
    }
}

impl<R: RowView> Witnesses for RebuildWitnesses<'_, R> {
    fn start_row(&mut self, vertex: usize) {
        self.left = self.raise(vertex);
        self.cursor = self.store.starts[self.left];
        self.end = self.store.starts[self.left + 1];
        self.slot = None;
    }

    fn lookup(&mut self, vertex: usize, other: usize, untouched: bool) -> Known {
        let (left, right) = (self.raise(vertex), self.raise(other));
        while self.cursor < self.end && (self.store.others[self.cursor] as usize) < right {
            self.cursor += 1;
        }
        self.slot = None;
        if self.cursor >= self.end || self.store.others[self.cursor] as usize != right {
            return Known::Nothing;
        }
        self.slot = Some(self.cursor);
        let (a, b) = self.store.pairs[self.cursor];
        let (a, b) = (a as usize, b as usize);
        if (a as u32, b as u32) == NO_PAIR || a == self.vertex || b == self.vertex {
            return Known::Nothing;
        }
        let size = self.store.sizes[self.cursor];
        if untouched && size != u32::MAX {
            return Known::Fails(u64::from(size) - self.drops_member(left, right));
        }
        let lower = |v: usize| v - usize::from(v > self.vertex);
        Known::Hint((lower(a), lower(b)))
    }

    fn record(&mut self, size: u64, (a, b): (usize, usize)) {
        if let Some(slot) = self.slot {
            let right = self.store.others[slot] as usize;
            let size = size + self.drops_member(self.left, right);
            self.store.sizes[slot] = u32::try_from(size).unwrap_or(u32::MAX);
            self.store.pairs[slot] = (self.raise(a) as u32, self.raise(b) as u32);
        }
    }
}
