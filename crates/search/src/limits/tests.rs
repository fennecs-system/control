use super::*;

fn settings() -> Settings {
    Settings {
        per_attempt: Searches(3),
        node: Rate {
            burst: Searches(4),
            refill: Millis(1_000),
        },
        in_flight: Slots(2),
        attempts_kept: 2,
    }
}
fn run(id: &str) -> Attempt {
    Attempt(id.into())
}

#[test]
fn defaults_are_conservative() {
    let defaults = Settings::default();
    assert_eq!(defaults.per_attempt, Searches(20));
    assert_eq!(defaults.node.burst, Searches(10));
    assert_eq!(defaults.node.refill, Millis(3_000));
    assert_eq!(defaults.in_flight, Slots(2));
}

#[test]
fn an_attempt_stops_at_its_cap_and_others_continue() {
    let mut limits = Limits::new(Settings {
        node: Rate {
            burst: Searches(100),
            refill: Millis(1),
        },
        ..settings()
    });
    let a = run("a");
    (0..3).for_each(|n| {
        let ticket = limits.admit(Some(&a), Millis(n)).unwrap();
        limits.release(ticket);
    });
    assert_eq!(
        limits.admit(Some(&a), Millis(10)),
        Err(Refusal::AttemptCap { cap: Searches(3) })
    );
    assert_eq!(limits.quota(Some(&a), Millis(10)).attempt_left, Some(Searches(0)));
    let ticket = limits.admit(Some(&run("b")), Millis(10)).unwrap();
    limits.release(ticket);
    // The operator has no attempt and counts only towards the node.
    assert_eq!(limits.quota(None, Millis(10)).attempt_left, None);
    assert!(limits.admit(None, Millis(10)).is_ok());
}

#[test]
fn the_node_rate_refuses_with_a_retry_time_and_refills() {
    let mut limits = Limits::new(Settings {
        per_attempt: Searches(100),
        ..settings()
    });
    (0..4).for_each(|_| {
        let ticket = limits.admit(None, Millis(0)).unwrap();
        limits.release(ticket);
    });
    assert_eq!(limits.quota(None, Millis(0)).node_left, Searches(0));
    assert_eq!(
        limits.admit(None, Millis(400)),
        Err(Refusal::NodeRate {
            retry_after: Millis(600)
        })
    );
    // One search back per second, the remainder carried.
    assert_eq!(limits.quota(None, Millis(1_500)).node_left, Searches(1));
    assert_eq!(limits.quota(None, Millis(2_000)).node_left, Searches(2));
    // Never more than the burst.
    assert_eq!(limits.quota(None, Millis(60_000)).node_left, Searches(4));
}

#[test]
fn searches_in_flight_are_bounded_and_released() {
    let mut limits = Limits::new(settings());
    let first = limits.admit(None, Millis(0)).unwrap();
    let second = limits.admit(None, Millis(0)).unwrap();
    assert_eq!(
        limits.admit(None, Millis(0)),
        Err(Refusal::Busy { in_flight: Slots(2) })
    );
    limits.release(first);
    let third = limits.admit(None, Millis(0)).unwrap();
    limits.release(second);
    limits.release(third);
}

#[test]
fn refusals_charge_nothing() {
    let mut limits = Limits::new(settings());
    let a = run("a");
    let held = [
        limits.admit(None, Millis(0)).unwrap(),
        limits.admit(None, Millis(0)).unwrap(),
    ];
    assert!(matches!(limits.admit(Some(&a), Millis(0)), Err(Refusal::Busy { .. })));
    assert_eq!(
        limits.quota(Some(&a), Millis(0)),
        Quota {
            attempt_left: Some(Searches(3)),
            node_left: Searches(2)
        }
    );
    held.into_iter().for_each(|ticket| limits.release(ticket));
}

#[test]
fn the_least_recently_seen_attempt_is_forgotten_beyond_the_bound() {
    let mut limits = Limits::new(Settings {
        node: Rate {
            burst: Searches(100),
            refill: Millis(1),
        },
        ..settings()
    });
    [("a", 0), ("b", 1), ("a", 2), ("c", 3)].iter().for_each(|&(id, at)| {
        let ticket = limits.admit(Some(&run(id)), Millis(at)).unwrap();
        limits.release(ticket);
    });
    assert_eq!(limits.quota(Some(&run("a")), Millis(4)).attempt_left, Some(Searches(1)));
    assert_eq!(limits.quota(Some(&run("b")), Millis(4)).attempt_left, Some(Searches(3)));
    assert_eq!(limits.quota(Some(&run("c")), Millis(4)).attempt_left, Some(Searches(2)));
}

#[test]
fn refusals_tell_the_agent_what_to_do() {
    let cap = Refusal::AttemptCap { cap: Searches(20) }.to_string();
    assert!(cap.contains("all 20") && cap.contains("0 remain"), "{cap}");
    let rate = Refusal::NodeRate {
        retry_after: Millis(2_001),
    }
    .to_string();
    assert!(rate.contains("Retry in 3 s"), "{rate}");
    let busy = Refusal::Busy { in_flight: Slots(2) }.to_string();
    assert!(busy.contains("Retry in a few seconds"), "{busy}");
}
