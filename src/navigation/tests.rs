#[test]
fn picker_keeps_the_active_thread_and_links_to_history() {
    let mut state = crate::State::default();
    let mut ids = Vec::new();
    for _ in 0..25 {
        ids.push(crate::chat::create(&mut state));
    }
    let child = crate::chat::create(&mut state);
    state.chats.last_mut().unwrap().parent_chat = Some(ids[0].clone());
    let roots = crate::conversations::ordered(&state.chats)
        .iter()
        .filter(|entry| entry.depth == 0)
        .map(|entry| entry.session.id.clone())
        .collect::<Vec<_>>();
    let picker = super::Picker::of(&state.chats, &child).render();
    assert_eq!(
        picker.matches("href='/dm/").count(),
        11,
        "Ten parent threads plus their nested child"
    );
    assert!(picker.contains("href='/bots/history'"));
    assert!(picker.contains(&format!("data-chat-branch='{}' open", ids[0])));
    assert!(
        super::Picker::of(&state.chats, &ids[0])
            .render()
            .contains(&format!("data-chat-branch='{}' open", ids[0])),
        "The active parent's children must remain reachable"
    );
    assert_eq!(roots.len(), 25, "The child is nested, not a root");
    assert!(
        !picker.contains("conversation-meta"),
        "The compact picker does not need per-turn metadata"
    );
}
#[test]
fn manage_routes_preserve_section_navigation_and_global_context() {
    let state = crate::State::default();
    for (view, label) in super::MANAGE {
        let html = crate::render(&state, view, "research", "");
        assert!(html.contains("href='/?view=manage' aria-current='location'"));
        assert!(html.contains("class=\"body-grid with-section-nav\""));
        let (shell, mobile_menu) = html
            .split_once("id=\"workspace-menu\" role=\"dialog\" aria-label=\"Workspace menu\" popover")
            .unwrap();
        let href = super::manage_href(view);
        for layout in [shell, mobile_menu] {
            assert_eq!(layout.matches("aria-label='Manage'").count(), 1);
            assert!(layout.contains(&format!("href='{href}' aria-current='page'>{label}</a>")));
        }
        assert!(!html.contains("nav-more"));
    }
    let entry = crate::render(&state, "manage", "none", "");
    assert!(entry.contains("href='/?view=nodes' aria-current='page'"));
    for view in ["hub", "knowledge-page", "lens-page", "rooms", "monitor"] {
        let html = crate::render(&state, view, "engineering", "");
        assert!(!html.contains("class='section-navigation'"));
        assert!(!html.contains("nav-more"));
    }
    assert!(super::primary("knowledge-page").contains("href='/knowledge' aria-current='page'"));
    let chat = crate::render(&state, "session-list", "none", "");
    let landing = crate::chat::landing(&state, "none", None);
    assert!(!landing.contains("<details class='conversation-toggle"));
    assert!(!landing.contains("conversation-heading"));
    assert!(chat.contains("chat-workspace"));
    assert!(chat.contains("class='sidebar-new-dm' href='/dms?new=1' aria-current='page'"));
    assert!(chat.contains(
        "<span class=\"header-context\"><a href='/dms'>DM</a><span class='slash' aria-hidden='true'>/</span><span>New DM</span></span>"
    ));
    assert!(!super::primary("session-list").contains("href='/dms'"));
}
#[test]
fn navigation_shows_dna_and_moves_dms_to_sidebar_section() {
    let nav = super::primary("session");
    assert!(!nav.contains("href='/dms'"));
    assert!(nav.contains("<a href='/dna'><span aria-hidden='true'>◈</span><span>DNA</span></a>"));
    assert!(
        super::primary("lens-page")
            .contains("<a href='/dna' aria-current='page'><span aria-hidden='true'>◈</span><span>DNA</span></a>")
    );
    assert!(!nav.contains("<span>Lenses</span>") && !nav.contains("<span>Chat</span>"));
    let page = crate::render(
        &crate::State::default(),
        "lens-page",
        "none",
        &crate::lens_library::render(
            crate::lens_library::Sources::of(&crate::State::default()),
            "",
            None,
            None,
            false,
        ),
    );
    assert!(page.contains("<h2>DNA</h2>") && page.contains("＋ New gene"));
}
#[test]
fn sidebar_puts_tools_before_dna_and_has_no_overview() {
    let nav = super::primary("monitor");
    let at = |label: &str| {
        nav.find(&format!("<span>{label}</span>"))
            .unwrap_or_else(|| panic!("{label} missing"))
    };
    assert!(
        at("Rooms") < at("Tools")
            && at("Tools") < at("DNA")
            && at("DNA") < at("Personas")
            && at("Personas") < at("Usage")
    );
    assert!(!nav.contains("Overview") && !nav.contains("href='/'"), "{nav}");
    assert_eq!(nav.matches("<a href=").count(), 8);
}
#[test]
fn landing_is_a_new_dm() {
    let mut state = crate::State::default();
    crate::chat::create(&mut state);
    let response = crate::session_http::handle(&mut state, "GET", "/dms?new=1", "none", "", &[])
        .unwrap()
        .into_bytes();
    let landing = String::from_utf8(response).unwrap();
    assert!(
        landing.contains(
            "<span class=\"header-context\"><a href='/dms'>DM</a><span class='slash' aria-hidden='true'>/</span><span>New DM</span></span>"
        ) && landing.contains("id='chat-list-new'")
    );
    assert!(
        landing.contains("class='sidebar-new-dm' href='/dms?new=1' aria-current='page'"),
        "The sidebar keeps + New DM active beside the composer"
    );
    assert!(
        !landing.contains("<details class='conversation-toggle"),
        "Redundant DM picker button must not appear on the New DM page"
    );
    for view in ["monitor", "hub", "no-such-view"] {
        let usage = crate::render(&state, view, "none", "general");
        assert!(
            usage.contains("<h2>Usage</h2>") && usage.contains("<b>1</b><span>DMS</span>"),
            "{view}"
        );
        assert!(usage.contains("<span>GENES</span>") && usage.contains("<span>RUNS</span>"));
    }
    let (page, _) = crate::public_page(&state, &crate::fields("view=history"), "none");
    assert!(
        page.contains("<h2>Usage</h2>"),
        "Internal views from a query fall back to Usage"
    );
}

