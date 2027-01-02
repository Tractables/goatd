//! Priority-indexed bucket storage and weighted tie-band sampling for the
//! greedy sampling elimination cores.

use std::collections::{BTreeMap, btree_map::Entry};

use crate::rng::Xorshift64;

/// One priority key's vertices, in the order they were filed, and their
/// combined sampling mass. The mass stays 0 when every weight is the same,
/// where it follows from the vertex count instead.
pub(super) struct Bucket {
    pub(super) vertices: Vec<u32>,
    /// The sampling mass of each entry of `vertices`, kept in step with it
    /// when the weights are not uniform and left empty when they are: the
    /// band sampler's prefix walk reads it in place of one random weight
    /// lookup per tied vertex.
    masses: Vec<u64>,
    pub(super) sampling_mass: u64,
}

/// The vectors an empty bucket hands back for the next bucket to reuse.
type SpareBucket = (Vec<u32>, Vec<u64>);

/// How many priority keys per vertex get a direct slot. A fill-based score is
/// a fill count plus, for the diverse orders, up to `32 * n` from the degree
/// coefficient, so this covers the keys those cores produce in the slots.
const DENSE_KEYS_PER_VERTEX: usize = 64;

/// The most keys that ever get a slot. Slots are allocated lazily up to the
/// largest key seen, and this keeps the array to a few megabytes on a graph
/// with hundreds of thousands of vertices.
const MAX_DENSE_PRIORITY_KEYS: usize = 1 << 20;

/// A dense slot holding no bucket. Any other value indexes `buckets`.
const NO_BUCKET: u32 = u32::MAX;

/// Units [`BucketMap::update`] charges for moving a vertex to another bucket:
/// a removal that swaps the bucket's last vertex into the gap, an insertion
/// that may take a bucket from the free list or the overflow map, and the
/// position and mass updates of both.
const BUCKET_MOVE_UNITS: u64 = 12;

/// Priority key → bucket. Keys below `dense_keys` get a slot in `slots`,
/// which indexes bucket storage rather than holding a bucket inline so that
/// growing the slot array costs four bytes a key. A fill count can reach
/// n²/2, well past any slot array worth allocating, so keys at or above
/// `dense_keys` go to `overflow` instead.
pub(super) struct PriorityBuckets {
    pub(super) slots: Vec<u32>,
    pub(super) buckets: Vec<Bucket>,
    /// Bucket storage that no key names any more, waiting to be handed out.
    pub(super) free: Vec<u32>,
    dense_keys: usize,
    /// Buckets above the dense range, ordered by key so that
    /// [`Self::smallest_key_from`] reads the smallest one without scanning
    /// overflow entries.
    pub(super) overflow: BTreeMap<u64, Bucket>,
}

impl PriorityBuckets {
    fn new(vertex_count: usize) -> Self {
        PriorityBuckets {
            slots: Vec::new(),
            buckets: Vec::new(),
            free: Vec::new(),
            dense_keys: Self::dense_keys_for(vertex_count),
            overflow: BTreeMap::new(),
        }
    }

    /// How many keys get a slot on a graph of `vertex_count` vertices.
    pub(super) fn dense_keys_for(vertex_count: usize) -> usize {
        vertex_count
            .saturating_mul(DENSE_KEYS_PER_VERTEX)
            .clamp(256, MAX_DENSE_PRIORITY_KEYS)
    }

    #[inline]
    fn dense_index(&self, key: u64) -> Option<usize> {
        usize::try_from(key)
            .ok()
            .filter(|&key| key < self.dense_keys)
    }

    /// The bucket at one exact key. The band walk is what the samplers use;
    /// this is for the tests that check one key's storage.
    #[cfg(test)]
    fn get(&self, key: u64) -> Option<&Bucket> {
        match self.dense_index(key) {
            Some(key) => match self.slots.get(key) {
                Some(&slot) if slot != NO_BUCKET => Some(&self.buckets[slot as usize]),
                _ => None,
            },
            None => self.overflow.get(&key),
        }
    }

