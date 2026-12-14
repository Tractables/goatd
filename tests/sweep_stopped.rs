//! The same sweep with the process-wide stop flag set before any call: every
//! entry point must still return a valid decomposition. A file of its own,
//! because the flag would stop every other test in the same process.

use std::sync::atomic::Ordering;

#[path = "sweep/common.rs"]
mod common;

#[test]
fn every_public_construction_is_valid_with_the_stop_flag_set() {
    goatd::stop_flag().store(true, Ordering::Relaxed);
    common::sweep(0x5eed_1212_0008, 200, 12);
}
