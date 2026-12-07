//! Read-only progress for setup started by the macOS launcher.
use crate::server::routes::Response;
use control_http::Policy;

const PAGE: &str = "/desktop-setup";
const STATUS: &str = "/desktop-setup/status";
const PROVIDERS: &str = "/?view=providers";

pub(crate) fn http(method: &str, path: &str) -> Option<Response> {
    if method != "GET" {
        return None;
    }
    match path {
        "/desktop-setup/style.css" => Some(Response::of(
            "200 OK",
            "text/css",
            include_bytes!("../assets/desktop-setup.css"),
            "",
            Policy::Asset,
        )),
        PAGE | STATUS => Some(setup(path)),
        _ => None,
    }
}

fn setup(path: &str) -> Response {
    let status = crate::config::state("desktop-setup-status")
        .ok()
        .and_then(|path| control_config::read_regular(&path, 64, true).ok());
    let phase = match status.as_deref() {
        Some(b"starting-docker\n") => "starting-docker",
        Some(b"building\n") => "building",
        Some(b"failed\n") => "failed",
        _ => "ready",
    };
    if path == STATUS {
        return Response::of("200 OK", "text/plain", phase.as_bytes(), "", Policy::Restricted);
    }
    if phase == "ready" {
        return Response::of(
            "303 See Other",
            "text/plain",
            b"",
            &format!("Location: {PROVIDERS}\r\n"),
            Policy::Restricted,
        );
    }
    let page = include_str!("../assets/desktop-setup.html")
        .replace("{{phase}}", phase)
        .replace("{{status}}", STATUS)
        .replace("{{providers}}", PROVIDERS);
    let (page, policy) = if phase == "failed" {
        (page, Policy::Page)
    } else {
        (crate::web_assets::with_client(&page), Policy::Client)
    };
    Response::built("200 OK", "text/html; charset=utf-8", page.as_bytes(), "", policy)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    /// Verifies the setup logo's pulse traces the ⌘ continuously on its 8px pixel
    /// grid: visiting every pixel and passing straight through all four crossings.
    #[test]
    fn setup_logo_pulse_traces_unicursal_command_mark_straight_through_crossings() {
        let css = include_str!("../assets/desktop-setup.css");
        let pulse_rule = css
            .split(".setup-pulse {")
            .nth(2)
            .and_then(|rest| rest.split('}').next())
            .expect(".setup-pulse animation rule");
        let path = pulse_rule
            .split("offset-path: path(\"")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .expect("pulse offset-path");

        let tokens: Vec<&str> = path.split_whitespace().collect();
        let mut i = 0;
        let mut cur = (0i32, 0i32);
        let mut start = (0i32, 0i32);
        let mut steps: Vec<(i32, i32)> = Vec::new();
        while i < tokens.len() {
            match tokens[i] {
                "M" => {
                    let x: i32 = tokens[i + 1].parse().unwrap();
                    let y: i32 = tokens[i + 2].parse().unwrap();
                    cur = (x, y);
                    start = cur;
                    steps.push(cur);
                    i += 3;
                }
                "H" => {
                    let target: i32 = tokens[i + 1].parse().unwrap();
                    let delta = target - cur.0;
                    assert_ne!(delta, 0);
                    assert_eq!(delta % 8, 0, "H segment must align to 8px grid");
                    let dir = delta.signum();
                    while cur.0 != target {
                        cur.0 += dir * 8;
                        steps.push(cur);
                    }
                    i += 2;
                }
                "V" => {
                    let target: i32 = tokens[i + 1].parse().unwrap();
                    let delta = target - cur.1;
                    assert_ne!(delta, 0);
                    assert_eq!(delta % 8, 0, "V segment must align to 8px grid");
                    let dir = delta.signum();
                    while cur.1 != target {
                        cur.1 += dir * 8;
                        steps.push(cur);
                    }
                    i += 2;
                }
                "Z" => {
                    let dx = start.0 - cur.0;
                    let dy = start.1 - cur.1;
                    assert_eq!(dx % 8, 0, "Z horizontal closing delta must align to 8px grid");
                    assert_eq!(dy % 8, 0, "Z vertical closing delta must align to 8px grid");
                    let (sx, sy) = (dx.signum(), dy.signum());
                    assert_eq!(sx.abs() + sy.abs(), 1, "closing segment must be axis-aligned");
                    while cur != start {
                        cur.0 += sx * 8;
                        cur.1 += sy * 8;
                        steps.push(cur);
                    }
                    i += 1;
                }
                other => panic!("unexpected SVG path command {other:?}"),
            }
        }
        assert_eq!(steps.first(), steps.last(), "path must close cleanly");
        steps.pop();

        // 56 steps of 8px matches `steps(56, end)` in CSS.
        assert_eq!(steps.len(), 56);
        assert!(pulse_rule.contains("steps(56, end)"));

        // Verify `.setup-pixels` origin (top: 17px; left: 17px; 6x6px -> center at 20,20)
        // and confirm every pixel of `.setup-pixels` is visited.
        let pixels_rule = css
            .split(".setup-pixels {")
            .nth(1)
            .and_then(|rest| rest.split('}').next())
            .expect(".setup-pixels rule");
        assert!(pixels_rule.contains("top: 17px;") && pixels_rule.contains("left: 17px;"));
        let mut expected_pixels: HashSet<(i32, i32)> = HashSet::from([(20, 20)]);
        let shadow_block = pixels_rule
            .split("box-shadow:")
            .nth(1)
            .expect("box-shadow property")
            .split(';')
            .next()
            .expect("box-shadow end");
        for pair in shadow_block.split(',') {
            let parts: Vec<&str> = pair.split_whitespace().collect();
            let dx: i32 = parts[0].trim_end_matches("px").parse().unwrap();
            let dy: i32 = parts[1].trim_end_matches("px").parse().unwrap();
            expected_pixels.insert((20 + dx, 20 + dy));
        }
        let visited: HashSet<(i32, i32)> = steps.iter().copied().collect();
        assert_eq!(visited, expected_pixels);

        // At every one of the 4 crossings, the pulse passes straight through (no 90° turn).
        let crossings = [(36, 36), (84, 36), (84, 84), (36, 84)];
        for crossing in crossings {
            let mut passes = 0;
            for idx in 0..steps.len() {
                if steps[idx] == crossing {
                    let prev = steps[(idx + steps.len() - 1) % steps.len()];
                    let next = steps[(idx + 1) % steps.len()];
                    let d_in = (crossing.0 - prev.0, crossing.1 - prev.1);
                    let d_out = (next.0 - crossing.0, next.1 - crossing.1);
                    assert_eq!(d_in, d_out, "must go straight through crossing {crossing:?}");
                    passes += 1;
                }
            }
            assert_eq!(passes, 2, "crossing {crossing:?} must be traversed twice");
        }
    }
}