    #[inline]
    fn get_mut(&mut self, key: u64) -> Option<&mut Bucket> {
        match self.dense_index(key) {
            Some(key) => match self.slots.get(key) {
                Some(&slot) if slot != NO_BUCKET => Some(&mut self.buckets[slot as usize]),
                _ => None,
            },
            None => self.overflow.get_mut(&key),
        }
    }

    /// The bucket `key` names, created empty if it does not exist yet. The
    /// flag says whether this call created it, which is what moves the
    /// tracked minimum. A created bucket takes its vertex storage from
    /// `spare` when one is waiting there.
    #[inline]
    fn get_or_insert(&mut self, key: u64, spare: &mut Vec<SpareBucket>) -> (&mut Bucket, bool) {
        let Some(index) = self.dense_index(key) else {
            return match self.overflow.entry(key) {
                Entry::Occupied(entry) => (entry.into_mut(), false),
                Entry::Vacant(entry) => (entry.insert(Self::empty_bucket(spare)), true),
            };
        };
        if index >= self.slots.len() {
            self.slots.resize(index + 1, NO_BUCKET);
        }
        let mut created = false;
        if self.slots[index] == NO_BUCKET {
            created = true;
            self.slots[index] = match self.free.pop() {
                Some(slot) => slot,
                None => {
                    self.buckets.push(Self::empty_bucket(spare));
                    u32::try_from(self.buckets.len() - 1).expect("bucket count fits u32")
                }
            };
        }
        (&mut self.buckets[self.slots[index] as usize], created)
    }

    fn empty_bucket(spare: &mut Vec<SpareBucket>) -> Bucket {
        let (vertices, masses) = spare.pop().unwrap_or_default();
        Bucket {
            vertices,
            masses,
            sampling_mass: 0,
        }
    }

    /// Drop the bucket `key` names, which has to be empty. Dense storage goes
    /// back on the free list with its vertex allocation; an overflow bucket
    /// hands that allocation to `spare`.
    #[inline]
    fn remove_empty(&mut self, key: u64, spare: &mut Vec<SpareBucket>) {
        match self.dense_index(key) {
            Some(index) => {
                let slot = std::mem::replace(&mut self.slots[index], NO_BUCKET);
                debug_assert!(slot != NO_BUCKET, "bucket missing");
                debug_assert!(self.buckets[slot as usize].vertices.is_empty());
                debug_assert_eq!(self.buckets[slot as usize].sampling_mass, 0);
                self.free.push(slot);
            }
            None => {
                let bucket = self.overflow.remove(&key).expect("bucket missing");
                spare.push((bucket.vertices, bucket.masses));
            }
        }
    }

    /// The live buckets with a key in `from..=to`, ascending by key. Dense
    /// keys are all below `dense_keys` and overflow keys all at or above it,
    /// so the slots followed by the overflow range is ascending order.
    ///
    /// The walk is over the buckets that exist rather than over the keys in
    /// the range, so a wide band costs what it holds and not what it spans.
    fn range(&self, from: u64, to: u64) -> impl Iterator<Item = &Bucket> {
        let start = usize::try_from(from)
            .unwrap_or(usize::MAX)
            .min(self.slots.len());
        let end = usize::try_from(to)
            .unwrap_or(usize::MAX)
            .saturating_add(1)
            .min(self.slots.len())
            .max(start);
        let dense = self.slots[start..end]
            .iter()
            .filter(|&&slot| slot != NO_BUCKET)
            .map(move |&slot| &self.buckets[slot as usize]);
        let overflow_from = from.max(self.dense_keys as u64);
        let overflow = (overflow_from <= to)
            .then(|| self.overflow.range(overflow_from..=to))
            .into_iter()
            .flatten()
            .map(|(_, bucket)| bucket);
        dense.chain(overflow)
    }

    /// The smallest live key, scanning the slots from `from` upwards and then
    /// taking the first key of the overflow. Callers pass a key no live bucket
    /// sits below, so the overflow's first key is also its first key at or
    /// above `from`.
    fn smallest_key_from(&self, from: u64) -> Option<u64> {
        let start = usize::try_from(from)
            .unwrap_or(usize::MAX)
            .min(self.slots.len());
        if let Some(offset) = self.slots[start..]
            .iter()
            .position(|&slot| slot != NO_BUCKET)
        {
            return Some((start + offset) as u64);
        }
        self.overflow.first_key_value().map(|(&key, _)| key)
    }
}