#[test]
fn breadcrumbs_and_integration_subpages_stay_consistent_and_clickable() {
    assert_eq!(super::heading("agents"), "<span>Bots</span>");
    assert_eq!(super::heading("session"), "<span>DM</span>");
    assert_eq!(
        super::heading("session-list"),
        "<a href='/dms'>DM</a><span class='slash' aria-hidden='true'>/</span><span>New DM</span>"
    );
    assert_eq!(
        super::dm_heading("Ebony"),
        "<a href='/dms'>DM</a><span class='slash' aria-hidden='true'>/</span><span>Ebony</span>"
    );
    let escaped = super::dm_heading("<script>&'\"");
    assert!(
        escaped.starts_with("<a href='/dms'>DM</a><span class='slash' aria-hidden='true'>/</span><span>")
            && !escaped.contains("<script>")
            && escaped.contains("&lt;script&gt;&amp;"),
        "DM breadcrumb title must be HTML-escaped: {escaped}"
    );
    for (section, label) in [
        (super::DmSubpage::Stats, "Stats"),
        (super::DmSubpage::Memory, "Memory Tree"),
        (super::DmSubpage::Artifacts, "Artifacts"),
        (super::DmSubpage::Context, "Context"),
    ] {
        assert_eq!(
            super::dm_subpage_heading("c-100-0", "Ebony", section),
            format!(
                "<a href='/dms'>DM</a><span class='slash' aria-hidden='true'>/</span><a class='header-context-dm' href='/dm/c-100-0'>Ebony</a><span class='slash' aria-hidden='true'>/</span><span>{label}</span>"
            )
        );
    }
    let escaped_subpage = super::dm_subpage_heading("c-'\"<1>", "<script>&'\"", super::DmSubpage::Stats);
    assert!(
        !escaped_subpage.contains("<script>")
            && escaped_subpage.contains("class='header-context-dm' href='/dm/c-&#39;&quot;&lt;1&gt;'")
            && escaped_subpage.contains("&lt;script&gt;&amp;&#39;&quot;</a>")
            && escaped_subpage.ends_with("<span>Stats</span>"),
        "DM subpage breadcrumb must HTML-escape both chat_id and title: {escaped_subpage}"
    );
    let nav_css = include_str!("../../assets/navigation.css");
    assert!(
        nav_css.contains(
            ".header-context a.header-context-dm{flex:0 1 auto;min-width:0;overflow:hidden;text-overflow:ellipsis}"
        ),
        "DM title link in subpage breadcrumb must truncate before clipping the section label"
    );
    assert!(
        nav_css.contains(
            ".header-context:has(.header-context-dm)>span:last-child{flex-shrink:0;overflow:visible;text-overflow:clip}"
        ),
        "Current DM subpage section label must stay unclipped"
    );
    assert!(
        nav_css.contains(".session-view .header-context,.header-context:has(.header-context-dm){display:inline-flex}"),
        "DM subpage breadcrumb must stay visible on mobile viewports"
    );
    assert_eq!(
        super::heading("artifact-page"),
        "<a href='/dms'>DM</a><span class='slash' aria-hidden='true'>/</span><span>Artifacts</span>"
    );
    assert_eq!(
        super::heading("factory"),
        "<a href='/?view=agents'>Bots</a><span class='slash' aria-hidden='true'>/</span><span>Factory</span>"
    );
    assert_eq!(
        super::heading("history"),
        "<a href='/?view=agents'>Bots</a><span class='slash' aria-hidden='true'>/</span><span>History</span>"
    );
    assert_eq!(
        super::heading("nodes"),
        "<a href='/?view=manage'>Manage</a><span class='slash' aria-hidden='true'>/</span><span>Nodes</span>"
    );
    assert_eq!(
        super::heading("integrations-discord"),
        "<a href='/?view=manage'>Manage</a><span class='slash' aria-hidden='true'>/</span><a href='/?view=integrations'>Integrations</a><span class='slash' aria-hidden='true'>/</span><span>Discord</span>"
    );
    assert_eq!(
        super::heading("integrations-google-docs"),
        "<a href='/?view=manage'>Manage</a><span class='slash' aria-hidden='true'>/</span><a href='/?view=integrations'>Integrations</a><span class='slash' aria-hidden='true'>/</span><a href='/google'>Google</a><span class='slash' aria-hidden='true'>/</span><span>Documents</span>"
    );
    assert!(super::primary("factory").contains("href='/?view=agents' aria-current='page'"));
    for view in [
        "integrations-discord",
        "integrations-github",
        "integrations-google",
        "integrations-google-docs",
    ] {
        assert!(super::managed(view), "{view}");
        assert!(super::primary(view).contains("href='/?view=manage' aria-current='location'"));
        assert!(super::secondary(view).contains("href='/?view=integrations' aria-current='location'>Integrations</a>"));
    }
    let nodes = crate::render(&crate::State::default(), "nodes", "none", "");
    assert!(nodes.contains("control.local") && nodes.contains("This machine"));
    assert!(!nodes.contains("NODES · PLANNED") && !nodes.contains("forge.tailnet"));
    let permissions = crate::render(&crate::State::default(), "authority", "none", "");
    assert!(permissions.contains("<nav class='tabs' aria-label='Permissions'>"));
    assert!(!permissions.contains("authority-tabs"));
}

