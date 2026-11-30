use super::*;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Doc {
    id: &'static str,
    write: bool,
}
impl Subject for Doc {
    fn kind(&self) -> &'static str {
        "Document"
    }
    fn subject(&self) -> String {
        self.id.into()
    }
    fn detail(&self) -> String {
        if self.write { "read-write" } else { "read" }.into()
    }
    fn covered_by(&self, granted: &Self) -> bool {
        self.id == granted.id && (granted.write || !self.write)
    }
}

const NOW: UnixSeconds = UnixSeconds(1_800_000_000);
fn chat(id: &str) -> Chat {
    Chat(id.into())
}
fn id(n: u32) -> RequestId {
    RequestId(format!("g-{n}"))
}
fn doc(id: &'static str, write: bool) -> Doc {
    Doc { id, write }
}

#[test]
fn approval_is_the_grant_and_only_for_that_chat() {
    let mut grants = Grants::default();
    assert_eq!(
        grants.ask(&chat("a"), doc("d1", true), id(1), NOW),
        Ok(Asked::Requested(id(1)))
    );
    assert_eq!(grants.granted(&chat("a")).count(), 0);
    let decided = grants
        .decide(ByOperator::person(), |c| *c == chat("a"), &id(1), Decision::Allow, NOW)
        .unwrap();
    assert_eq!(decided.status, Status::Approved);
    assert_eq!(grants.granted(&chat("a")).collect::<Vec<_>>(), [&doc("d1", true)]);
    assert_eq!(grants.granted(&chat("b")).count(), 0);
    // Covered now: read and read-write both need no new request.
    assert_eq!(grants.ask(&chat("a"), doc("d1", false), id(2), NOW), Ok(Asked::Granted));
    assert_eq!(grants.pending(&chat("a")).count(), 0);
}

#[test]
fn a_read_grant_does_not_cover_writing() {
    let mut grants = Grants::default();
    grants.ask(&chat("a"), doc("d1", false), id(1), NOW).unwrap();
    grants
        .decide(ByOperator::person(), |c| *c == chat("a"), &id(1), Decision::Allow, NOW)
        .unwrap();
    assert_eq!(
        grants.ask(&chat("a"), doc("d1", true), id(2), NOW),
        Ok(Asked::Requested(id(2)))
    );
    // Upgrading replaces the narrower grant.
    grants
        .decide(ByOperator::person(), |c| *c == chat("a"), &id(2), Decision::Allow, NOW)
        .unwrap();
    assert_eq!(grants.granted(&chat("a")).collect::<Vec<_>>(), [&doc("d1", true)]);
}

#[test]
fn denial_grants_nothing_and_decisions_happen_once_in_their_chat() {
    let mut grants = Grants::default();
    grants.ask(&chat("a"), doc("d1", true), id(1), NOW).unwrap();
    assert_eq!(
        grants
            .decide(ByOperator::person(), |c| *c == chat("b"), &id(1), Decision::Allow, NOW)
            .err(),
        Some(Refusal::NotPending)
    );
    grants
        .decide(ByOperator::person(), |c| *c == chat("a"), &id(1), Decision::Deny, NOW)
        .unwrap();
    assert_eq!(grants.granted(&chat("a")).count(), 0);
    assert_eq!(
        grants
            .decide(ByOperator::person(), |c| *c == chat("a"), &id(1), Decision::Allow, NOW)
            .err(),
        Some(Refusal::NotPending)
    );
}

#[test]
fn repeats_are_merged_and_waiting_requests_are_bounded() {
    let mut grants = Grants::default();
    grants.ask(&chat("a"), doc("d1", true), id(1), NOW).unwrap();
    assert_eq!(
        grants.ask(&chat("a"), doc("d1", true), id(2), NOW),
        Ok(Asked::AlreadyPending(id(1)))
    );
    let ids = ["d2", "d3", "d4", "d5", "d6", "d7", "d8"];
    ids.iter()
        .zip(10..)
        .for_each(|(d, n)| assert!(grants.ask(&chat("a"), doc(d, false), id(n), NOW).is_ok()));
    assert_eq!(
        grants.ask(&chat("a"), doc("d9", false), id(99), NOW),
        Err(Refusal::TooMany)
    );
    assert!(grants.ask(&chat("b"), doc("d9", false), id(99), NOW).is_ok());
    assert_eq!(grants.waiting().filter(|r| r.chat == chat("a")).count(), 8);
}

#[test]
fn decided_requests_are_bounded_but_grants_stay() {
    let mut grants = Grants::default();
    (0..100u32).for_each(|n| {
        let name: &'static str = Box::leak(format!("d{n}").into_boxed_str());
        grants.ask(&chat("a"), doc(name, false), id(n), NOW).unwrap();
        grants
            .decide(ByOperator::person(), |c| *c == chat("a"), &id(n), Decision::Allow, NOW)
            .unwrap();
    });
    assert_eq!(grants.requests.len(), DECIDED_KEPT);
    assert_eq!(grants.granted(&chat("a")).count(), 100);
}

#[test]
fn records_round_trip_through_serde() {
    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    struct Owned(String);
    impl Subject for Owned {
        fn kind(&self) -> &'static str {
            "Owned"
        }
        fn subject(&self) -> String {
            self.0.clone()
        }
        fn detail(&self) -> String {
            String::new()
        }
        fn covered_by(&self, granted: &Self) -> bool {
            self == granted
        }
    }
    let mut grants = Grants::default();
    grants.ask(&chat("a"), Owned("x".into()), id(1), NOW).unwrap();
    let json = serde_json::to_string(&grants).unwrap();
    assert_eq!(serde_json::from_str::<Grants<Owned>>(&json).unwrap(), grants);
}