#[derive(Clone, Copy)]
pub(super) struct BucketPosition {
    key: u64,
    index: usize,
}

impl BucketPosition {
    const VACANT: Self = Self {
        key: 0,
        index: usize::MAX,
    };

    fn is_vacant(self) -> bool {
        self.index == usize::MAX
    }
}

/// The storage a [`BucketMap`] files vertices in.
///
/// It is the caller's, not the map's, so that a portfolio's restarts refill
/// one set of buckets rather than allocating a position array and a bucket
/// per key on every run.
pub(super) struct BucketStorage {
    pub(super) buckets: PriorityBuckets,
    spare_vertices: Vec<SpareBucket>,
    position: Vec<BucketPosition>,
}

impl BucketStorage {
    /// Storage for no graph at all: [`Self::reset`] sizes it to each run's.
    pub(super) fn new() -> Self {
        Self {
            buckets: PriorityBuckets::new(0),
            spare_vertices: Vec::new(),
            position: Vec::new(),
        }
    }

    /// Empty the storage and size it for a graph of `vertex_count` vertices.
    ///
    /// A run that stopped at its deadline or width bound leaves its remaining
    /// vertices filed, so the buckets are emptied here rather than assumed
    /// empty. `slots` is always cleared in O(1) while retaining its allocation:
    /// [`PriorityBuckets::get_or_insert`] resizes lazily to the highest key a
    /// run actually uses, so a low-key restart neither zeroes nor scans a wide
    /// slot table left by an earlier run.
    fn reset(&mut self, vertex_count: usize) {
        let live =
            self.buckets.buckets.len() - self.buckets.free.len() + self.buckets.overflow.len();
        if live > 0 {
            for bucket in &mut self.buckets.buckets {
                bucket.vertices.clear();
                bucket.masses.clear();
                bucket.sampling_mass = 0;
            }
            self.buckets.free.clear();
            let count = u32::try_from(self.buckets.buckets.len()).expect("bucket count fits u32");
            self.buckets.free.extend(0..count);
            let overflow = std::mem::take(&mut self.buckets.overflow);
            for mut bucket in overflow.into_values() {
                // A bucket only reaches the spare pool empty: what comes out
                // of it becomes another key's bucket as it stands.
                bucket.vertices.clear();
                bucket.masses.clear();
                self.spare_vertices.push((bucket.vertices, bucket.masses));
            }
        }
        debug_assert!(
            self.spare_vertices
                .iter()
                .all(|(vertices, masses)| vertices.is_empty() && masses.is_empty()),
            "spare bucket storage holds no vertices"
        );
        self.buckets.dense_keys = PriorityBuckets::dense_keys_for(vertex_count);
        self.buckets.slots.clear();
        // A position for every vertex of the graph, not of the residual: on a
        // graph that preprocessing has mostly reduced away this refill is a
        // large share of a restart.
        crate::meter::charge(vertex_count as u64);
        self.position.clear();
        self.position.resize(vertex_count, BucketPosition::VACANT);
    }
}

pub(super) struct BucketMap<'a> {
    pub(super) buckets: &'a mut PriorityBuckets,
    /// Exact while `minimum_dirty` is false. Removing the current minimum
    /// marks it dirty; the next read scans the live priority keys once.
    minimum_key: Option<u64>,
    minimum_dirty: bool,
    pub(super) spare_vertices: &'a mut Vec<SpareBucket>,
    position: &'a mut Vec<BucketPosition>,
    weights: &'a [u32],
    uniform_mass: Option<u64>,
}