#[test]
fn sidebar_dms_prioritizes_attention_then_running_then_recent_and_keeps_active_visible() {
    let mut state = crate::State::default();
    let mut ids = Vec::new();
    for index in 0..12 {
        let id = crate::chat::create(&mut state);
        state.chats.last_mut().unwrap().name = Some(format!("Chat {index:02}"));
        ids.push(id);
    }
    // Oldest idle DM (ids[0]): active via a child subagent DM.
    let child_of_oldest = crate::chat::create(&mut state);
    state.chats.last_mut().unwrap().parent_chat = Some(ids[0].clone());
    state.chats.last_mut().unwrap().name = Some("Oldest child".into());
    // ids[2]: running via a child subagent DM.
    let child_running = crate::chat::create(&mut state);
    state.chats.last_mut().unwrap().parent_chat = Some(ids[2].clone());
    crate::chat::send(&mut state, &child_running, "Work in child", "test").unwrap();
    // ids[1]: both needs attention (pending folder) AND running (send first, so ids[3] stays newer).
    state.chats[1].project = Some(crate::projects::Project {
        request: "/tmp/demo".into(),
        path: "/tmp/demo".into(),
        name: "demo".into(),
        pending: true,
        ..Default::default()
    });
    crate::chat::send(&mut state, &ids[1], "Active with pending folder", "test").unwrap();
    // ids[3]: newer attention-only root (pending folder via child).
    state.chats[3].activity_order = state.chats[1].activity_order + 1;
    let _child_attention = crate::chat::create(&mut state);
    state.chats.last_mut().unwrap().parent_chat = Some(ids[3].clone());
    state.chats.last_mut().unwrap().project = Some(crate::projects::Project {
        request: "/tmp/child".into(),
        path: "/tmp/child".into(),
        name: "child".into(),
        pending: true,
        ..Default::default()
    });

    let rendered = super::SidebarDms::of(&state, &child_of_oldest).render();
    assert_eq!(
        rendered.matches("<li>").count(),
        super::RECENT_LIMIT,
        "Fills up to RECENT_LIMIT (8) root DMs when fewer than 8 are active"
    );
    assert!(
        rendered.contains("<a class='sidebar-dms-all' href='/bots/history'>View all DMs</a>"),
        "Shows View all DMs button when more root DMs exist"
    );
    // Ordering: Attention (ids[3] newer than ids[1]) -> Running (ids[2]) -> newest idle -> active older root (ids[0]).
    let pos = |id: &str| {
        rendered
            .find(&format!("href='/dm/{id}'"))
            .unwrap_or_else(|| panic!("missing {id} in {rendered}"))
    };
    assert!(pos(&ids[3]) < pos(&ids[1]), "Attention DMs ordered newest-first");
    assert!(pos(&ids[1]) < pos(&ids[2]), "Attention DMs come before Running DMs");
    assert!(pos(&ids[2]) < pos(&ids[11]), "Running DMs come before idle DMs");
    assert!(
        rendered.contains(&format!("data-sidebar-branch='{}' open", ids[0])),
        "Viewing a child subagent DM expands its root branch: {rendered}"
    );
    assert!(
        rendered.contains(&format!(
            "href='/dm/{child_of_oldest}' title='Oldest child' aria-current='page'"
        )),
        "The active child subagent carries aria-current='page': {rendered}"
    );
    let waiting = rendered.find("class='sidebar-waiting'").expect("waiting line");
    assert!(
        waiting < rendered.find("class='sidebar-dm-list'").unwrap()
            && rendered[waiting..].starts_with("class='sidebar-waiting' href='/?view=authority&amp;section=requests'")
            && rendered.contains(" waiting on you</a>"),
        "Pending decisions are one link above the recent DMs: {rendered}"
    );
    // Deduplication: ids[1] has both attention and running, appears exactly once with both indicators.
    assert_eq!(rendered.matches(&format!("href='/dm/{}'", ids[1])).count(), 1);
    let ids1_slice = &rendered[pos(&ids[1])..];
    let ids1_item = ids1_slice.split_once("</li>").unwrap().0;
    assert!(
        ids1_item.contains("class='dm-attention-dot'") && ids1_item.contains("class='dm-pixel-spinner'"),
        "DM with both attention and running shows both indicators side-by-side: {ids1_item}"
    );
    // When > 8 DMs are active, all active DMs stay visible plus the older active idle root.
    for id in &ids[4..12] {
        crate::chat::send(&mut state, id, "Busy", "test").unwrap();
    }
    let busy = super::SidebarDms::of(&state, &ids[0]).render();
    assert_eq!(
        busy.matches("<li>").count(),
        12,
        "All 11 active/attention root DMs plus the viewed older idle root stay visible"
    );
    assert!(
        !busy.contains("sidebar-dms-all"),
        "No All DMs link when every root DM is already shown"
    );
}

