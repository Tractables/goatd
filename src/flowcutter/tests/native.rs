use super::super::native::reconstruct_native_adjacency;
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
