use super::*;
use crate::services::tests::{admit_fixture, fixture, inspection};

fn request(state: &mut State, run: &str, time: u64, nonce: &str, shape: Option<Shape>) -> io::Result<Value> {
    request_tiered(state, run, time, nonce, shape, None)
}

fn request_tiered(
    state: &mut State,
    run: &str,
    time: u64,
    nonce: &str,
    shape: Option<Shape>,
    reservation: Option<Reservation>,
) -> io::Result<Value> {
    super::super::admit(
        state,
        Request {
            run,
            generation: "attempt-a",
            nonce,
        },
        Input {
            command: "sleep 30".to_owned().try_into().unwrap(),
            shape,
            memory_mb: None,
            cpus: None,
            gpu: None,
            reservation,
            lease_seconds: 60,
            storage_limit_mb: None,
        },
        "node-a".to_owned().try_into().unwrap(),
        time,
        |_| Ok(()),
    )
}

#[test]
fn admission_counts_pending_and_fenced_resources_retries_do_not_charge_again() {
    let (mut state, run, _, time) = fixture();
    let first = request(&mut state, &run, time, "one", Some(Shape::Large)).unwrap();
    request(&mut state, &run, time, "two", Some(Shape::Large)).unwrap();
    request(&mut state, &run, time, "filler", Some(Shape::Medium)).unwrap();
    assert_eq!(
        request(&mut state, &run, time, "one", Some(Shape::Large)).unwrap(),
        first
    );
    assert!(request(&mut state, &run, time, "one", Some(Shape::Small)).is_err());
    let before = serde_json::to_vec(&state).unwrap();
    let refused = request(&mut state, &run, time, "three", None).unwrap_err().to_string();
    assert!(refused.contains("compute capacity"));
    assert!(
        refused.contains("3 reserving service(s) are not running (Requested, Requested, Requested)"),
        "{refused}"
    );
    assert_eq!(serde_json::to_vec(&state).unwrap(), before);
    state.services[0].resource.phase = Phase::Fenced {
        fault: Fault::UnexpectedEngineState,
        container: None,
    };
    assert!(request(&mut state, &run, time, "three", None).is_err());
    state.services[0].resource.phase = Phase::Stopped(StopReason::Requested);
    request(&mut state, &run, time, "three", Some(Shape::Medium)).unwrap();
    assert_eq!(
        status(&state.services)["capacity"]["reserved"]["memory_bytes"],
        16 * GIB
    );
    // Durable restart retains compute reservations and the captured shape.
    let mut restored: State = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    assert_eq!(status(&restored.services), status(&state.services));
    assert!(request(&mut restored, &run, time, "four", Some(Shape::Large)).is_err());
}

#[test]
fn defaults_keep_legacy_limits_and_named_shapes_are_independent_of_image_capabilities() {
    let (mut state, run, _, time) = fixture();
    admit_fixture(&mut state, &run, time, |_| Ok(())).unwrap();
    let mut service = state.services.remove(0);
    // A record from before shape-derived process limits has no captured value.
    service.pids_limit = None;
    for (profile, memory) in [
        (crate::worker_profile::Profile::Lite, GIB / 2),
        (crate::worker_profile::Profile::Full, 2 * GIB),
    ] {
        service.profile = profile;
        let legacy = serde_json::to_value(&service).unwrap();
        assert!(legacy.get("shape").is_none());
        let restored: Service = serde_json::from_value(legacy).unwrap();
        assert_eq!(
            restored.limits(),
            Limits {
                memory_bytes: memory,
                cpus: 1
            }
        );
        service.shape = Some(Shape::Large);
        assert_eq!(service.limits(), Shape::Large.limits());
        assert_eq!(service.binding_snapshot().limits(), service.limits());
        service.resource.phase = Phase::Creating;
        let mut observed = inspection(&service, &"b".repeat(64));
        observed.memory = 8 * GIB;
        observed.cpu = 2_000_000_000;
        observed.pids = profile.service_pids();
        assert!(verify(&service, &observed).is_ok());
        observed.cpu = 1_000_000_000;
        assert!(verify(&service, &observed).is_err());
        service.shape = None;
    }
    assert!(serde_json::from_value::<Input>(json!({"command":"true","shape":"huge"})).is_err());
    assert!(serde_json::from_value::<Input>(json!({"command":"true","memory_bytes":u64::MAX})).is_err());
}