#[test]
fn sidebar_dms_renders_subagent_tree_with_per_node_indicators_and_default_expansion() {
    let mut state = crate::State::default();
    // 1. Idle root with an idle subagent -> collapsed by default, shows count badge.
    let idle_root = crate::chat::create(&mut state);
    state.chats.last_mut().unwrap().name = Some("Idle lead".into());
    let idle_child = crate::chat::create(&mut state);
    state.chats.last_mut().unwrap().parent_chat = Some(idle_root.clone());
    state.chats.last_mut().unwrap().name = Some("Idle worker".into());

    // 2. Running/attention nested tree: root -> running child -> attention grandchild -> deep chain.
    let team_root = crate::chat::create(&mut state);
    state.chats.last_mut().unwrap().name = Some("Team lead".into());
    let sub_a = crate::chat::create(&mut state);
    state.chats.last_mut().unwrap().parent_chat = Some(team_root.clone());
    state.chats.last_mut().unwrap().name = Some("Worker A".into());
    crate::chat::send(&mut state, &sub_a, "Running task", "test").unwrap();

    let sub_b = crate::chat::create(&mut state);
    state.chats.last_mut().unwrap().parent_chat = Some(sub_a.clone());
    state.chats.last_mut().unwrap().name = Some("Worker B".into());
    state.chats.last_mut().unwrap().project = Some(crate::projects::Project {
        request: "/tmp/need".into(),
        path: "/tmp/need".into(),
        name: "need".into(),
        pending: true,
        ..Default::default()
    });
    // Add deeper levels to confirm visual indentation caps cleanly at depth 4.
    let mut parent = sub_b.clone();
    for level in 3..=5 {
        let deep = crate::chat::create(&mut state);
        state.chats.last_mut().unwrap().parent_chat = Some(parent);
        state.chats.last_mut().unwrap().name = Some(format!("Depth {level}"));
        parent = deep;
    }

    let html = super::SidebarDms::of(&state, "").render();
    assert!(
        html.contains(&format!(
            "<details class='sidebar-dm-branch' data-sidebar-branch='{idle_root}'>"
        )),
        "Idle branch starts collapsed by default: {html}"
    );
    assert!(
        !html.contains(&format!("data-sidebar-branch='{idle_root}' open")),
        "Idle branch must not carry open attribute"
    );
    assert!(
        html.contains(&format!("data-sidebar-branch='{team_root}' open")),
        "Branch with running/attention descendants expands by default: {html}"
    );
    assert!(
        html.contains(&format!("data-sidebar-branch='{sub_a}' open")),
        "Intermediate parent with attention descendant also expands by default: {html}"
    );
    // Parent summary carries rolled-up indicators + total descendant count (5).
    let root_summary = html
        .split_once(&format!("data-sidebar-branch='{team_root}' open><summary>"))
        .unwrap()
        .1
        .split_once("</summary>")
        .unwrap()
        .0;
    assert!(
        root_summary.contains("title='5 subagents'>· 5</span>"),
        "{root_summary}"
    );
    assert!(
        root_summary.contains("class='dm-attention-dot dm-rollup'")
            && root_summary.contains("class='dm-pixel-spinner dm-rollup'"),
        "Parent summary carries rolled-up indicators for collapsed state: {root_summary}"
    );
    // Worker A has its own running spinner and rolled-up attention from Worker B.
    let sub_a_summary = html
        .split_once(&format!("data-sidebar-branch='{sub_a}' open><summary>"))
        .unwrap()
        .1
        .split_once("</summary>")
        .unwrap()
        .0;
    assert!(
        sub_a_summary.contains("class='dm-pixel-spinner' title='Running'")
            && sub_a_summary.contains("class='dm-attention-dot dm-rollup'"),
        "Subagent shows own running spinner and rolled-up child attention: {sub_a_summary}"
    );
    // Worker B shows its own attention dot.
    let sub_b_summary = html
        .split_once(&format!("data-sidebar-branch='{sub_b}'>"))
        .unwrap()
        .1
        .split_once("</summary>")
        .unwrap()
        .0;
    assert!(
        sub_b_summary.contains("class='dm-attention-dot' title='Needs attention'"),
        "Grandchild subagent shows its own attention dot: {sub_b_summary}"
    );
    assert!(
        html.contains("data-sidebar-depth='4'") && !html.contains("data-sidebar-depth='5'"),
        "Visual indentation depth caps at 4: {html}"
    );
    assert!(
        html.contains(&format!("href='/dm/{idle_child}'")),
        "Idle child is still present inside its collapsed branch"
    );
    // Viewing an idle child expands its idle root branch and highlights the child.
    let active_idle = super::SidebarDms::of(&state, &idle_child).render();
    assert!(
        active_idle.contains(&format!("data-sidebar-branch='{idle_root}' open")),
        "Viewing a child in an idle branch expands its ancestor chain: {active_idle}"
    );
    assert!(
        active_idle.contains(&format!(
            "href='/dm/{idle_child}' title='Idle worker' aria-current='page'"
        )),
        "Active child receives aria-current='page'"
    );
}

