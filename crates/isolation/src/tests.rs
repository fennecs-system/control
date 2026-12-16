use super::*;

/// Every field rendered, in the backend's one order and spelling.
#[test]
fn a_full_spec_renders_one_exact_vector() {
    let owner = User { uid: 501, gid: 20 };
    let spec = RunSpec {
        name: "control-run-1".into(),
        image: "sha256:img".into(),
        entrypoint: Some("/bin/bash".into()),
        user: Some(owner),
        workdir: Some("/workspace".into()),
        limits: Limits {
            pids: Some(256),
            memory: Some(Size::Gib(2)),
            memory_swap: Some(Size::Mib(2048)),
            cpus: Some(2),
            file_size: None,
            gpu: None,
        },
        seccomp: Some("/policy.json".into()),
        proc: Proc::Unmasked,
        network: Network::None,
        logs: Logs::Local {
            max_size: Size::Mib(1),
            max_files: 2,
        },
        input: Input::Terminal,
        ..RunSpec::default()
    }
    .label("dev.control.node", "n")
    .env("HOME", "/home/agent")
    .tmpfs(Tmpfs::new("/home/agent", Size::Mib(64)).owned(owner))
    .tmpfs(Tmpfs {
        exec: Exec::Deny,
        nodev: true,
        mode: Some(0o1777),
        ..Tmpfs::new("/tmp", Size::Gib(1))
    })
    .bind("/w", "/workspace", Access::ReadWrite)
    .secret("codex", "/a.json", "/home/agent/a.json", Access::ReadOnly)
    .args(["-c", "true"]);
    let spec = RunSpec {
        mounts: [
            spec.mounts.clone(),
            vec![Mount {
                source: Source::Volume("vol".into()),
                target: "/data".into(),
                access: Access::ReadOnly,
            }],
        ]
        .concat(),
        ..spec
    };
    let expected = [
        "run",
        "--interactive",
        "--tty",
        "--rm",
        "--pull=never",
        "--name",
        "control-run-1",
        "--label",
        "dev.control.node=n",
        "--network=none",
        "--user",
        "501:20",
        "--read-only",
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges",
        "--security-opt",
        "seccomp=/policy.json",
        "--security-opt=systempaths=unconfined",
        "--pids-limit=256",
        "--memory=2g",
        "--memory-swap=2048m",
        "--cpus=2",
        "--log-driver=local",
        "--log-opt=max-size=1m",
        "--log-opt=max-file=2",
        "--tmpfs",
        "/home/agent:rw,nosuid,uid=501,gid=20,size=64m",
        "--tmpfs",
        "/tmp:rw,noexec,nosuid,nodev,mode=1777,size=1g",
        "--mount",
        "type=bind,src=/w,dst=/workspace",
        "--mount",
        "type=volume,source=vol,target=/data,readonly",
        "--mount",
        "type=bind,src=/a.json,dst=/home/agent/a.json,readonly",
        "--workdir",
        "/workspace",
        "--env",
        "HOME=/home/agent",
        "--entrypoint=/bin/bash",
        "sha256:img",
        "-c",
        "true",
    ];
    assert_eq!(Docker::run_arguments(&spec).unwrap(), expected);
}

#[test]
fn the_smallest_spec_is_still_confined_and_removed() {
    let spec = RunSpec {
        name: "n".into(),
        image: "i".into(),
        root: Access::ReadWrite,
        ..RunSpec::default()
    };
    assert_eq!(
        Docker::run_arguments(&spec).unwrap(),
        [
            "run",
            "--rm",
            "--pull=never",
            "--name",
            "n",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "i"
        ]
    );
    assert!(
        Docker::run_arguments(&RunSpec::default())
            .unwrap()
            .contains(&"--read-only".to_owned())
    );
}

#[test]
fn unsafe_host_paths_are_refused() {
    for source in ["relative", "/with,comma", "/with\nnewline"] {
        assert!(
            Docker::run_arguments(&RunSpec::default().bind(source, "/workspace", Access::ReadOnly)).is_err(),
            "{source:?}"
        );
        assert!(
            Docker::run_arguments(&RunSpec::default().secret("s", source, "/s", Access::ReadOnly)).is_err(),
            "{source:?}"
        );
    }
    let seccomp = RunSpec {
        seccomp: Some("relative.json".into()),
        ..RunSpec::default()
    };
    assert!(Docker::run_arguments(&seccomp).is_err());
}

#[test]
fn a_writable_secret_is_mounted_writable() {
    let spec = RunSpec::default().secret("token", "/t", "/home/agent/t", Access::ReadWrite);
    assert!(
        Docker::run_arguments(&spec)
            .unwrap()
            .contains(&"type=bind,src=/t,dst=/home/agent/t".to_owned())
    );
}