#[test]
fn five_default_workers_and_an_eight_gib_server_fit_the_pool() {
    for profile in [
        crate::worker_profile::Profile::Lite,
        crate::worker_profile::Profile::Full,
    ] {
        let (mut state, run, _, time) = fixture();
        for slot in 0..6 {
            admit_profile(
                &mut state,
                Request {
                    run: &run,
                    generation: "attempt-a",
                    nonce: &format!("service-{slot}"),
                },
                Input {
                    command: "sleep 30".to_owned().try_into().unwrap(),
                    shape: (slot == 5).then_some(Shape::Large),
                    memory_mb: None,
                    cpus: None,
                    gpu: None,
                    reservation: None,
                    lease_seconds: 60,
                    storage_limit_mb: None,
                },
                "node-a".to_owned().try_into().unwrap(),
                time,
                profile,
                |_| Ok(()),
            )
            .unwrap();
        }
        assert_eq!(status(&state.services)["capacity"]["reserved"]["cpus"], 7);
        assert_eq!(
            status(&state.services)["capacity"]["reserved"]["memory_bytes"],
            5 * profile.service_memory() + 8 * GIB
        );
    }
}

#[test]
fn concurrent_requests_cannot_oversubscribe_the_memory_pool() {
    let (state, run, _, time) = fixture();
    let shared = crate::store::Store::new(state);
    let jobs = (0..4)
        .map(|slot| {
            let shared = shared.clone();
            let run = run.clone();
            std::thread::spawn(move || {
                request(
                    &mut shared.guard().unwrap(),
                    &run,
                    time,
                    &format!("parallel-{slot}"),
                    Some(Shape::Large),
                )
                .is_ok()
            })
        })
        .collect::<Vec<_>>();
    assert_eq!(
        jobs.into_iter().map(|j| usize::from(j.join().unwrap())).sum::<usize>(),
        2
    );
    assert_eq!(
        status(&shared.guard().unwrap().services)["capacity"]["available"]["memory_bytes"],
        4 * GIB
    );
}

#[test]
#[ignore = "requires CONTROL_QA_SERVICE_IMAGE and local Linux Docker; isolated create/inspect probes, no models"]
fn live_docker_enforces_all_shapes_without_changing_image_capabilities() {
    let image = std::env::var("CONTROL_QA_SERVICE_IMAGE").unwrap();
    let profile = crate::worker_profile::Profile::inspect(crate::engine::isolation(), &image).unwrap();
    for shape in [Shape::Small, Shape::Medium, Shape::Large] {
        let (mut state, run, _, time) = fixture();
        request(&mut state, &run, time, "probe", Some(shape)).unwrap();
        let service = &mut state.services[0];
        service.resource.image = image.clone().try_into().unwrap();
        service.resource.owner.node = crate::test_support::unique("qa-shapes").try_into().unwrap();
        service.profile = profile;
        service.resource.phase = Phase::Creating;
        struct Cleanup {
            container: ContainerId,
            volume: String,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = crate::engine::query(&["rm", "-f", self.container.as_str()]);
                let _ = crate::engine::query(&["volume", "rm", &self.volume]);
            }
        }
        let container = create_container(crate::engine::isolation(), service).unwrap();
        let _cleanup = Cleanup {
            container: container.clone(),
            volume: workspace::Workspace::of(service).unwrap().name().to_owned(),
        };
        let inventory = inventory(crate::engine::isolation(), service.resource.owner.node.as_str()).unwrap();
        let observed = &inventory[container.as_str()];
        verify(service, observed).unwrap();
        assert_eq!(observed.memory, shape.limits().memory_bytes);
        assert_eq!(observed.cpu, shape.limits().cpus * 1_000_000_000);
        assert_eq!(observed.pids, service.pids_limit());
        assert_eq!(
            observed.pids,
            pids_limit(shape.limits().memory_bytes, profile, &Capacity::default())
        );
    }
}

