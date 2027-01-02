//! Every public construction on small random graphs: valid, never narrower
//! than the exact treewidth, and readable back from its own PACE output.

use std::time::{Duration, Instant};

#[path = "sweep/common.rs"]
mod common;

#[test]
fn every_public_construction_is_valid_on_small_graphs() {
    common::sweep(0x5eed_1212_0007, 400, 12);
}

#[test]
fn every_public_construction_is_valid_on_medium_graphs() {
    common::sweep(0x5eed_1212_0009, 150, 60);
}

#[test]
fn every_public_construction_is_valid_past_the_wall_cutoff() {
    let now = Instant::now();
    let past = now.checked_sub(Duration::from_millis(1)).unwrap_or(now);
    let _guard = goatd::deadline::WallGuard::new(Some(past));
    common::sweep(0x5eed_1212_000a, 200, 30);
}
