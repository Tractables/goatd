use std::time::{Duration, Instant};

use super::{WallGuard, checked, expired, remaining, staged, wall_cutoff};

#[test]
fn an_absent_deadline_never_expires() {
    assert!(!expired(None));
}

#[test]
fn a_past_deadline_is_expired_and_has_no_time_remaining() {
    let now = Instant::now();
    let past = now.checked_sub(Duration::from_secs(1)).unwrap_or(now);

    assert!(expired(Some(past)));
    assert_eq!(remaining(past), Duration::ZERO);
}

#[test]
fn a_future_deadline_is_live_and_has_time_remaining() {
    let future = Instant::now() + Duration::from_secs(60);

    assert!(!expired(Some(future)));
    let left = remaining(future);
    assert!(left > Duration::ZERO && left <= Duration::from_secs(60));
}

#[test]
fn an_armed_deadline_advances_only_with_charged_work() {
    let epoch = Instant::now();
    let _guard = crate::meter::arm(epoch);
    let deadline = epoch + Duration::from_millis(2);

    assert!(!expired(Some(deadline)));
    crate::meter::charge(crate::meter::UNITS_PER_MS);
    assert!(!expired(Some(deadline)));
    crate::meter::charge(crate::meter::UNITS_PER_MS);
    assert!(expired(Some(deadline)));
    assert_eq!(remaining(deadline), Duration::ZERO);
}

#[test]
fn nested_wall_cutoffs_restore_the_enclosing_limit_with_an_armed_meter() {
    let epoch = Instant::now();
    let _meter = crate::meter::arm(epoch);
    let future = epoch + Duration::from_secs(60);
    let _outer = super::WallGuard::new(Some(future));
    assert!(!expired(None));
    {
        let _inner = super::WallGuard::new(Some(epoch));
        assert!(expired(None));
        let _cannot_extend = super::WallGuard::new(Some(future));
        assert!(expired(None));
    }
    assert!(!expired(None));
    assert_eq!(crate::meter::now(), epoch);
}

#[test]
fn a_wall_cutoff_that_has_run_out_leaves_no_time_on_a_later_deadline() {
    let epoch = Instant::now();
    let _meter = crate::meter::arm(epoch);
    let deadline = epoch + Duration::from_secs(60);

    assert!(remaining(deadline) > Duration::ZERO);
    let _guard = super::WallGuard::new(Some(epoch));
    assert!(expired(None));
    assert_eq!(remaining(deadline), Duration::ZERO);
}

#[test]
fn an_unarmed_check_honors_both_wall_cutoff_and_deadline() {
    let now = Instant::now();
    let past = now.checked_sub(Duration::from_secs(1)).unwrap_or(now);
    let future = now + Duration::from_secs(60);

    let _future_wall = super::WallGuard::new(Some(future));
    assert!(!expired(Some(future)));
    assert!(expired(Some(past)));

    let _past_wall = super::WallGuard::new(Some(past));
    assert!(expired(Some(future)));
}

#[test]
fn checked_and_staged_validate_bounds_derivation_and_overflow() {
    let start = Instant::now();
    assert_eq!(
        checked(start, Duration::from_secs(5), "solve").unwrap(),
        start + Duration::from_secs(5)
    );
    let overflow = checked(start, Duration::MAX, "solve")
        .unwrap_err()
        .to_string();
    assert!(overflow.contains("solve budget is too large"), "{overflow}");

    let none = staged(start, None, None, "portfolio").unwrap();
    assert!(none.soft.is_none() && none.hard.is_none());

    let hard_only = staged(start, None, Some(Duration::from_secs(1)), "portfolio")
        .err()
        .expect("hard without soft must fail")
        .to_string();
    assert!(
        hard_only.contains("hard budget needs a soft budget"),
        "{hard_only}"
    );

    let inverted = staged(
        start,
        Some(Duration::from_secs(5)),
        Some(Duration::from_secs(2)),
        "portfolio",
    )
    .err()
    .expect("hard < soft must fail")
    .to_string();
    assert!(
        inverted.contains("hard budget must be at least its soft budget"),
        "{inverted}"
    );

    let explicit = staged(
        start,
        Some(Duration::from_secs(2)),
        Some(Duration::from_secs(7)),
        "portfolio",
    )
    .unwrap();
    assert_eq!(explicit.soft, Some(start + Duration::from_secs(2)));
    assert_eq!(explicit.hard, Some(start + Duration::from_secs(7)));

    let derived = staged(start, Some(Duration::from_secs(3)), None, "portfolio").unwrap();
    assert_eq!(derived.soft, Some(start + Duration::from_secs(3)));
    assert_eq!(derived.hard, Some(start + Duration::from_secs(6)));

    let sat_overflow = staged(start, Some(Duration::MAX), None, "portfolio")
        .err()
        .expect("saturating soft*2 overflow must error")
        .to_string();
    assert!(
        sat_overflow.contains("portfolio budget is too large"),
        "{sat_overflow}"
    );

    let hard_overflow = staged(
        start,
        Some(Duration::from_secs(1)),
        Some(Duration::MAX),
        "portfolio",
    )
    .err()
    .expect("explicit hard overflow must error")
    .to_string();
    assert!(
        hard_overflow.contains("portfolio budget is too large"),
        "{hard_overflow}"
    );
}

#[test]
fn wall_guard_supports_none_out_of_order_drops_and_armed_expired_some() {
    assert_eq!(wall_cutoff(), None);
    {
        let _none = WallGuard::new(None);
        assert_eq!(wall_cutoff(), None);
    }

    let now = Instant::now();
    let sooner = now + Duration::from_secs(30);
    let later = now + Duration::from_secs(60);
    let outer = WallGuard::new(Some(later));
    let inner = WallGuard::new(Some(sooner));
    assert_eq!(wall_cutoff(), Some(sooner));
    // Dropping outer first preserves inner's cutoff.
    drop(outer);
    assert_eq!(wall_cutoff(), Some(sooner));
    drop(inner);
    assert_eq!(wall_cutoff(), None);

    // Armed meter with live WallGuard and Some(deadline): honors both clocks.
    let epoch = Instant::now();
    let _meter = crate::meter::arm(epoch);
    let _live_wall = WallGuard::new(Some(epoch + Duration::from_secs(60)));
    let metered_deadline = epoch + Duration::from_millis(2);
    assert!(!expired(Some(metered_deadline)));
    crate::meter::charge(crate::meter::UNITS_PER_MS);
    assert!(!expired(Some(metered_deadline)));
    crate::meter::charge(crate::meter::UNITS_PER_MS);
    assert!(expired(Some(metered_deadline)));

    // Past WallGuard trips armed expired(Some(_)) even when metered deadline is in the future.
    let past = epoch.checked_sub(Duration::from_secs(1)).unwrap_or(epoch);
    let _past_wall = WallGuard::new(Some(past));
    assert!(expired(Some(epoch + Duration::from_secs(60))));
}