#[test]
fn cpu_limits_oversubscribe_while_memory_stays_a_strict_sum() {
    let capacity = Capacity::default();
    let cpus = |cpus| Limits {
        memory_bytes: GIB,
        cpus,
    };
    assert!(
        admit_within(&[], cpus(12), &capacity).is_ok(),
        "CPU caps beyond the 8 physical CPUs are admitted"
    );
    assert!(admit_within(&[], cpus(16), &capacity).is_ok());
    assert!(
        admit_within(&[], cpus(17), &capacity)
            .unwrap_err()
            .to_string()
            .contains("x2 oversubscription")
    );
    assert!(
        admit_within(
            &[],
            Limits {
                memory_bytes: 21 * GIB,
                cpus: 1
            },
            &capacity
        )
        .is_err(),
        "memory is never oversubscribed"
    );
    let strict = Capacity {
        cpu_oversubscription: 1,
        ..capacity
    };
    assert!(admit_within(&[], cpus(9), &strict).is_err());
}

#[test]
fn node_settings_size_the_pool_and_invalid_values_keep_defaults() {
    let settings = |pairs: &'static [(&'static str, &'static str)]| {
        move |name: &str| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        }
    };
    assert_eq!(Capacity::from_settings(|_| None), Capacity::default());
    let sized = Capacity::from_settings(settings(&[
        ("service-memory-gib", "40\n"),
        ("service-cpus", "14"),
        ("service-cpu-oversubscription", "3"),
        ("service-gpu-devices", "nvidia:0, drm:renderD128, invalid, nvidia:all"),
    ]));
    assert_eq!(
        sized,
        Capacity {
            memory_bytes: 40 * GIB,
            cpus: 14,
            cpu_oversubscription: 3,
            gpu_devices: vec!["drm:renderD128".into(), "nvidia:0".into()],
            ..Capacity::default()
        }
    );
    assert_eq!(sized.admitted_cpus(), 42);
    let invalid = Capacity::from_settings(settings(&[
        ("service-memory-gib", "0"),
        ("service-cpus", "many"),
        ("service-cpu-oversubscription", "100"),
    ]));
    assert_eq!(invalid, Capacity::default());
}

#[test]
fn process_limits_scale_with_memory_between_profile_floor_and_ceiling() {
    use crate::worker_profile::Profile::{Full, Lite};
    let capacity = Capacity::default();
    // Floor: the profile default never shrinks.
    assert_eq!(pids_limit(Lite.service_memory(), Lite, &capacity), 64);
    assert_eq!(pids_limit(Full.service_memory(), Full, &capacity), 128);
    assert_eq!(pids_limit(GIB, Full, &capacity), 128);
    // Scaling: 64 per GiB, so small keeps 128 and large gets 512.
    assert_eq!(pids_limit(Shape::Small.limits().memory_bytes, Lite, &capacity), 128);
    assert_eq!(pids_limit(Shape::Medium.limits().memory_bytes, Lite, &capacity), 256);
    assert_eq!(pids_limit(Shape::Large.limits().memory_bytes, Full, &capacity), 512);
    // Ceiling: large memory and extreme inputs stop at pids_max.
    assert_eq!(pids_limit(64 * GIB, Full, &capacity), 1024);
    assert_eq!(
        pids_limit(
            u64::MAX,
            Full,
            &Capacity {
                pids_per_gib: 4096,
                ..capacity.clone()
            }
        ),
        1024
    );
    // The floor wins over a low scale.
    assert_eq!(
        pids_limit(
            8 * GIB,
            Full,
            &Capacity {
                pids_per_gib: 1,
                ..capacity
            }
        ),
        128
    );
}