/// A private tmpfs closes the mount point to every uid but its owner.
#[test]
fn a_private_tmpfs_is_owned_and_mode_0700() {
    let owner = User { uid: 501, gid: 20 };
    assert_eq!(
        docker::tmpfs(&Tmpfs::new("/home/agent", Size::Mib(64)).private(owner)),
        "/home/agent:rw,nosuid,mode=700,uid=501,gid=20,size=64m"
    );
}

#[test]
fn gpu_grants_render_exact_non_privileged_flags_and_reject_unsafe_inputs() {
    let single_nvidia = RunSpec {
        name: "gpu-single".into(),
        image: "img".into(),
        limits: Limits {
            gpu: Some(GpuGrant::Nvidia {
                device_ids: vec!["0".into()],
            }),
            ..Limits::default()
        },
        ..RunSpec::default()
    };
    let single_args = Docker::create_arguments(&single_nvidia).unwrap();
    assert!(single_args.windows(2).any(|w| w == ["--gpus", "device=0"]));

    let full_uuid = "GPU-1234abcd-5678-90ab-cdef-1234567890ab";
    let nvidia = RunSpec {
        name: "gpu-svc".into(),
        image: "img".into(),
        limits: Limits {
            gpu: Some(GpuGrant::Nvidia {
                device_ids: vec!["0".into(), full_uuid.into()],
            }),
            ..Limits::default()
        },
        ..RunSpec::default()
    };
    let args = Docker::create_arguments(&nvidia).unwrap();
    assert!(
        args.windows(2)
            .any(|w| w == ["--gpus", &format!("\"device=0,{full_uuid}\"")])
    );
    assert!(args.contains(&"--cap-drop=ALL".to_owned()));
    assert!(args.contains(&"--security-opt=no-new-privileges".to_owned()));
    assert!(
        !args
            .iter()
            .any(|a| a.contains("privileged") && a != "--security-opt=no-new-privileges")
    );

    let drm = RunSpec {
        name: "drm-svc".into(),
        image: "img".into(),
        limits: Limits {
            gpu: Some(GpuGrant::DrmRender {
                render_nodes: vec![128, 129],
            }),
            ..Limits::default()
        },
        ..RunSpec::default()
    };
    let drm_args = Docker::create_arguments(&drm).unwrap();
    assert!(
        drm_args
            .windows(2)
            .any(|w| w == ["--device", "/dev/dri/renderD128:/dev/dri/renderD128:rw"])
    );
    assert!(
        drm_args
            .windows(2)
            .any(|w| w == ["--device", "/dev/dri/renderD129:/dev/dri/renderD129:rw"])
    );

    // Reject wildcard "all", traversal, empty lists, duplicates, and out-of-range DRM nodes.
    for bad in [
        GpuGrant::Nvidia { device_ids: vec![] },
        GpuGrant::Nvidia {
            device_ids: vec!["all".into()],
        },
        GpuGrant::Nvidia {
            device_ids: vec!["0".into(), "0".into()],
        },
        GpuGrant::Nvidia {
            device_ids: vec!["0,1".into()],
        },
        GpuGrant::Nvidia {
            device_ids: vec!["00".into()],
        },
        GpuGrant::Nvidia {
            device_ids: vec!["GPU-1234abcd".into()],
        },
        GpuGrant::Nvidia {
            device_ids: vec!["GPU-1234ABCD-5678-90AB-CDEF-1234567890AB".into()],
        },
        GpuGrant::DrmRender { render_nodes: vec![] },
        GpuGrant::DrmRender { render_nodes: vec![0] },
        GpuGrant::DrmRender {
            render_nodes: vec![256],
        },
        GpuGrant::DrmRender {
            render_nodes: vec![128, 128],
        },
    ] {
        let spec = RunSpec {
            limits: Limits {
                gpu: Some(bad),
                ..Limits::default()
            },
            ..RunSpec::default()
        };
        assert!(Docker::create_arguments(&spec).is_err());
    }
}

#[test]
fn ephemeral_tmp_routes_temp_and_xdg_scratch_without_touching_home_or_config() {
    let spec = RunSpec {
        name: "tmp-check".into(),
        image: "img".into(),
        ..RunSpec::default()
    }
    .env("HOME", "/home/agent")
    .ephemeral_tmp();
    let args = Docker::run_arguments(&spec).unwrap();
    for expected in [
        "HOME=/home/agent",
        "TMPDIR=/tmp",
        "XDG_CACHE_HOME=/tmp/cache",
        "XDG_STATE_HOME=/tmp/state",
        "XDG_DATA_HOME=/tmp/data",
    ] {
        assert!(args.windows(2).any(|w| w == ["--env", expected]), "missing {expected}");
    }
    assert!(
        !args.iter().any(|arg| arg.starts_with("XDG_CONFIG_HOME=")),
        "XDG_CONFIG_HOME must stay unset so ADC/provider config paths stay intact"
    );
}
