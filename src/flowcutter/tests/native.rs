use std::os::raw::c_int;

use super::super::native::{read_bag_items, reconstruct_native_adjacency};
use crate::Error;

#[test]
fn readback_orders_lower_bags_before_native_forward_neighbors() {
    let native = vec![vec![4, 2, 1], vec![3, 0], vec![0], vec![1], vec![0]];

    assert_eq!(
        reconstruct_native_adjacency(&native).unwrap(),
        vec![vec![4, 2, 1], vec![0, 3], vec![0], vec![1], vec![0]],
    );
}

#[test]
fn readback_rejects_asymmetric_native_edges() {
    assert!(matches!(
        reconstruct_native_adjacency(&[vec![1], vec![]]),
        Err(Error::InvalidDecomposition(_))
    ));
    assert!(matches!(
        reconstruct_native_adjacency(&[vec![], vec![0]]),
        Err(Error::InvalidDecomposition(_))
    ));
}

#[test]
fn readback_rejects_duplicate_native_neighbors() {
    assert!(matches!(
        reconstruct_native_adjacency(&[vec![1, 1], vec![0]]),
        Err(Error::InvalidDecomposition(_))
    ));
    assert!(matches!(
        reconstruct_native_adjacency(&[vec![1], vec![0, 0]]),
        Err(Error::InvalidDecomposition(_))
    ));
}

#[test]
fn readback_rejects_self_loop_and_out_of_range_native_neighbors() {
    assert!(matches!(
        reconstruct_native_adjacency(&[vec![0]]),
        Err(Error::InvalidDecomposition(_))
    ));
    assert!(matches!(
        reconstruct_native_adjacency(&[vec![1]]),
        Err(Error::InvalidDecomposition(_))
    ));
}

#[test]
fn read_bag_items_checks_count_and_item_bounds() {
    fn fill_from(items: &[c_int]) -> impl FnOnce(*mut c_int) + '_ {
        move |out: *mut c_int| {
            if !items.is_empty() {
                // SAFETY: `read_bag_items` allocates `items.len()` elements when
                // `count == items.len() as c_int`.
                unsafe { std::ptr::copy_nonoverlapping(items.as_ptr(), out, items.len()) };
            }
        }
    }

    let valid: Vec<u32> = read_bag_items(0, 3, 5, "size", "vertex", fill_from(&[0, 2, 4])).unwrap();
    assert_eq!(valid, vec![0, 2, 4]);

    let empty: Vec<u32> = read_bag_items(0, 0, 0, "size", "vertex", fill_from(&[])).unwrap();
    assert!(empty.is_empty());

    let negative_count: Result<Vec<u32>, _> = read_bag_items(2, -1, 5, "size", "vertex", |_| {
        panic!("fill must not run on negative count")
    });
    assert!(
        matches!(negative_count, Err(Error::InvalidDecomposition(msg)) if msg.contains("bag 2") && msg.contains("size -1"))
    );

    let count_over_limit: Result<Vec<u32>, _> =
        read_bag_items(1, 4, 3, "neighbor count", "neighbor", |_| {
            panic!("fill must not run when count exceeds limit")
        });
    assert!(
        matches!(count_over_limit, Err(Error::InvalidDecomposition(msg)) if msg.contains("neighbor count 4"))
    );

    let negative_item: Result<Vec<u32>, _> =
        read_bag_items(0, 1, 5, "size", "vertex", fill_from(&[-1]));
    assert!(
        matches!(negative_item, Err(Error::InvalidDecomposition(msg)) if msg.contains("vertex -1"))
    );

    let item_at_limit: Result<Vec<usize>, _> =
        read_bag_items(0, 1, 3, "neighbor count", "neighbor", fill_from(&[3]));
    assert!(
        matches!(item_at_limit, Err(Error::InvalidDecomposition(msg)) if msg.contains("neighbor 3"))
    );

    let narrow_overflow: Result<Vec<u8>, _> =
        read_bag_items(0, 1, 300, "size", "vertex", fill_from(&[256]));
    assert!(
        matches!(narrow_overflow, Err(Error::InvalidDecomposition(msg)) if msg.contains("vertex 256"))
    );
}