#[test]
fn node_settings_override_process_scale_and_ceiling() {
    let settings = |pairs: &'static [(&'static str, &'static str)]| {
        move |name: &str| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        }
    };
    let sized = Capacity::from_settings(settings(&[
        ("service-pids-per-gib", "256"),
        ("service-pids-max", "1536\n"),
    ]));
    assert_eq!((sized.pids_per_gib, sized.pids_max), (256, 1536));
    assert_eq!(pids_limit(4 * GIB, crate::worker_profile::Profile::Lite, &sized), 1024);
    assert_eq!(pids_limit(8 * GIB, crate::worker_profile::Profile::Lite, &sized), 1536);
    let invalid = Capacity::from_settings(settings(&[("service-pids-per-gib", "0"), ("service-pids-max", "64")]));
    assert_eq!(
        invalid,
        Capacity::default(),
        "a ceiling below the Full floor is rejected"
    );
}

#[test]
fn admission_captures_process_limit_and_create_and_verify_share_it() {
    let (mut state, run, _, time) = fixture();
    request(&mut state, &run, time, "large", Some(Shape::Large)).unwrap();
    let service = &mut state.services[0];
    assert_eq!(service.pids_limit, Some(512));
    assert_eq!(service.summary()["pids_limit"], 512);
    assert_eq!(service.binding_snapshot().pids_limit(), 512);
    service.resource.phase = Phase::Creating;
    let mut observed = inspection(service, &"b".repeat(64));
    observed.memory = 8 * GIB;
    observed.cpu = 2_000_000_000;
    assert_eq!(observed.pids, 512);
    assert!(verify(service, &observed).is_ok());
    observed.pids = 128;
    assert!(
        verify(service, &observed).is_err(),
        "a container with a different limit is not this service"
    );
    // The captured value survives restart and is independent of later settings.
    let restored: Service = serde_json::from_value(serde_json::to_value(&*service).unwrap()).unwrap();
    assert_eq!(restored.pids_limit(), 512);
}

#[test]
fn drift_check_accepts_live_services_created_under_the_profile_rule() {
    let (mut state, run, _, time) = fixture();
    request(&mut state, &run, time, "legacy", Some(Shape::Large)).unwrap();
    let service = &mut state.services[0];
    service.profile = crate::worker_profile::Profile::Full;
    // Serialized before this change: no `pids_limit` field.
    let mut legacy = serde_json::to_value(&*service).unwrap();
    legacy.as_object_mut().unwrap().remove("pids_limit");
    let mut legacy: Service = serde_json::from_value(legacy).unwrap();
    assert_eq!(legacy.pids_limit, None);
    legacy.resource.phase = Phase::Running(ContainerId::try_from("c".repeat(64)).unwrap());
    let mut observed = inspection(&legacy, &"c".repeat(64));
    observed.status = "running".into();
    observed.memory = 8 * GIB;
    observed.cpu = 2_000_000_000;
    observed.readonly = legacy.readonly_root();
    observed.tmpfs = tmpfs(&legacy);
    // The old rule gave every Full service 128, whatever its shape.
    assert_eq!(observed.pids, 128);
    assert!(
        verify(&legacy, &observed).is_ok(),
        "a live legacy service is not fenced by the new formula"
    );
    assert!(
        serde_json::to_value(&legacy).unwrap().get("pids_limit").is_none(),
        "legacy records are not rewritten"
    );
    observed.pids = 512;
    assert!(verify(&legacy, &observed).is_err());
}