#[test]
fn sidebar_dms_escapes_titles_and_route_validates_active_query() {
    let mut state = crate::State::default();
    let id = crate::chat::create(&mut state);
    state.chats[0].name = Some("Fix <script>&'\"xss\"".into());
    crate::chat::send(&mut state, &id, "Run", "test").unwrap();

    let html = super::SidebarDms::of(&state, &id).render();
    assert!(!html.contains("<script>"), "DM titles must be HTML-escaped: {html}");
    assert!(
        html.contains("Fix &lt;script&gt;&amp;&#39;&quot;xss&quot;")
            || html.contains("Fix &lt;script&gt;&amp;&#x27;&quot;xss&quot;"),
        "{html}"
    );
    assert!(html.contains("class='dm-pixel-spinner' title='Running' aria-hidden='true'"));
    assert!(html.contains(&format!("href='/dm/{id}'")));
    assert!(html.contains("aria-current='page'"));

    // Route test: GET /sidebar/dms returns 200 HTML with Policy::Embedded and validates ?active=.
    let store = crate::store::Store::new(state);
    let access = crate::access::Access::for_tests("sidebar-dms-session");
    let spawner = crate::test_support::threads();
    let fetch = |target: &str| {
        let header = format!(
            "GET {target} HTTP/1.1\r\nHost: 127.0.0.1:8080\r\nCookie: control_operator=sidebar-dms-session\r\n"
        );
        let req = crate::server::routes::Request::parse(&header);
        let mut effects = Vec::new();
        String::from_utf8(
            crate::server::routes::respond(&req, b"", &store, &access, &spawner, &mut effects).into_bytes(),
        )
        .unwrap()
    };

    let active_reply = fetch(&format!("/sidebar/dms?active={id}"));
    assert!(active_reply.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(active_reply.contains("Content-Type: text/html; charset=utf-8\r\n"));
    assert!(
        active_reply.contains("frame-ancestors 'self'"),
        "Policy::Embedded allows same-origin framing"
    );
    assert!(active_reply.contains("aria-current='page'"));

    let invalid_reply = fetch("/sidebar/dms?active=../bad");
    assert!(invalid_reply.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(
        !invalid_reply.contains("aria-current='page'"),
        "Invalid ?active= is ignored rather than reflected"
    );

    let plain_reply = fetch("/sidebar/dms");
    assert!(plain_reply.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(
        !plain_reply.contains("sidebar-new-dm"),
        "+ New DM lives pinned above workspace navigation, outside the SSE fragment"
    );
    assert!(plain_reply.contains(&format!("href='/dm/{id}'")));
}

#[test]
fn brand_has_no_version_suffix_and_header_has_no_duplicate_new_dm_button() {
    let state = crate::State::default();
    let html = crate::render(&state, "monitor", "none", "");
    assert!(
        html.contains(
            "<a href=\"/\" class=\"brand\" aria-label=\"Control\" title=\"Control\"><svg class=\"brand-mark\""
        ) && !html.contains("CONTROL</a>"),
        "The brand is the mark alone, named for assistive technology"
    );
    assert!(!html.contains("/ 0.1"), "Top-left brand must not include / 0.1");
    assert_eq!(
        html.matches("<div class='sidebar-keys' role='group' aria-label='Shortcuts'><a href='/?view=authority&amp;section=requests'>Requests</a><a href='/bots/factory'>Factory</a></div>").count(),
        2,
        "Requests and Factory sit under New DM in the sidebar and the mobile menu"
    );
    assert!(
        !html.contains("sidebar-waiting"),
        "Nothing waits on a fresh node, so the waiting line is absent"
    );
    assert!(
        crate::render(&state, "factory", "none", "")
            .contains("<a href='/bots/factory' aria-current='page'>Factory</a>")
    );
    assert!(!html.contains("class=\"version\""));
    assert!(
        !html.contains("new-chat-link"),
        "Header must not render a duplicate New DM button"
    );
    let header = html
        .split_once("<header>")
        .and_then(|(_, rest)| rest.split_once("</header>"))
        .unwrap()
        .0;
    let after_aside = header.split_once("</aside>").unwrap().1;
    assert!(
        !after_aside.contains("/dms?new=1"),
        "Header outside the sidebar must not have a duplicate New DM link: {after_aside}"
    );
    assert_eq!(
        html.matches("data-sidebar-dms").count(),
        2,
        "Both desktop sidebar and mobile workspace menu carry live sidebar DMs"
    );
    // Sidebar vertical order: brand -> + New DM -> workspace navigation -> live DMs -> operator footer.
    let sidebar = header
        .split_once("id=\"workspace-sidebar\">")
        .and_then(|(_, rest)| rest.split_once("</aside>"))
        .unwrap()
        .0;
    let pos = |needle: &str| sidebar.find(needle).unwrap_or_else(|| panic!("missing {needle}"));
    assert!(
        pos("class=\"brand\"") < pos("class='sidebar-new-dm'")
            && pos("class='sidebar-new-dm'") < pos("class=\"workspace-navigation\"")
            && pos("class=\"workspace-navigation\"") < pos("data-sidebar-dms")
            && pos("data-sidebar-dms") < pos("class=\"sidebar-bottom\"")
            && pos("class=\"sidebar-bottom\"") < pos("class=\"profile\"")
            && pos("class=\"profile\"") < pos("class=\"node-link\""),
        "Desktop sidebar must order brand -> New DM -> workspace nav -> live DMs -> footer (profile -> Local): {sidebar}"
    );
    assert!(
        !after_aside.contains("class=\"node-link\""),
        "Top header must not carry the Local node-link after moving it to sidebar-bottom: {after_aside}"
    );
    let mobile = html.split_once("id=\"workspace-menu\"").unwrap().1;
    let mpos = |needle: &str| mobile.find(needle).unwrap_or_else(|| panic!("missing {needle}"));
    assert!(
        mpos("class=\"brand\"") < mpos("class='sidebar-new-dm'")
            && mpos("class='sidebar-new-dm'") < mpos("class=\"workspace-navigation\"")
            && mpos("class=\"workspace-navigation\"") < mpos("data-sidebar-dms")
            && mpos("data-sidebar-dms") < mpos("class=\"sidebar-bottom\"")
            && mpos("class=\"profile\"") < mpos("class=\"node-link\""),
        "Mobile workspace menu must match desktop sidebar vertical order including Local footer: {mobile}"
    );
}

#[test]
fn sidebar_dms_excludes_unauthorized_actors_and_cross_actor_pending_requests() {
    let mut state = crate::State::default();
    let unauthorized_actor = crate::identity::Actor::DiscordDm {
        user_id: "999999".parse().unwrap(),
        channel_id: "888888".parse().unwrap(),
    };
    assert!(
        crate::identity::authorize(&unauthorized_actor, crate::identity::Action::Task).is_err(),
        "unbound Discord DM actor must be unauthorized in this test"
    );

    // 1. Authorized idle DM with an authorized idle child.
    let auth_root = crate::chat::create(&mut state);
    state.chats.last_mut().unwrap().name = Some("Authorized lead".into());
    let auth_child = crate::chat::create(&mut state);
    state.chats.last_mut().unwrap().parent_chat = Some(auth_root.clone());
    state.chats.last_mut().unwrap().name = Some("Authorized worker".into());

    // 2. Unauthorized DM with pending folder + running turn (must never appear or advertise attention).
    let unauth_root = crate::chat::create(&mut state);
    state.chats.last_mut().unwrap().name = Some("Unbound Discord".into());
    state.chats.last_mut().unwrap().actor = unauthorized_actor.clone();
    state.chats.last_mut().unwrap().project = Some(crate::projects::Project {
        request: "/tmp/unauth".into(),
        path: "/tmp/unauth".into(),
        name: "unauth".into(),
        pending: true,
        ..Default::default()
    });
    // Also attach a pending waiting question owned by the unauthorized actor onto the authorized child:
    // Waiting / design::pending excludes cross-actor requests, so sidebar must too.
    crate::chat::send(&mut state, &auth_child, "Ask cross-actor question", "test").unwrap();
    let run = state.runtime.runs.last_mut().unwrap();
    run.actor = unauthorized_actor;
    run.status = crate::runtime::RunStatus::Waiting;
    run.question = Some(Box::new(crate::design::Question {
        id: "q-cross-actor".into(),
        generation: "gen-cross".into(),
        nonce: "n-1".into(),
        input: crate::design::Input {
            question: "Approve?".into(),
            options: vec!["Yes".into(), "No".into()],
            recommended: Some(0),
        },
        status: crate::design::Status::Pending { asked_at: None },
        continuation: None,
    }));

    let html = super::SidebarDms::of(&state, "").render();
    assert!(
        !html.contains(&unauth_root),
        "Unauthorized actor chat must not appear in sidebar DMs: {html}"
    );
    assert!(
        !html.contains("dm-attention-dot"),
        "Neither unauthorized chats nor cross-actor pending requests may show attention dots: {html}"
    );
    assert!(
        !html.contains("dm-pixel-spinner"),
        "Unauthorized actor runs must not show running spinners: {html}"
    );
    assert!(
        !html.contains(&format!("data-sidebar-branch='{auth_root}' open")),
        "Authorized idle branch must stay collapsed when only cross-actor requests exist: {html}"
    );
    assert!(
        html.contains(&format!("href='/dm/{auth_root}'")),
        "Authorized root remains visible"
    );

    // 3. An authorized child whose parent is unauthorized becomes a root at depth 0
    // (matching conversations::ordered's filter-before-topology behavior), with its own
    // authorized grandchild nested cleanly underneath at depth 1.
    let adopted_child = crate::chat::create(&mut state);
    state.chats.last_mut().unwrap().parent_chat = Some(unauth_root.clone());
    state.chats.last_mut().unwrap().name = Some("Authorized orphan".into());
    let adopted_grandchild = crate::chat::create(&mut state);
    state.chats.last_mut().unwrap().parent_chat = Some(adopted_child.clone());
    state.chats.last_mut().unwrap().name = Some("Authorized grandchild".into());
    crate::chat::send(&mut state, &adopted_grandchild, "Work", "test").unwrap();

    let promoted = super::SidebarDms::of(&state, "").render();
    assert!(!promoted.contains(&unauth_root), "Unauthorized parent stays excluded");
    assert!(
        promoted.contains(&format!(
            "<li><details class='sidebar-dm-branch' data-sidebar-branch='{adopted_child}' open>"
        )),
        "Authorized child of an unauthorized parent is promoted to root depth 0 and expanded for its running grandchild: {promoted}"
    );
    assert!(
        promoted.contains(&format!(
            "<div class='sidebar-dm-children' data-sidebar-depth='1'><a class='sidebar-dm-link' href='/dm/{adopted_grandchild}'"
        )),
        "Grandchild sits at depth 1 under the promoted root: {promoted}"
    );
}

#[test]
fn sidebar_items_share_unified_alignment_and_compact_sizing() {
    let css = include_str!("../../assets/navigation.css");
    let runtime = include_str!("../../assets/runtime.css");
    let workspace = include_str!("../../assets/workspace.css");
    let rule = |selector: &str| {
        let prefix = format!("{selector}{{");
        css.lines()
            .find(|line| line.starts_with(&prefix))
            .unwrap_or_else(|| panic!("missing rule for {selector}"))
    };
    let header = rule(".shell>header");
    assert!(header.contains("padding:0 38px"), "{header}");

    let toggle = rule(".panel-toggle");
    assert!(
        toggle.contains("width:30px")
            && toggle.contains("height:30px")
            && toggle.contains("border:1px solid transparent")
            && toggle.contains("background:transparent"),
        "{toggle}"
    );
    let toggle_active = css
        .lines()
        .find(|line| line.starts_with(".panel-toggle:hover,"))
        .expect("missing .panel-toggle hover/active rule");
    assert!(
        toggle_active.contains("color:var(--purple)")
            && toggle_active.contains("border-color:transparent")
            && toggle_active.contains("background:#b5a0ff14"),
        "{toggle_active}"
    );
    let toggle_focus = rule(".panel-toggle:focus-visible");
    assert!(
        toggle_focus.contains("outline:2px solid var(--purple)"),
        "{toggle_focus}"
    );

    let sidebar = rule(".sidebar");
    assert!(
        sidebar.contains("--sidebar-pad-x:16px") && sidebar.contains("padding:0 var(--sidebar-pad-x) 16px"),
        "{sidebar}"
    );

    // The 24px mark centres on the 16px icon column the navigation rows use
    // (pad + 11px), so its left edge sits 4px before it.
    let brand = rule(".sidebar>.brand");
    assert!(
        brand.contains("height:var(--workspace-header-height)")
            && brand.contains("border-bottom:1px solid var(--line)")
            && brand.contains("padding:0 var(--sidebar-pad-x) 0 calc(var(--sidebar-pad-x) + 7px)"),
        "{brand}"
    );
    assert!(
        !css.contains(".brand-icon")
            && include_str!("../../assets/index.html").contains("class=\"brand-mark\" width=\"24\""),
        "The brand is the 24px mark, not a glyph"
    );
    let keys = rule(".sidebar-keys a");
    assert!(
        keys.contains("min-height:30px") && keys.contains("font-size:12.5px") && keys.contains("border-radius:4px"),
        "Shortcuts match the New DM row's size: {keys}"
    );

    let new_dm = rule(".sidebar-new-dm");
    let nav_link = rule(".workspace-navigation a");
    for shared in [
        "min-height:30px",
        "padding:5px 10px",
        "gap:10px",
        "border-radius:4px",
        "font-size:12.5px",
        "line-height:1.4",
    ] {
        assert!(new_dm.contains(shared), ".sidebar-new-dm missing {shared}: {new_dm}");
        assert!(
            nav_link.contains(shared),
            ".workspace-navigation a missing {shared}: {nav_link}"
        );
    }
    assert!(
        !runtime.contains(".sidebar nav a{"),
        "runtime.css must not override .workspace-navigation a vertical padding"
    );

    let new_dm_icon = rule(".sidebar-new-dm svg");
    let nav_icon = rule(".workspace-navigation a>span:first-child");
    assert!(
        new_dm_icon.contains("width:16px") && new_dm_icon.contains("height:16px"),
        "{new_dm_icon}"
    );
    assert!(
        nav_icon.contains("width:16px")
            && nav_icon.contains("height:16px")
            && nav_icon.contains("display:inline-flex")
            && nav_icon.contains("align-items:center")
            && nav_icon.contains("justify-content:center"),
        "{nav_icon}"
    );

    let dms_container = rule(".sidebar-dms");
    assert!(
        dms_container.contains("--dm-row-pad-x:10px")
            && dms_container.contains("--dm-icon-w:16px")
            && dms_container.contains("--dm-icon-gap:10px"),
        "{dms_container}"
    );
    let sidebar_dms = rule(".sidebar>.sidebar-dms");
    assert!(
        sidebar_dms.contains("min-height:120px") && sidebar_dms.contains("overflow-y:auto"),
        "{sidebar_dms}"
    );

    let dm_link = rule(".sidebar-dm-link");
    assert!(
        dm_link.contains("min-height:28px")
            && dm_link
                .contains("padding:4px 10px 4px calc(var(--dm-row-pad-x) + var(--dm-icon-w) + var(--dm-icon-gap))")
            && dm_link.contains("font-size:12.5px")
            && dm_link.contains("line-height:1.4")
            && dm_link.contains("border-radius:4px"),
        "{dm_link}"
    );

    let branch_summary = rule(".sidebar-dm-branch>summary");
    assert!(
        branch_summary.contains("min-height:28px")
            && branch_summary.contains("padding-left:var(--dm-row-pad-x)")
            && branch_summary.contains("border-radius:4px"),
        "{branch_summary}"
    );
    let branch_caret = rule(".sidebar-dm-branch>summary::before");
    assert!(
        branch_caret.contains("flex:0 0 var(--dm-icon-w)") && branch_caret.contains("text-align:center"),
        "{branch_caret}"
    );
    let branch_link = rule(".sidebar-dm-branch>summary>.sidebar-dm-link");
    assert!(
        branch_link.contains("padding:4px 10px 4px var(--dm-icon-gap)"),
        "{branch_link}"
    );

    let dm_children = rule(".sidebar-dm-children");
    assert!(
        dm_children.contains("--dm-row-pad-x:4px")
            && dm_children.contains("--dm-icon-w:12px")
            && dm_children.contains("--dm-icon-gap:4px"),
        "{dm_children}"
    );
    let nested_leaf = rule(".sidebar-dm-children .sidebar-dm-link");
    let nested_branch_link = rule(".sidebar-dm-children .sidebar-dm-branch>summary>.sidebar-dm-link");
    assert!(
        nested_leaf.contains("padding:3px 10px 3px calc(var(--dm-row-pad-x) + var(--dm-icon-w) + var(--dm-icon-gap))")
            && nested_branch_link.contains("padding:3px 10px 3px var(--dm-icon-gap)"),
        "Nested leaves and branches must share identical text-start inset: {nested_leaf} / {nested_branch_link}"
    );

    let attention_dot = rule(".dm-attention-dot");
    let attention_pulse = rule("@keyframes dm-attention-pulse");
    assert!(
        attention_dot.contains("background:var(--purple)")
            && !attention_dot.contains("var(--cyan)")
            && attention_pulse.contains("var(--purple)")
            && !attention_pulse.contains("var(--cyan)"),
        "Pending-request attention dot must be glowy purple, not cyan: {attention_dot} / {attention_pulse}"
    );

    let view_all = rule(".sidebar-dms-all");
    assert!(
        view_all.contains("justify-content:flex-start")
            && !view_all.contains("justify-content:center")
            && view_all.contains("min-height:30px")
            && view_all
                .contains("padding:5px 10px 5px calc(var(--dm-row-pad-x) + var(--dm-icon-w) + var(--dm-icon-gap))")
            && view_all.contains("font-size:12.5px")
            && view_all.contains("line-height:1.4"),
        "{view_all}"
    );

    let profile = rule(".sidebar-bottom .profile");
    assert!(
        profile.contains("padding:12px 10px 0 11px") && profile.contains("gap:6px"),
        "{profile}"
    );
    let avatar = rule(".sidebar-bottom .avatar");
    assert!(
        avatar.contains("width:20px")
            && avatar.contains("height:20px")
            && avatar.contains("padding:0")
            && avatar.contains("font-size:10px")
            && avatar.contains("border-radius:3px"),
        "{avatar}"
    );

    let node_link = rule(".node-link");
    let node_indicator = rule(".node-indicator");
    assert!(
        node_link.contains("padding:4px 10px")
            && node_link.contains("gap:10px")
            && node_link.contains("border:1px solid transparent"),
        "{node_link}"
    );
    assert!(
        node_indicator.contains("width:6px")
            && node_indicator.contains("height:6px")
            && node_indicator.contains("margin-inline:5px"),
        "{node_indicator}"
    );

    let template = include_str!("../../assets/index.html");
    assert_eq!(
        template.matches("{{sidebar_footer}}").count(),
        2,
        "Desktop sidebar and mobile workspace menu must render the Operator/Local footer from one shared placeholder"
    );
    assert!(
        !template.contains("class=\"sidebar-bottom\""),
        "index.html must not duplicate literal sidebar-bottom markup"
    );

    let mobile_block = css
        .split_once("@media(max-width:720px),(max-height:580px){")
        .expect("navigation.css must switch to mobile drawer at <=720px width or <=580px height (200% zoom)")
        .1
        .split_once("\n}")
        .expect("closing mobile media block")
        .0;
    assert!(
        mobile_block.contains(".body-grid.with-section-nav{grid-template-columns:minmax(0,1fr)}"),
        "Short-wide zoomed viewports must collapse with-section-nav to a single column: {mobile_block}"
    );
    assert!(
        mobile_block.contains(".workspace-menu .sidebar-dm-branch>summary::before{flex:0 0 44px;min-height:44px;display:inline-flex;align-items:center;justify-content:center}"),
        "Mobile DM disclosure caret must have a 44x44px hit target: {mobile_block}"
    );
    assert!(
        mobile_block.contains(".header-context{")
            && mobile_block.contains("flex-wrap:wrap")
            && mobile_block.contains("white-space:normal")
            && mobile_block.contains("overflow:visible"),
        "Mobile breadcrumbs must wrap cleanly without clipping focusable links: {mobile_block}"
    );
    assert!(
        workspace.contains("@media(max-width:720px),(max-height:580px){"),
        "workspace.css session-view must match the 200% zoom mobile breakpoint"
    );

    let mobile_tap = css
        .lines()
        .find(|line| line.contains(".workspace-menu .sidebar-new-dm") && line.contains("min-height:44px"))
        .expect("mobile 44px tap targets rule");
    for selector in [
        ".workspace-navigation a",
        ".workspace-menu .sidebar-new-dm",
        ".workspace-menu .sidebar-dm-link",
        ".workspace-menu .sidebar-dm-branch>summary",
        ".workspace-menu .sidebar-dms-all",
        ".workspace-menu .node-link",
    ] {
        assert!(
            mobile_tap.contains(selector),
            "mobile 44px tap target missing {selector}: {mobile_tap}"
        );
    }
}

#[test]
fn sidebar_attention_dot_ignores_informational_auto_approval_notices() {
    let mut state = crate::State::default();
    let chat = crate::chat::create(&mut state);
    state.bots.notices.push(crate::intel::Notice {
        id: "policy-bot-auto".into(),
        chat: chat.clone(),
        team: Some(chat.clone()),
        text: "Auto-approved bot: no action needed.".into(),
        unix: crate::config::unix_seconds(),
    });
    // Passive notices stay visible in node-wide `pending_requests` for channel forwarding...
    let requests = crate::chat::pending_requests(&state);
    assert_eq!(requests.as_array().unwrap().len(), 1);
    assert_eq!(requests[0]["pending_notices"].as_array().unwrap().len(), 1);
    // ...but must NOT flash the sidebar's purple "Needs attention" dot when no action is needed.
    let html = super::SidebarDms::of(&state, "").render();
    assert!(
        !html.contains("dm-attention-dot"),
        "Informational auto-approval notices must not light up dm-attention-dot: {html}"
    );
}

#[test]
fn sidebar_hides_inactive_ephemeral_subagents_and_keeps_idle_children_collapsed_when_viewing_parent() {
    let mut state = crate::State::default();
    let root = crate::chat::create(&mut state);
    state.chats[0].name = Some("HN Bot".into());

    // Persistent idle child stays reachable under root, collapsed when viewing root.
    let persistent_child = crate::chat::create(&mut state);
    {
        let chat = state.chats.last_mut().unwrap();
        chat.parent_chat = Some(root.clone());
        chat.name = Some("Persistent worker".into());
    }

    // Finished ephemeral subagent is hidden from sidebar unless active/running/attention.
    let finished_ephemeral = crate::chat::create(&mut state);
    {
        let chat = state.chats.last_mut().unwrap();
        chat.parent_chat = Some(root.clone());
        chat.name = Some("Done fetcher".into());
        chat.lifecycle = crate::chat::SessionLifecycle::Ephemeral;
    }

    // Running ephemeral subagent stays visible and expands its parent while active.
    let live_ephemeral = crate::chat::create(&mut state);
    {
        let chat = state.chats.last_mut().unwrap();
        chat.parent_chat = Some(root.clone());
        chat.name = Some("Live fetcher".into());
        chat.lifecycle = crate::chat::SessionLifecycle::Ephemeral;
    }
    crate::chat::send(&mut state, &live_ephemeral, "Fetch article", "test").unwrap();
    // `send` promotes operator messages; re-mark ephemeral as a spawned/program turn would.
    state
        .chats
        .iter_mut()
        .find(|c| c.id == live_ephemeral)
        .unwrap()
        .lifecycle = crate::chat::SessionLifecycle::Ephemeral;
    state.runtime.runs[0].status = crate::runtime::RunStatus::Running;

    let while_running = super::SidebarDms::of(&state, &root).render();
    assert!(while_running.contains(&format!("href='/dm/{live_ephemeral}'")));
    assert!(!while_running.contains(&format!("href='/dm/{finished_ephemeral}'")));
    assert!(while_running.contains(&format!("data-sidebar-branch='{root}' open")));

    // Once the live ephemeral subagent finishes, both ephemeral subagents drop out of the sidebar,
    // and viewing the parent keeps its remaining idle persistent child collapsed.
    state.runtime.runs[0].status = crate::runtime::RunStatus::Completed;
    let viewing_parent = super::SidebarDms::of(&state, &root).render();
    assert!(!viewing_parent.contains(&format!("href='/dm/{live_ephemeral}'")));
    assert!(!viewing_parent.contains(&format!("href='/dm/{finished_ephemeral}'")));
    assert!(viewing_parent.contains(&format!("href='/dm/{persistent_child}'")));
    assert!(
        viewing_parent.contains(&format!(
            "<details class='sidebar-dm-branch' data-sidebar-branch='{root}'>"
        )),
        "Viewing parent DM must not auto-expand idle children: {viewing_parent}"
    );
    // Directly viewing a finished ephemeral subagent still keeps its link and title resolvable.
    let viewing_ephemeral = super::SidebarDms::of(&state, &finished_ephemeral);
    assert_eq!(viewing_ephemeral.title(&finished_ephemeral), Some("Done fetcher"));
    assert!(
        viewing_ephemeral
            .render()
            .contains(&format!("href='/dm/{finished_ephemeral}'"))
    );
}
