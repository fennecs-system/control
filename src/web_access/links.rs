//! Short-lived handles to exact URLs observed by the broker. Never persisted.
use super::*;
use std::collections::VecDeque;
use std::sync::Mutex;

static LINKS: Mutex<VecDeque<Link>> = Mutex::new(VecDeque::new());
const TTL: Duration = Duration::from_secs(DEFAULT_LEASE_SECONDS);
const MAX_LINKS: usize = 4096;

pub(super) struct Link {
    id: String,
    run: String,
    generation: Option<String>,
    grant: String,
    source: Url,
    target: Url,
    created: Instant,
}

impl Link {
    pub(super) fn permits(&self, grant: &Grant, target: &Url) -> bool {
        grant.follow && grant.id == self.grant && target == &self.target && self.created.elapsed() < TTL
    }

    pub(super) fn source(&self) -> &Url {
        &self.source
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Follow {
    link: String,
}

pub(super) fn input(args: &Value, run: &str) -> io::Result<(Input, Option<Link>)> {
    if args.get("link").is_none() {
        let input =
            serde_json::from_value(args.clone()).map_err(|_| io::Error::other("Expected URL and optional capture"))?;
        return Ok((input, None));
    }
    let request: Follow = serde_json::from_value(args.clone()).map_err(|_| io::Error::other("Expected link only"))?;
    let mut links = LINKS.lock().map_err(|_| io::Error::other("Link store unavailable"))?;
    let link = links
        .iter()
        .position(|l| l.run == run && l.id == request.link)
        .and_then(|index| links.remove(index))
        .filter(|l| l.created.elapsed() < TTL)
        .ok_or_else(|| io::Error::other("Unknown, used or expired link"))?;
    let input = Input {
        url: link.target.to_string(),
        capture: false,
    };
    Ok((input, Some(link)))
}

pub(super) fn authorize(
    link: &Link,
    state: &State,
    run: &str,
    target: &Url,
    chat: &str,
    actor: &Actor,
) -> io::Result<()> {
    let generation = state
        .runtime
        .runs
        .get(run)
        .and_then(|r| r.attempts.last())
        .and_then(|a| a.workspace_id.as_ref());
    if generation == link.generation.as_ref()
        && state.chats.iter().any(|c| c.id == chat && &c.actor == actor)
        && state
            .web_grants
            .iter()
            .any(|g| link.permits(g, target) && g.permits(chat, actor, link.source(), now()))
    {
        return Ok(());
    }
    Err(io::Error::other("Link scope changed or expired"))
}

pub(super) fn issue(result: &mut Value, run: &str, generation: Option<String>, grant: &str, source: Url) {
    let Some(items) = result["links"].as_array_mut() else {
        return;
    };
    let Ok(mut links) = LINKS.lock() else {
        return;
    };
    links.retain(|l| l.created.elapsed() < TTL);
    for item in items.iter_mut().take(50) {
        let Some(target) = item["url"].as_str().and_then(|s| checked_url(s).ok()) else {
            continue;
        };
        if target.scheme() != "https" || target.port().is_some() || checked_public_origin(&target).is_err() {
            continue;
        }
        if links.len() >= MAX_LINKS {
            links.pop_front();
        }
        let id = format!("link-{}", crate::ids::stamp());
        item["link"] = json!(id);
        links.push_back(Link {
            id,
            run: run.to_owned(),
            generation: generation.clone(),
            grant: grant.to_owned(),
            source: source.clone(),
            target,
            created: Instant::now(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_are_single_use_and_do_not_accept_a_destination_override() {
        let mut page = json!({"links":[{"url":"https://example.org/x"},{"url":"https://127.0.0.1/"}]});
        let source = checked_url("https://example.com").unwrap();
        issue(&mut page, "test-run", None, "grant", source);
        assert!(page["links"][1].get("link").is_none());
        let id = &page["links"][0]["link"];
        let request = json!({"link":id});
        assert!(input(&request, "other").is_err());
        assert!(input(&json!({"link":id,"url":"https://example.net"}), "test-run").is_err());
        let (fetch, _) = input(&request, "test-run").unwrap();
        assert_eq!(fetch.url, "https://example.org/x");
        assert!(input(&request, "test-run").is_err());
    }
}