#[test]
fn tiny_shape_defaults_to_spot_keeps_hard_caps_and_packs_densely() {
    use crate::worker_profile::Profile::{Full, Lite};
    let (mut state, run, _, time) = fixture();
    assert_eq!(
        Shape::Tiny.limits(),
        Limits {
            memory_bytes: 256 * MIB,
            cpus: 1,
        }
    );
    assert_eq!(Shape::Tiny.default_reservation(), Reservation::Spot);
    assert_eq!(Shape::Small.default_reservation(), Reservation::Reserved);
    assert_eq!(
        pids_limit(Shape::Tiny.limits().memory_bytes, Lite, &Capacity::default()),
        64
    );
    assert_eq!(
        pids_limit(Shape::Tiny.limits().memory_bytes, Full, &Capacity::default()),
        128
    );

    // 40 tiny spot services easily fit inside the default 20 GiB / 8x2 CPU node budget
    // (40 * 64 MiB = 2.5 GiB reserved memory, 0 reserved CPUs), while each container
    // still keeps its hard 256 MiB / 1 CPU cgroup cap.
    for slot in 0..40 {
        let out = request(&mut state, &run, time, &format!("tiny-{slot}"), Some(Shape::Tiny)).unwrap();
        assert_eq!(out["shape"], "tiny");
        assert_eq!(out["reservation"], "spot");
        assert_eq!(out["limits"]["memory_bytes"], 256 * MIB);
        assert_eq!(out["limits"]["cpus"], 1);
    }
    let cap = &status(&state.services)["capacity"];
    assert_eq!(cap["reserved"]["memory_bytes"], 40 * 64 * MIB);
    assert_eq!(cap["reserved"]["cpus"], 0);

    // Hard container limits are still enforced by Docker create/verify.
    let service = &mut state.services[0];
    assert_eq!(service.limits(), Shape::Tiny.limits());
    service.resource.phase = Phase::Creating;
    let mut observed = inspection(service, &"d".repeat(64));
    observed.memory = 256 * MIB;
    observed.cpu = 1_000_000_000;
    observed.pids = 64;
    assert!(verify(service, &observed).is_ok());
    observed.memory = 512 * MIB;
    assert!(verify(service, &observed).is_err());

    // Persisting and reloading preserves spot reservation.
    let restored: State = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    assert_eq!(status(&restored.services), status(&state.services));
}

#[test]
fn explicit_spot_and_reserved_overrides_charge_expected_weights_and_reject_mismatched_retries() {
    let (mut state, run, _, time) = fixture();
    // Explicit spot on Small: hard 2 GiB / 1 CPU cap, 512 MiB / 0 CPU budget weight.
    let spot_small = request_tiered(
        &mut state,
        &run,
        time,
        "spot-small",
        Some(Shape::Small),
        Some(Reservation::Spot),
    )
    .unwrap();
    assert_eq!(spot_small["reservation"], "spot");
    assert_eq!(spot_small["limits"]["memory_bytes"], 2 * GIB);
    assert_eq!(
        status(&state.services)["capacity"]["reserved"]["memory_bytes"],
        512 * MIB
    );
    assert_eq!(status(&state.services)["capacity"]["reserved"]["cpus"], 0);

    // Reusing the same nonce with a different reservation tier is rejected.
    assert!(
        request_tiered(
            &mut state,
            &run,
            time,
            "spot-small",
            Some(Shape::Small),
            Some(Reservation::Reserved),
        )
        .is_err()
    );

    // Explicit reserved on Tiny: charges full 256 MiB / 1 CPU against the budget.
    let reserved_tiny = request_tiered(
        &mut state,
        &run,
        time,
        "reserved-tiny",
        Some(Shape::Tiny),
        Some(Reservation::Reserved),
    )
    .unwrap();
    assert_eq!(reserved_tiny["reservation"], "reserved");
    assert_eq!(
        status(&state.services)["capacity"]["reserved"]["memory_bytes"],
        512 * MIB + 256 * MIB
    );
    assert_eq!(status(&state.services)["capacity"]["reserved"]["cpus"], 1);
}