impl<'a> BucketMap<'a> {
    /// An empty map over `storage`, which it empties and sizes for the graph
    /// `weights` covers.
    pub(super) fn with_weights(
        storage: &'a mut BucketStorage,
        weights: &'a [u32],
        uniform_mass: Option<u64>,
    ) -> Self {
        storage.reset(weights.len());
        let BucketStorage {
            buckets,
            spare_vertices,
            position,
        } = storage;
        BucketMap {
            buckets,
            minimum_key: None,
            minimum_dirty: false,
            spare_vertices,
            position,
            weights,
            uniform_mass,
        }
    }

    /// File `v` under `key`. Inlined, as `remove_at` is, into `update`: the
    /// score repair calls that once per changed vertex, and a move between
    /// buckets is then one function rather than three.
    #[inline(always)]
    pub(super) fn insert(&mut self, v: u32, key: u64) {
        let (bucket, created) = self.buckets.get_or_insert(key, self.spare_vertices);
        let idx = bucket.vertices.len();
        bucket.vertices.push(v);
        if self.uniform_mass.is_none() {
            let mass = sampling_mass(self.weights[v as usize]);
            bucket.sampling_mass += mass;
            bucket.masses.push(mass);
        }
        if created {
            self.minimum_key = Some(self.minimum_key.map_or(key, |minimum| minimum.min(key)));
        }
        debug_assert!(self.position[v as usize].is_vacant());
        self.position[v as usize] = BucketPosition { key, index: idx };
    }

    pub(super) fn remove_vertex(&mut self, v: u32) {
        let position = std::mem::replace(&mut self.position[v as usize], BucketPosition::VACANT);
        if !position.is_vacant() {
            self.remove_at(v, position);
        }
    }

    #[inline(always)]
    fn remove_at(&mut self, v: u32, position: BucketPosition) {
        let bucket = self.buckets.get_mut(position.key).expect("bucket missing");
        if Self::remove_from_bucket(
            bucket,
            self.position.as_mut_slice(),
            self.weights,
            self.uniform_mass,
            v,
            position,
        ) {
            self.buckets.remove_empty(position.key, self.spare_vertices);
            self.minimum_dirty |= self.minimum_key == Some(position.key);
        }
    }

    #[inline(always)]
    fn remove_from_bucket(
        bucket: &mut Bucket,
        positions: &mut [BucketPosition],
        weights: &[u32],
        uniform_mass: Option<u64>,
        v: u32,
        position: BucketPosition,
    ) -> bool {
        let last_idx = bucket.vertices.len() - 1;
        if uniform_mass.is_none() {
            debug_assert_eq!(
                bucket.masses[position.index],
                sampling_mass(weights[v as usize])
            );
            bucket.sampling_mass -= bucket.masses[position.index];
            bucket.masses.swap_remove(position.index);
        }
        if position.index != last_idx {
            let moved = bucket.vertices[last_idx];
            bucket.vertices[position.index] = moved;
            positions[moved as usize] = BucketPosition {
                key: position.key,
                index: position.index,
            };
        }
        bucket.vertices.pop();
        bucket.vertices.is_empty()
    }

    #[inline]
    pub(super) fn update(&mut self, v: u32, new_key: u64) {
        let position = self.position[v as usize];
        if !position.is_vacant() && position.key == new_key {
            return;
        }
        crate::meter::charge(BUCKET_MOVE_UNITS);
        if !position.is_vacant() {
            self.position[v as usize] = BucketPosition::VACANT;
            self.remove_at(v, position);
        }
        self.insert(v, new_key);
    }

    /// The smallest live priority key, rescanning once when the last removal
    /// emptied the bucket it named.
    pub(super) fn minimum(&mut self) -> Option<u64> {
        if self.minimum_dirty {
            self.minimum_key = self
                .buckets
                .smallest_key_from(self.minimum_key.unwrap_or(0));
            self.minimum_dirty = false;
        }
        self.minimum_key
    }

    /// The live buckets of a tie set: those whose key is within `band` of
    /// `minimum`, ascending by key. Concatenating their vertices, each bucket
    /// in storage order, gives the tie set the samplers draw from, so the tie
    /// set is a function of the map's history alone.
    pub(super) fn band_buckets(&self, minimum: u64, band: u64) -> impl Iterator<Item = &Bucket> {
        self.buckets.range(minimum, minimum.saturating_add(band))
    }

