use super::*;

#[test]
fn target_index_moves_past_sibling_midpoints_without_oscillation() {
    let midpoints = [100.0, 150.0, 200.0];
    // Dragging item 0 stays put until crossing item 1's midpoint.
    assert_eq!(target_index(&midpoints, 120.0, 0), 0);
    assert_eq!(target_index(&midpoints, 150.0, 0), 0);
    assert_eq!(target_index(&midpoints, 151.0, 0), 1);
    assert_eq!(target_index(&midpoints, 205.0, 0), 2);
    // Dragging item 2 upward stays put until crossing item 1's midpoint.
    assert_eq!(target_index(&midpoints, 175.0, 2), 2);
    assert_eq!(target_index(&midpoints, 150.0, 2), 2);
    assert_eq!(target_index(&midpoints, 149.0, 2), 1);
    assert_eq!(target_index(&midpoints, 90.0, 2), 0);
}

#[test]
fn target_index_does_not_oscillate_for_unequal_row_heights() {
    // Tall item A ([0..100], mid 50) followed by short item B ([100..130], mid 115).
    assert_eq!(target_index(&[50.0, 115.0], 116.0, 0), 1);
    // After swapping to [B, A], B is [0..30] (mid 15) and A is [30..130] (mid 80).
    // Holding the pointer at the same y=116 must stay at index 1 without bouncing back.
    assert_eq!(target_index(&[15.0, 80.0], 116.0, 1), 1);
}

#[test]
fn target_index_handles_empty_and_out_of_bounds_current() {
    assert_eq!(target_index(&[], 40.0, 0), 0);
    assert_eq!(target_index(&[50.0], 10.0, 4), 0);
}

#[test]
fn slop_change_encoding_and_reconcile_guards() {
    assert!(!moved_past_slop(100.0, 103.5));
    assert!(moved_past_slop(100.0, 104.0));
    assert!(moved_past_slop(100.0, 95.0));

    let a = vec!["r1".to_owned(), "r2".to_owned(), "r3".to_owned()];
    let b = vec!["r2".to_owned(), "r1".to_owned(), "r3".to_owned()];
    assert!(!order_changed(&a, &a));
    assert!(order_changed(&a, &b));
    assert_eq!(encode_order(&b), "r2,r1,r3");

    assert!(!is_local_queue_update(false, false));
    assert!(is_local_queue_update(true, false));
    assert!(is_local_queue_update(false, true));
}