#[test]
fn dynamic_reservation_uses_zero_budget_enforces_tiny_hard_cap_and_concurrency_limit() {
    let (mut state, run, _, time) = fixture();
    // Fill the entire 20 GiB reserved pool first (8 + 8 + 4 GiB).
    request(&mut state, &run, time, "big-1", Some(Shape::Large)).unwrap();
    request(&mut state, &run, time, "big-2", Some(Shape::Large)).unwrap();
    request(&mut state, &run, time, "big-3", Some(Shape::Medium)).unwrap();
    assert_eq!(status(&state.services)["capacity"]["available"]["memory_bytes"], 0);

    // Oversized or omitted shapes are refused fail-closed for Dynamic.
    for shape in [None, Some(Shape::Small), Some(Shape::Medium), Some(Shape::Large)] {
        let err = request_tiered(&mut state, &run, time, "bad-dyn", shape, Some(Reservation::Dynamic))
            .unwrap_err()
            .to_string();
        assert!(err.contains("shape \"tiny\""), "{shape:?}: {err}");
    }

    // Dynamic tiny services still admit with 0 budget weight even when the 20 GiB pool is full.
    for slot in 0..MAX_DYNAMIC_SERVICES {
        let out = request_tiered(
            &mut state,
            &run,
            time,
            &format!("dyn-{slot}"),
            Some(Shape::Tiny),
            Some(Reservation::Dynamic),
        )
        .unwrap();
        assert_eq!(out["shape"], "tiny");
        assert_eq!(out["reservation"], "dynamic");
        assert_eq!(out["limits"]["memory_bytes"], 256 * MIB);
        assert_eq!(out["limits"]["cpus"], 1);
    }
    let cap = &status(&state.services)["capacity"];
    assert_eq!(cap["reserved"]["memory_bytes"], 20 * GIB);
    assert_eq!(cap["dynamic"]["active"], MAX_DYNAMIC_SERVICES);
    assert_eq!(cap["dynamic"]["limit"], MAX_DYNAMIC_SERVICES);

    // Concurrency ceiling rejects the (MAX_DYNAMIC_SERVICES + 1)-th dynamic service.
    let overflow = request_tiered(
        &mut state,
        &run,
        time,
        "dyn-overflow",
        Some(Shape::Tiny),
        Some(Reservation::Dynamic),
    )
    .unwrap_err()
    .to_string();
    assert!(overflow.contains("Dynamic service limit reached"), "{overflow}");

    // Stopping one dynamic service frees a dynamic slot immediately.
    state.services[3].resource.phase = Phase::Stopped(StopReason::Requested);
    assert_eq!(
        status(&state.services)["capacity"]["dynamic"]["active"],
        MAX_DYNAMIC_SERVICES - 1
    );
    request_tiered(
        &mut state,
        &run,
        time,
        "dyn-replacement",
        Some(Shape::Tiny),
        Some(Reservation::Dynamic),
    )
    .unwrap();

    // Hard container limits are still enforced by Docker verify and survive serialization.
    let dyn_svc = &mut state.services[4];
    assert_eq!(dyn_svc.limits(), Shape::Tiny.limits());
    assert_eq!(
        dyn_svc.reservation_weight(),
        Limits {
            memory_bytes: 0,
            cpus: 0
        }
    );
    dyn_svc.resource.phase = Phase::Creating;
    let mut observed = inspection(dyn_svc, &"e".repeat(64));
    observed.memory = 256 * MIB;
    observed.cpu = 1_000_000_000;
    observed.pids = 64;
    assert!(verify(dyn_svc, &observed).is_ok());
    observed.memory = 512 * MIB;
    assert!(verify(dyn_svc, &observed).is_err());

    let restored: State = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    assert_eq!(status(&restored.services), status(&state.services));
}