    /// Pick one vertex from the tie set within `band` of the minimum, giving
    /// smaller weights more mass. A tie set holding a single vertex draws
    /// nothing at all, so the RNG stream depends only on the ties the
    /// elimination actually had to break.
    ///
    /// The buckets are walked in place: the tie set is never materialised, and
    /// on a wide band that is the difference between a copy of every tied
    /// vertex per elimination and a walk that stops at the drawn one.
    pub(super) fn sample_min_band(&mut self, band: u64, rng: &mut Xorshift64) -> Option<u32> {
        let minimum = self.minimum()?;
        let mut total_mass = 0;
        let mut tied = 0;
        let mut first = 0;
        for bucket in self.band_buckets(minimum, band) {
            if tied == 0
                && let Some(&head) = bucket.vertices.first()
            {
                first = head;
            }
            tied += bucket.vertices.len();
            total_mass += self.bucket_mass(bucket);
        }
        debug_assert!(tied > 0, "a live minimum has a nonempty bucket");
        debug_assert!(total_mass > 0, "a tie set's vertices each carry mass");
        if tied == 1 {
            return Some(first);
        }
        // Compose two u32 draws into one u64 so the draw covers `total_mass` up
        // to 2^64.
        let hi = rng.next_u32() as u64;
        let lo = rng.next_u32() as u64;
        let r = ((hi << 32) | lo) % total_mass;
        if let Some(mass) = self.uniform_mass {
            let mut index = (r / mass) as usize;
            crate::meter::charge(1);
            for bucket in self.band_buckets(minimum, band) {
                if let Some(&v) = bucket.vertices.get(index) {
                    return Some(v);
                }
                index -= bucket.vertices.len();
            }
            unreachable!("a mass below the total names a tied vertex");
        }
        // The chosen vertex is tracked rather than returned from inside the
        // walk, so that the scan can be charged on the way out. Falling out of
        // the walk leaves the last tied vertex, the same fall-through the walk
        // has always had: `r` is reduced modulo the total, so the final partial
        // sum always covers it and the walk is expected to break.
        let mut acc: u64 = 0;
        let mut scanned = 0;
        let mut pick = first;
        'walk: for bucket in self.band_buckets(minimum, band) {
            for (&v, &mass) in bucket.vertices.iter().zip(&bucket.masses) {
                acc += mass;
                scanned += 1;
                pick = v;
                if r < acc {
                    break 'walk;
                }
            }
        }
        // Bucket membership updates maintain the total mass. The remaining
        // prefix walk is the dominant cost for nonuniform weights, so charge
        // its touches at the same rate as graph touches.
        crate::meter::charge(scanned);
        Some(pick)
    }

    /// A bucket's sampling mass, which equal weights leave as a count.
    pub(super) fn bucket_mass(&self, bucket: &Bucket) -> u64 {
        self.uniform_mass.map_or(bucket.sampling_mass, |mass| {
            mass * bucket.vertices.len() as u64
        })
    }

    pub(super) fn key_of(&self, v: u32) -> Option<u64> {
        let position = self.position[v as usize];
        (!position.is_vacant()).then_some(position.key)
    }

    #[cfg(test)]
    pub(super) fn bucket(&self, key: u64) -> Option<&Bucket> {
        self.buckets.get(key)
    }
}

/// Sampling mass for a public, earlier-first weight. Adding one after the
/// inversion keeps `u32::MAX` reachable with mass 1.
#[inline]
pub(super) fn sampling_mass(earlier_first_weight: u32) -> u64 {
    u64::from(u32::MAX - earlier_first_weight) + 1
}

/// The common mass when every public weight is equal. Detect it once per
/// elimination order so uniform tie sets do not need repeated weight scans.
pub(super) fn uniform_sampling_mass(weights: &[u32]) -> Option<u64> {
    let (&first, rest) = weights.split_first()?;
    let mut scanned = 1u64;
    for &weight in rest {
        scanned += 1;
        if weight != first {
            crate::meter::charge(scanned);
            return None;
        }
    }
    crate::meter::charge(scanned);
    Some(sampling_mass(first))
}