#[test]
fn raw_memory_and_cpu_requests_enforce_bounds_and_reject_mixing_with_shape() {
    let (mut state, run, _, time) = fixture();
    let capacity = Capacity::default();
    let run_req = |state: &mut State, nonce: &str, shape, memory_mb, cpus| {
        super::super::admit_profile_with_capacity(
            state,
            Request {
                run: &run,
                generation: "attempt-a",
                nonce,
            },
            Input {
                command: "sleep 30".to_owned().try_into().unwrap(),
                shape,
                memory_mb,
                cpus,
                gpu: None,
                reservation: None,
                lease_seconds: 60,
                storage_limit_mb: None,
            },
            "node-a".to_owned().try_into().unwrap(),
            time,
            crate::worker_profile::Profile::Lite,
            &capacity,
            None,
            |_| Ok(()),
        )
    };
    // Mutually exclusive with shape.
    assert!(run_req(&mut state, "mix", Some(Shape::Small), Some(1024), None).is_err());
    // Below 64 MiB or above capacity or 0/excess CPUs are rejected.
    assert!(run_req(&mut state, "too-small", None, Some(32), None).is_err());
    assert!(run_req(&mut state, "too-big", None, Some(25 * 1024), None).is_err());
    assert!(run_req(&mut state, "zero-cpu", None, Some(512), Some(0)).is_err());
    assert!(run_req(&mut state, "excess-cpu", None, Some(512), Some(9)).is_err());

    // Valid raw request reserves exact bytes and CPUs and enforces Docker verify.
    let admitted = run_req(&mut state, "raw-ok", None, Some(1536), Some(3)).unwrap();
    assert_eq!(admitted["limits"]["memory_bytes"], 1536 * MIB);
    assert_eq!(admitted["limits"]["cpus"], 3);
    let svc = &mut state.services[0];
    svc.resource.phase = Phase::Creating;
    let mut obs = inspection(svc, &"a".repeat(64));
    obs.memory = 1536 * MIB;
    obs.cpu = 3_000_000_000;
    assert!(verify(svc, &obs).is_ok());
    obs.memory = 2048 * MIB;
    assert!(verify(svc, &obs).is_err());
}

#[test]
fn gpu_grants_require_allowlist_explicit_operator_approval_exclusive_lease_and_verify() {
    let (mut state, run, chat, time) = fixture();
    let gpu = control_isolation::GpuGrant::Nvidia {
        device_ids: vec!["0".into()],
    };
    let try_admit = |state: &mut State, nonce: &str, cap: &Capacity| {
        super::super::admit_profile_with_capacity(
            state,
            Request {
                run: &run,
                generation: "attempt-a",
                nonce,
            },
            Input {
                command: "sleep 30".to_owned().try_into().unwrap(),
                shape: Some(Shape::Small),
                memory_mb: None,
                cpus: None,
                gpu: Some(gpu.clone()),
                reservation: Some(Reservation::Reserved),
                lease_seconds: 60,
                storage_limit_mb: None,
            },
            "node-a".to_owned().try_into().unwrap(),
            time,
            crate::worker_profile::Profile::Lite,
            cap,
            None,
            |_| Ok(()),
        )
    };

    // 1. Default node capacity has no GPUs configured -> refused fail-closed without creating a gate.
    let unconfigured = try_admit(&mut state, "gpu-1", &Capacity::default())
        .unwrap_err()
        .to_string();
    assert!(unconfigured.contains("service-gpu-devices"), "{unconfigured}");
    assert!(state.grants.waiting().next().is_none());

    // 2. With nvidia:0 configured, first attempt stages an explicit Access::Gpu operator gate.
    let cap = Capacity {
        gpu_devices: vec!["nvidia:0".into(), "drm:renderD128".into()],
        ..Capacity::default()
    };
    let pending = try_admit(&mut state, "gpu-1", &cap).unwrap();
    assert_eq!(pending["requested"], true);
    assert_eq!(pending["gpu"], json!(["nvidia:0"]));
    let req_id = pending["request_id"].as_str().unwrap().to_owned();
    assert!(state.services.is_empty(), "unapproved GPU request reserves nothing");

    // 3. Operator approves the GPU grant.
    let (reply, approved) = crate::grants::decide(&mut state.grants, |c| c == chat, &req_id, true, time + 1).unwrap();
    assert!(reply.contains("GPU"), "{reply}");
    assert_eq!(
        approved,
        crate::grants::Approved::Gpu {
            chat: chat.clone(),
            devices: vec!["nvidia:0".into()],
        }
    );

    // 4. Retry now admits the service with the exact GPU grant and marks nvidia:0 in use.
    let admitted = try_admit(&mut state, "gpu-1", &cap).unwrap();
    assert_eq!(admitted["gpu"], json!({"vendor": "nvidia", "device_ids": ["0"]}));
    let st = status_with(&state.services, &cap);
    assert_eq!(st["capacity"]["gpu"]["in_use"], json!(["nvidia:0"]));
    assert_eq!(st["capacity"]["gpu"]["available"], json!(["drm:renderD128"]));

    // 5. Exclusive device accounting refuses a second live service requesting nvidia:0.
    let conflict = try_admit(&mut state, "gpu-2", &cap).unwrap_err().to_string();
    assert!(conflict.contains("already allocated"), "{conflict}");

    // 6. Rendered container spec and verify() enforce exact GPU devices and non-privileged isolation.
    let svc = &mut state.services[0];
    svc.resource.phase = Phase::Creating;
    let spec = container(svc, None);
    let rendered = control_isolation::Docker::create_arguments(&spec).unwrap();
    assert!(rendered.windows(2).any(|w| w == ["--gpus", "device=0"]));
    assert!(!rendered.iter().any(|w| w == "--privileged"));
    let mut obs = inspection(svc, &"f".repeat(64));
    obs.memory = Shape::Small.limits().memory_bytes;
    obs.cpu = Shape::Small.limits().cpus * 1_000_000_000;
    assert_eq!(obs.gpu_devices, vec!["nvidia:0".to_owned()]);
    assert!(verify(svc, &obs).is_ok());
    // Drift: extra or missing GPU device fails verify()!
    obs.gpu_devices = vec!["nvidia:0".into(), "nvidia:1".into()];
    assert!(verify(svc, &obs).is_err());
    obs.gpu_devices.clear();
    assert!(verify(svc, &obs).is_err());

    // 7. NVIDIA index/UUID alias exclusivity: nvidia:0 and nvidia:GPU-<uuid> map to the same physical GPU.
    let uuid = "GPU-11112222-3333-4444-5555-666677778888";
    let mixed_cap = Capacity {
        gpu_devices: vec!["nvidia:0".into(), format!("nvidia:{uuid}")],
        ..Capacity::default()
    };
    let uuid_grant = control_isolation::GpuGrant::Nvidia {
        device_ids: vec![uuid.into()],
    };
    // Without host inventory, mixing numeric indices and UUIDs fails closed.
    let no_inv_err = admit_gpu_within(&state.services, &uuid_grant, &mixed_cap, None)
        .unwrap_err()
        .to_string();
    assert!(no_inv_err.contains("without host GPU inventory"), "{no_inv_err}");
    // With host inventory mapping nvidia:0 -> GPU-1111..., requesting the UUID alias collides with live nvidia:0!
    let inventory = accelerators::AcceleratorInventory {
        probed_unix: time,
        devices: vec![accelerators::AcceleratorDevice {
            id: "nvidia:0".into(),
            vendor: "nvidia".into(),
            name: "NVIDIA RTX 4090".into(),
            uuid: Some(uuid.into()),
            memory_total_mib: Some(24564),
            memory_used_mib: Some(0),
            utilization_pct: Some(0),
            container_attachable: true,
        }],
        note: None,
    };
    let alias_conflict = admit_gpu_within(&state.services, &uuid_grant, &mixed_cap, Some(&inventory))
        .unwrap_err()
        .to_string();
    assert!(alias_conflict.contains("already allocated"), "{alias_conflict}");
    // A single grant referencing both nvidia:0 and its own UUID alias is also rejected.
    let self_alias = control_isolation::GpuGrant::Nvidia {
        device_ids: vec!["0".into(), uuid.into()],
    };
    let self_err = admit_gpu_within(&[], &self_alias, &mixed_cap, Some(&inventory))
        .unwrap_err()
        .to_string();
    assert!(self_err.contains("same physical device"), "{self_err}");
}
